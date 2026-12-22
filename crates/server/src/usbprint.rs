//! Printers that Windows' own USB printer driver holds.
//!
//! Windows binds `usbprint` to every USB printer, and a program cannot claim
//! the device while it does. The driver offers a device interface of its own
//! that carries raw bytes both ways, so that is used here: nothing has to be
//! installed or replaced, and the normal Windows print queue keeps working.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::time::Duration;

use windows_sys::core::GUID;
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_Device_IDW, CM_Get_Device_Interface_ListW, CM_Get_Device_Interface_List_SizeW,
    CM_Get_Device_Interface_PropertyW, CM_Get_Parent, CM_Locate_DevNodeW, CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
    CM_LOCATE_DEVNODE_NORMAL, CR_BUFFER_SMALL, CR_SUCCESS, MAX_DEVICE_ID_LEN,
};
use windows_sys::Win32::Devices::Properties::{DEVPKEY_Device_InstanceId, DEVPROP_TYPE_STRING};
use windows_sys::Win32::Foundation::{
    ERROR_IO_PENDING, ERROR_OPERATION_ABORTED, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
    WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

/// The interface class of printers driven by `usbprint`.
const GUID_DEVINTERFACE_USBPRINT: GUID = GUID::from_u128(0x28d78fad_5a12_11d1_ae5b_0000f803a8c2);
/// The list of interfaces can grow between asking for its size and reading
/// it; it is asked for again this many times.
const LIST_ATTEMPTS: usize = 4;

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain(Some(0)).collect()
}

/// The text before the first zero.
fn narrow(text: &[u16]) -> OsString {
    let end = text.iter().position(|unit| *unit == 0).unwrap_or(text.len());
    OsString::from_wide(&text[..end])
}

/// The entries of a list in which each ends with a zero and an empty one
/// ends the list.
fn entries(list: &[u16]) -> Vec<OsString> {
    list.split(|unit| *unit == 0)
        .take_while(|entry| !entry.is_empty())
        .map(OsString::from_wide)
        .collect()
}

/// Paths of every connected printer `usbprint` drives.
fn interface_paths() -> Vec<OsString> {
    for _ in 0..LIST_ATTEMPTS {
        let mut length = 0;
        // SAFETY: the pointers are to live values, and no device is named.
        let sized = unsafe {
            CM_Get_Device_Interface_List_SizeW(
                &mut length,
                &GUID_DEVINTERFACE_USBPRINT,
                null(),
                CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
            )
        };
        if sized != CR_SUCCESS || length == 0 {
            return Vec::new();
        }
        let mut list = vec![0u16; length as usize];
        // SAFETY: `length` is the size of `list`.
        let listed = unsafe {
            CM_Get_Device_Interface_ListW(
                &GUID_DEVINTERFACE_USBPRINT,
                null(),
                list.as_mut_ptr(),
                length,
                CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
            )
        };
        match listed {
            CR_SUCCESS => return entries(&list),
            CR_BUFFER_SMALL => continue,
            _ => return Vec::new(),
        }
    }
    Vec::new()
}

/// The instance identifier of the device behind an interface path.
fn instance_of(path: &OsStr) -> Option<OsString> {
    let path = wide(path);
    let mut kind = 0;
    let mut value = [0u16; MAX_DEVICE_ID_LEN as usize + 1];
    let mut bytes = std::mem::size_of_val(&value) as u32;
    // SAFETY: `path` ends with a zero and `bytes` is the size of `value`.
    let read = unsafe {
        CM_Get_Device_Interface_PropertyW(
            path.as_ptr(),
            &DEVPKEY_Device_InstanceId,
            &mut kind,
            value.as_mut_ptr().cast(),
            &mut bytes,
            0,
        )
    };
    (read == CR_SUCCESS && kind == DEVPROP_TYPE_STRING).then(|| narrow(&value))
}

/// The instance identifier of the device `instance` is a part of.
fn parent_of(instance: &OsStr) -> Option<OsString> {
    let instance = wide(instance);
    let (mut node, mut parent) = (0, 0);
    let mut value = [0u16; MAX_DEVICE_ID_LEN as usize + 1];
    // SAFETY: `instance` ends with a zero, the pointers are to live values,
    // and the length given is that of `value`.
    let found = unsafe {
        CM_Locate_DevNodeW(&mut node, instance.as_ptr(), CM_LOCATE_DEVNODE_NORMAL) == CR_SUCCESS
            && CM_Get_Parent(&mut parent, node, 0) == CR_SUCCESS
            && CM_Get_Device_IDW(parent, value.as_mut_ptr(), value.len() as u32, 0) == CR_SUCCESS
    };
    found.then(|| narrow(&value))
}

/// The path to open for the USB device with this instance identifier, or
/// `None` when `usbprint` does not drive it.
///
/// A device with one interface is itself the printer. One with several has a
/// child device for each, so the parent is compared as well.
pub fn path_for(device_instance: &OsStr) -> Option<OsString> {
    let is_device = |instance: &OsStr| instance.eq_ignore_ascii_case(device_instance);
    interface_paths().into_iter().find(|path| {
        instance_of(path).is_some_and(|instance| {
            is_device(&instance) || parent_of(&instance).is_some_and(|parent| is_device(&parent))
        })
    })
}

/// What one read or write came to.
pub struct Finished {
    pub buffer: Vec<u8>,
    pub transferred: usize,
    pub timed_out: bool,
}

/// Everything the driver holds on to while a transfer is under way.
struct Transfer {
    overlapped: OVERLAPPED,
    event: OwnedHandle,
    buffer: Vec<u8>,
}

enum Way {
    In,
    Out,
}

/// An open printer.
pub struct Port {
    handle: OwnedHandle,
}

fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the handle is valid and nothing else owns it.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

/// Rounded up, so a wait is never shorter than asked for, and never the
/// value that means "for ever".
fn milliseconds(time: Duration) -> u32 {
    u32::try_from(time.as_nanos().div_ceil(1_000_000)).unwrap_or(u32::MAX - 1).min(u32::MAX - 1)
}

impl Port {
    pub fn open(path: &OsStr) -> io::Result<Port> {
        let path = wide(path);
        // Shared, because the Windows print queue opens the printer too.
        // SAFETY: `path` ends with a zero; the other pointers may be null.
        let handle = unsafe {
            CreateFileW(
                path.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                null_mut(),
            )
        };
        Ok(Port { handle: owned(handle)? })
    }

    pub fn write(&self, data: &[u8], timeout: Duration, grace: Duration) -> io::Result<Option<Finished>> {
        self.transfer(Way::Out, data.to_vec(), timeout, grace)
    }

    pub fn read(&self, length: usize, timeout: Duration, grace: Duration) -> io::Result<Option<Finished>> {
        self.transfer(Way::In, vec![0; length], timeout, grace)
    }

    /// Runs one transfer for at most `timeout`. After that it is cancelled
    /// and given `grace` to wind down; `None` means it never did.
    fn transfer(&self, way: Way, buffer: Vec<u8>, timeout: Duration, grace: Duration) -> io::Result<Option<Finished>> {
        // SAFETY: an unnamed event that stays set until reset.
        let event = owned(unsafe { CreateEventW(null(), 1, 0, null()) })?;
        // In a box of its own: the driver writes to it until the transfer
        // ends, so it must neither move nor be freed before then.
        let mut transfer = Box::new(Transfer {
            // SAFETY: all zeroes is how this structure is meant to start.
            overlapped: unsafe { std::mem::zeroed() },
            event,
            buffer,
        });
        transfer.overlapped.hEvent = transfer.event.as_raw_handle();
        let device = self.handle.as_raw_handle();
        let length = transfer.buffer.len() as u32;
        // From here on the driver's view of the memory is through this
        // pointer, and so is ours.
        let shared = Box::into_raw(transfer);
        // SAFETY: `shared` stays allocated until the transfer has ended, and
        // `length` is the size of its buffer.
        let started = unsafe {
            let overlapped = &raw mut (*shared).overlapped;
            let data = (*shared).buffer.as_mut_ptr();
            match way {
                Way::In => ReadFile(device, data, length, null_mut(), overlapped),
                Way::Out => WriteFile(device, data, length, null_mut(), overlapped),
            }
        };
        if started == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                // SAFETY: the transfer never started, so the memory is ours.
                drop(unsafe { Box::from_raw(shared) });
                return Err(error);
            }
        }
        // SAFETY: `shared` is allocated, and its event is open.
        let finished = |time| unsafe { WaitForSingleObject((*shared).event.as_raw_handle(), milliseconds(time)) == WAIT_OBJECT_0 };
        let in_time = finished(timeout);
        if !in_time {
            // SAFETY: names the one transfer started above.
            unsafe { CancelIoEx(device, &raw const (*shared).overlapped) };
            if !finished(grace) {
                // The driver may still write to it, so it is never freed.
                return Ok(None);
            }
        }
        let mut transferred = 0;
        // SAFETY: the transfer has ended, so this does not wait and the
        // memory is ours again afterwards.
        let (ended_well, error, transfer) = unsafe {
            let ended_well = GetOverlappedResult(device, &raw const (*shared).overlapped, &mut transferred, 0) != 0;
            (ended_well, io::Error::last_os_error(), Box::from_raw(shared))
        };
        if !ended_well && (in_time || error.raw_os_error() != Some(ERROR_OPERATION_ABORTED as i32)) {
            return Err(error);
        }
        Ok(Some(Finished {
            buffer: transfer.buffer,
            transferred: transferred as usize,
            // One that ended by itself just as time ran out still counts.
            timed_out: !ended_well,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_a_list_of_paths() {
        let list: Vec<u16> = "one\0two\0\0".encode_utf16().collect();
        assert_eq!(entries(&list), ["one", "two"]);
        assert!(entries(&[0]).is_empty());
        assert!(entries(&[]).is_empty());
    }

    #[test]
    fn a_wait_is_never_shorter_than_asked_and_never_endless() {
        assert_eq!(milliseconds(Duration::ZERO), 0);
        assert_eq!(milliseconds(Duration::from_micros(1)), 1);
        assert_eq!(milliseconds(Duration::from_millis(250)), 250);
        assert_eq!(milliseconds(Duration::MAX), u32::MAX - 1);
    }

    #[test]
    fn a_device_that_is_not_there_has_no_path() {
        assert_eq!(path_for(OsStr::new(r"USB\VID_0000&PID_0000\NOT-ATTACHED")), None);
    }

    /// A pipe whose other end can be left silent stands in for a printer.
    fn silent_pipe(name: &str) -> (OwnedHandle, Port) {
        use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
        use windows_sys::Win32::System::Pipes::{CreateNamedPipeW, PIPE_TYPE_BYTE, PIPE_WAIT};
        let path = OsString::from(format!(r"\\.\pipe\label-print-bridge-{name}-{}", std::process::id()));
        let wide_path = wide(&path);
        // SAFETY: the name ends with a zero. Buffers of one byte make a
        // write wait for a reader.
        let server = owned(unsafe {
            CreateNamedPipeW(wide_path.as_ptr(), PIPE_ACCESS_DUPLEX, PIPE_TYPE_BYTE | PIPE_WAIT, 1, 1, 1, 0, null())
        })
        .unwrap();
        (server, Port::open(&path).unwrap())
    }

    const SHORT: Duration = Duration::from_millis(50);
    const GRACE: Duration = Duration::from_secs(2);

    #[test]
    fn a_read_with_nothing_to_read_ends_on_time_and_empty() {
        let (_server, port) = silent_pipe("read");
        let started = std::time::Instant::now();
        let read = port.read(1024, SHORT, GRACE).unwrap().unwrap();
        assert!(read.timed_out);
        assert_eq!(read.transferred, 0);
        assert!(started.elapsed() < GRACE);
    }

    #[test]
    fn a_write_nobody_takes_ends_on_time() {
        let (_server, port) = silent_pipe("write");
        let write = port.write(&[0; 64 * 1024], SHORT, GRACE).unwrap().unwrap();
        assert!(write.timed_out);
    }

    #[test]
    fn a_read_returns_only_what_arrived() {
        use std::io::Write;
        let (server, port) = silent_pipe("answer");
        let answer = std::thread::spawn(move || {
            let mut server = std::fs::File::from(server);
            server.write_all(b"answer").unwrap();
            server
        });
        let read = port.read(1024, GRACE, GRACE).unwrap().unwrap();
        assert!(!read.timed_out);
        assert!(read.transferred > 0 && b"answer".starts_with(&read.buffer[..read.transferred]));
        // Whatever is left has to be taken before the other end can finish.
        let mut rest = read.transferred;
        while rest < b"answer".len() {
            rest += port.read(1024, GRACE, GRACE).unwrap().unwrap().transferred;
        }
        drop(answer.join().unwrap());
    }

    #[test]
    fn a_printer_that_is_gone_is_an_error() {
        let (server, port) = silent_pipe("gone");
        drop(server);
        assert!(port.write(b"data", SHORT, GRACE).is_err());
    }
}
