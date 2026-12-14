//! USB printers.
//!
//! A printer is opened for each write or read and closed again, so nothing is
//! held while the service is idle and a printer can be unplugged at any time.

use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use nusb::descriptors::TransferType;
use nusb::transfer::{Buffer, Bulk, BulkOrInterrupt, Completion, Direction, EndpointDirection, In, Out, TransferError};
use nusb::{DeviceInfo, MaybeFuture};

use crate::devices::{Device, DeviceError, DeviceProvider, DEVICE_TYPE_PRINTER};

const ZEBRA_VENDOR_ID: u16 = 0x0A5F;
const USB_CLASS_PRINTER: u8 = 7;
const CONNECTION_USB: &str = "usb";
/// The reference service's name for its device source. Clients send it back
/// with every request, so it is kept as it is.
const PROVIDER: &str = "com.zebra.ds.webdriver.desktop.provider.DefaultDeviceProvider";
/// Printers put this in front of the model in their product name; the
/// reference service leaves it out of the name it shows.
const MODEL_PREFIX: &str = "ZTC ";

/// The most a single read returns, as observed from the reference service.
const READ_CHUNK_BYTES: usize = 1024;
/// How long a read waits for the printer before reporting nothing. A read
/// must not wait for an answer that may never come; clients poll instead.
const READ_TIMEOUT: Duration = Duration::from_millis(250);
/// Data is handed to the printer in pieces of this size, so a slow printer
/// is noticed piece by piece and not only after a whole label.
const WRITE_CHUNK_BYTES: usize = 16 * 1024;
/// How long the printer may take to accept one piece.
const WRITE_CHUNK_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a whole write may take.
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a cancelled transfer is given to wind down before the printer is
/// treated as stuck.
const CANCEL_GRACE: Duration = Duration::from_secs(2);
/// How long a request waits for the printer while another is using it.
const BUSY_TIMEOUT: Duration = Duration::from_secs(15);
const BUSY_POLL: Duration = Duration::from_millis(10);

const ERROR_NOT_CONNECTED: &str = "the printer is no longer connected";
const ERROR_NO_PRINTER_INTERFACE: &str = "the device has no usable printer interface";
const ERROR_WRITE_TIMED_OUT: &str = "the printer did not accept the data in time";
const ERROR_STUCK: &str = "the printer stopped responding";
const ERROR_BUSY: &str = "the printer is busy with other requests";

/// What identifies a USB printer, apart from how the system reaches it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbIdentity {
    pub vendor_id: u16,
    pub product_id: u16,
    pub serial: String,
    pub product: String,
    pub manufacturer: String,
    pub bus: u32,
    pub address: u8,
}

impl UsbIdentity {
    /// The device as the protocol describes it. The identifier has the same
    /// layout as the reference service's, so one saved by a web application
    /// keeps working.
    pub fn to_device(&self) -> Device {
        let model = self.product.strip_prefix(MODEL_PREFIX).unwrap_or(&self.product);
        Device {
            name: format!("{model} ({})", self.serial),
            uid: format!(
                "usb#vid_{:04x}&pid_{:04x}#{}#bus_{:03}#addr_{:03}#model_{}",
                self.vendor_id, self.product_id, self.serial, self.bus, self.address, self.product
            ),
            connection: CONNECTION_USB.to_string(),
            device_type: DEVICE_TYPE_PRINTER.to_string(),
            provider: PROVIDER.to_string(),
            manufacturer: self.manufacturer.clone(),
        }
    }
}

/// The bus number the reference service reports for a device.
fn bus_number(info: &DeviceInfo) -> u32 {
    #[cfg(target_os = "macos")]
    {
        // The top byte of the location is the bus.
        info.location_id() >> 24
    }
    #[cfg(target_os = "linux")]
    {
        u32::from(info.busnum())
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        info.bus_id().parse().unwrap_or(0)
    }
}

fn identity(info: &DeviceInfo) -> UsbIdentity {
    UsbIdentity {
        vendor_id: info.vendor_id(),
        product_id: info.product_id(),
        serial: info.serial_number().unwrap_or_default().to_string(),
        product: info.product_string().unwrap_or_default().to_string(),
        manufacturer: info.manufacturer_string().unwrap_or_default().to_string(),
        bus: bus_number(info),
        address: info.device_address(),
    }
}

fn is_printer(info: &DeviceInfo) -> bool {
    info.vendor_id() == ZEBRA_VENDOR_ID
        && (info.class() == USB_CLASS_PRINTER
            || info.interfaces().any(|interface| interface.class() == USB_CLASS_PRINTER))
}

/// Attached printers, in a stable order.
fn attached() -> Vec<(Device, DeviceInfo)> {
    let Ok(devices) = nusb::list_devices().wait() else {
        return Vec::new();
    };
    let mut printers: Vec<(UsbIdentity, DeviceInfo)> = devices
        .filter(is_printer)
        .map(|info| (identity(&info), info))
        .collect();
    printers.sort_by_key(|(identity, _)| (identity.bus, identity.address));
    printers
        .into_iter()
        .map(|(identity, info)| (identity.to_device(), info))
        .collect()
}

/// An opened printer's two data pipes.
struct Pipes {
    // Held so the interface stays claimed while the endpoints are in use.
    _interface: nusb::Interface,
    out: nusb::Endpoint<Bulk, Out>,
    input: Option<nusb::Endpoint<Bulk, In>>,
}

fn io(error: impl std::fmt::Display) -> DeviceError {
    DeviceError::Io(error.to_string())
}

fn open(device: &Device) -> Result<Pipes, DeviceError> {
    let info = attached()
        .into_iter()
        .find(|(candidate, _)| candidate.uid == device.uid)
        .map(|(_, info)| info)
        .ok_or_else(|| io(ERROR_NOT_CONNECTED))?;
    let opened = info.open().wait().map_err(io)?;
    let configuration = opened.active_configuration().map_err(io)?;

    // The printer interface, with the addresses of its bulk endpoints.
    let (number, out, input) = configuration
        .interface_alt_settings()
        .filter(|setting| setting.class() == USB_CLASS_PRINTER)
        .find_map(|setting| {
            let bulk = |direction: Direction| {
                setting
                    .endpoints()
                    .find(|endpoint| {
                        endpoint.transfer_type() == TransferType::Bulk && endpoint.direction() == direction
                    })
                    .map(|endpoint| endpoint.address())
            };
            Some((setting.interface_number(), bulk(Direction::Out)?, bulk(Direction::In)))
        })
        .ok_or_else(|| io(ERROR_NO_PRINTER_INTERFACE))?;

    let interface = claim(&opened, number)?;
    let out = interface.endpoint::<Bulk, Out>(out).map_err(io)?;
    let input = match input {
        Some(address) => Some(interface.endpoint::<Bulk, In>(address).map_err(io)?),
        None => None,
    };
    Ok(Pipes {
        _interface: interface,
        out,
        input,
    })
}

/// Claims the printer interface.
///
/// Linux binds its own printer driver to the interface, which has to let go
/// first. Elsewhere nothing needs detaching, and on macOS asking for it makes
/// the system disconnect and reconnect the printer, which gives it a new
/// address and with that a new identifier.
fn claim(device: &nusb::Device, number: u8) -> Result<nusb::Interface, DeviceError> {
    #[cfg(target_os = "linux")]
    let claimed = device.detach_and_claim_interface(number).wait();
    #[cfg(not(target_os = "linux"))]
    let claimed = device.claim_interface(number).wait();
    claimed.map_err(io)
}

/// Runs one transfer and waits for it for at most `timeout`.
///
/// On a timeout the transfer is cancelled, and the cancelled transfer is
/// waited for only briefly: a device that never hands it back must not hold
/// up every later request. `None` means it never came back.
fn transfer<Dir: EndpointDirection>(
    endpoint: &mut nusb::Endpoint<Bulk, Dir>,
    buffer: Buffer,
    timeout: Duration,
) -> Option<Completion>
where
    Bulk: BulkOrInterrupt,
{
    endpoint.submit(buffer);
    if let Some(completion) = endpoint.wait_next_complete(timeout) {
        return Some(completion);
    }
    endpoint.cancel_all();
    endpoint.wait_next_complete(CANCEL_GRACE)
}

/// The largest read request that is a whole number of packets and no more
/// than [`READ_CHUNK_BYTES`], so nothing received ever has to be dropped.
fn read_request_bytes(packet: usize) -> usize {
    let packet = packet.max(1);
    (READ_CHUNK_BYTES / packet).max(1) * packet
}

/// Printers attached by USB.
#[derive(Default)]
pub struct UsbPrinters {
    /// One conversation with a printer at a time: a read that overlapped a
    /// write could not claim the interface.
    busy: Mutex<()>,
}

impl UsbPrinters {
    /// Waits for the printer to be free, but not for ever: requests that
    /// queue up behind a slow printer fail instead of piling up.
    fn turn(&self) -> Result<MutexGuard<'_, ()>, DeviceError> {
        let deadline = Instant::now() + BUSY_TIMEOUT;
        loop {
            match self.busy.try_lock() {
                Ok(guard) => return Ok(guard),
                Err(TryLockError::Poisoned(poisoned)) => return Ok(poisoned.into_inner()),
                Err(TryLockError::WouldBlock) if Instant::now() >= deadline => return Err(io(ERROR_BUSY)),
                Err(TryLockError::WouldBlock) => std::thread::sleep(BUSY_POLL),
            }
        }
    }
}

impl DeviceProvider for UsbPrinters {
    fn devices(&self) -> Vec<Device> {
        attached().into_iter().map(|(device, _)| device).collect()
    }

    fn write(&self, device: &Device, data: &[u8]) -> Result<(), DeviceError> {
        if data.is_empty() {
            return Ok(());
        }
        let _turn = self.turn()?;
        let mut pipes = open(device)?;
        let deadline = Instant::now() + WRITE_TIMEOUT;
        for chunk in data.chunks(WRITE_CHUNK_BYTES) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io(ERROR_WRITE_TIMED_OUT));
            }
            let timeout = remaining.min(WRITE_CHUNK_TIMEOUT);
            let Some(completion) = transfer(&mut pipes.out, Buffer::from(chunk), timeout) else {
                return Err(io(ERROR_STUCK));
            };
            match completion.status {
                Ok(()) if completion.actual_len == chunk.len() => {}
                Ok(()) | Err(TransferError::Cancelled) => return Err(io(ERROR_WRITE_TIMED_OUT)),
                Err(error) => return Err(io(error)),
            }
        }
        Ok(())
    }

    fn read(&self, device: &Device) -> Result<Vec<u8>, DeviceError> {
        let _turn = self.turn()?;
        let mut pipes = open(device)?;
        let Some(input) = pipes.input.as_mut() else {
            return Ok(Vec::new());
        };
        let length = read_request_bytes(input.max_packet_size());
        let Some(completion) = transfer(input, Buffer::new(length), READ_TIMEOUT) else {
            return Err(io(ERROR_STUCK));
        };
        match completion.status {
            // Running out of time is the normal answer from a printer with
            // nothing to say; bytes that arrived before then still count.
            Ok(()) | Err(TransferError::Cancelled) => {
                let mut data = completion.buffer.into_vec();
                data.truncate(completion.actual_len);
                Ok(data)
            }
            Err(error) => Err(io(error)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(product: &str) -> UsbIdentity {
        UsbIdentity {
            vendor_id: 0x0A5F,
            product_id: 0x0062,
            serial: "SERIAL0001".to_string(),
            product: product.to_string(),
            manufacturer: "Zebra Technologies".to_string(),
            bus: 2,
            address: 15,
        }
    }

    #[test]
    fn describes_a_printer_the_way_the_reference_does() {
        let device = identity("ZTC ZP 500 (ZPL)").to_device();
        assert_eq!(device.uid, "usb#vid_0a5f&pid_0062#SERIAL0001#bus_002#addr_015#model_ZTC ZP 500 (ZPL)");
        assert_eq!(device.name, "ZP 500 (ZPL) (SERIAL0001)");
        assert_eq!(device.connection, "usb");
        assert_eq!(device.device_type, "printer");
        assert_eq!(device.manufacturer, "Zebra Technologies");
    }

    #[test]
    fn read_requests_are_whole_packets_within_the_limit() {
        for (packet, expected) in [(64, 1024), (512, 1024), (1024, 1024), (100, 1000), (0, 1024), (4096, 4096)] {
            assert_eq!(read_request_bytes(packet), expected, "packet {packet}");
        }
    }

    #[test]
    fn requests_do_not_wait_for_ever_for_a_busy_printer() {
        let printers = UsbPrinters::default();
        let held = printers.busy.lock().unwrap();
        let started = Instant::now();
        assert_eq!(printers.turn().err(), Some(DeviceError::Io(ERROR_BUSY.to_string())));
        assert!(started.elapsed() >= BUSY_TIMEOUT);
        drop(held);
        assert!(printers.turn().is_ok());
    }

    #[test]
    fn an_empty_write_does_not_touch_any_device() {
        let nowhere = identity("ZTC Not Attached").to_device();
        assert_eq!(UsbPrinters::default().write(&nowhere, b""), Ok(()));
    }

    #[test]
    fn a_model_without_the_prefix_is_used_whole() {
        let device = identity("ZD421-203dpi ZPL").to_device();
        assert_eq!(device.name, "ZD421-203dpi ZPL (SERIAL0001)");
        assert!(device.uid.ends_with("#model_ZD421-203dpi ZPL"));
    }
}
