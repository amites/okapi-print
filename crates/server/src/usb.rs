//! USB printers.
//!
//! A printer is opened for each write or read and closed again, so nothing is
//! held while the service is idle and a printer can be unplugged at any time.
//!
//! Printers are always found with `nusb`, so they are described the same way
//! on every system. Data goes through `nusb` too, except to a printer that
//! Windows' own driver holds; see `usbprint.rs`.

use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use nusb::descriptors::TransferType;
use nusb::transfer::{Buffer, Bulk, BulkOrInterrupt, Completion, Direction, EndpointDirection, In, Out, TransferError};
use nusb::{DeviceInfo, MaybeFuture};

use crate::devices::{Device, DeviceError, DeviceProvider, DEVICE_TYPE_PRINTER};
#[cfg(windows)]
use crate::usbprint;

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
/// A printer may finish a read with nothing in it a moment before its answer
/// is ready. The read is then asked again, after this pause, until
/// [`READ_TIMEOUT`] has passed.
const EMPTY_READ_PAUSE: Duration = Duration::from_millis(2);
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
const ERROR_NOT_UNIQUE: &str = "more than one connected printer has this identifier";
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

/// An opened printer.
trait Conversation {
    /// Hands over one piece of data; an error unless all of it was taken.
    fn write(&mut self, chunk: &[u8], timeout: Duration) -> Result<(), DeviceError>;

    /// Asks once for what the printer has to say.
    fn read(&mut self, timeout: Duration) -> Result<ReadAttempt, DeviceError>;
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

/// The one printer with this identifier. Where the system gives no bus
/// number, two alike without serial numbers can share an identifier; a label
/// must not come out of the wrong one.
fn only_match<T>(printers: Vec<(Device, T)>, uid: &str) -> Result<T, DeviceError> {
    let mut matching = printers.into_iter().filter(|(device, _)| device.uid == uid).map(|(_, found)| found);
    match (matching.next(), matching.next()) {
        (Some(only), None) => Ok(only),
        (None, _) => Err(io(ERROR_NOT_CONNECTED)),
        (Some(_), Some(_)) => Err(io(ERROR_NOT_UNIQUE)),
    }
}

fn open(device: &Device) -> Result<Box<dyn Conversation>, DeviceError> {
    let info = only_match(attached(), &device.uid)?;
    // A printer someone has given another driver is still reached directly.
    #[cfg(windows)]
    if let Some(path) = usbprint::path_for(info.instance_id()) {
        return Ok(Box::new(usbprint::Port::open(&path).map_err(io)?));
    }
    Ok(Box::new(open_directly(&info)?))
}

/// Opens a printer no other driver holds.
fn open_directly(info: &DeviceInfo) -> Result<Pipes, DeviceError> {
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

/// What one read transfer came back with.
struct ReadAttempt {
    data: Vec<u8>,
    /// The transfer ran out of time, as opposed to the printer ending it.
    timed_out: bool,
}

/// What a finished read transfer says: the bytes that arrived, and whether it
/// ended because time ran out.
///
/// Running out of time is the normal answer from a printer with nothing to
/// say; bytes that arrived before then still count.
fn read_attempt(
    status: Result<(), TransferError>,
    mut buffer: Vec<u8>,
    received: usize,
) -> Result<ReadAttempt, DeviceError> {
    let timed_out = match status {
        Ok(()) => false,
        Err(TransferError::Cancelled) => true,
        Err(error) => return Err(io(error)),
    };
    buffer.truncate(received);
    Ok(ReadAttempt { data: buffer, timed_out })
}

impl Conversation for Pipes {
    fn write(&mut self, chunk: &[u8], timeout: Duration) -> Result<(), DeviceError> {
        let completion = transfer(&mut self.out, Buffer::from(chunk), timeout).ok_or_else(|| io(ERROR_STUCK))?;
        match completion.status {
            Ok(()) if completion.actual_len == chunk.len() => Ok(()),
            Ok(()) | Err(TransferError::Cancelled) => Err(io(ERROR_WRITE_TIMED_OUT)),
            Err(error) => Err(io(error)),
        }
    }

    fn read(&mut self, timeout: Duration) -> Result<ReadAttempt, DeviceError> {
        let Some(input) = self.input.as_mut() else {
            return Ok(ReadAttempt { data: Vec::new(), timed_out: true });
        };
        let length = read_request_bytes(input.max_packet_size());
        let completion = transfer(input, Buffer::new(length), timeout).ok_or_else(|| io(ERROR_STUCK))?;
        read_attempt(completion.status, completion.buffer.into_vec(), completion.actual_len)
    }
}

#[cfg(windows)]
impl Conversation for usbprint::Port {
    fn write(&mut self, chunk: &[u8], timeout: Duration) -> Result<(), DeviceError> {
        let written = usbprint::Port::write(self, chunk, timeout, CANCEL_GRACE)
            .map_err(io)?
            .ok_or_else(|| io(ERROR_STUCK))?;
        if written.transferred == chunk.len() { Ok(()) } else { Err(io(ERROR_WRITE_TIMED_OUT)) }
    }

    fn read(&mut self, timeout: Duration) -> Result<ReadAttempt, DeviceError> {
        let read = usbprint::Port::read(self, READ_CHUNK_BYTES, timeout, CANCEL_GRACE)
            .map_err(io)?
            .ok_or_else(|| io(ERROR_STUCK))?;
        let mut data = read.buffer;
        data.truncate(read.transferred);
        Ok(ReadAttempt { data, timed_out: read.timed_out })
    }
}

/// Reads until the printer has sent something or `deadline` has passed.
///
/// `attempt` runs one transfer that may take the time it is given. A printer
/// that ends a transfer early with nothing in it has not said it has nothing
/// to say, so it is asked again; without that an answer a few milliseconds
/// away would be reported as no answer and turn up in the next read instead.
fn read_until_data(
    deadline: Instant,
    mut attempt: impl FnMut(Duration) -> Result<ReadAttempt, DeviceError>,
) -> Result<Vec<u8>, DeviceError> {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let read = attempt(remaining)?;
        if !read.data.is_empty() || read.timed_out {
            return Ok(read.data);
        }
        std::thread::sleep(EMPTY_READ_PAUSE);
        // With no more than a pause left, another transfer would only be
        // started to be cancelled at once.
        if deadline.saturating_duration_since(Instant::now()) <= EMPTY_READ_PAUSE {
            return Ok(read.data);
        }
    }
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
        let mut printer = open(device)?;
        let deadline = Instant::now() + WRITE_TIMEOUT;
        for chunk in data.chunks(WRITE_CHUNK_BYTES) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io(ERROR_WRITE_TIMED_OUT));
            }
            printer.write(chunk, remaining.min(WRITE_CHUNK_TIMEOUT))?;
        }
        Ok(())
    }

    fn read(&self, device: &Device) -> Result<Vec<u8>, DeviceError> {
        let _turn = self.turn()?;
        let mut printer = open(device)?;
        read_until_data(Instant::now() + READ_TIMEOUT, |remaining| printer.read(remaining))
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
    fn a_printer_is_only_used_when_its_identifier_names_just_one() {
        let printer = |product: &str| identity(product).to_device();
        let uid = printer("One").uid;
        assert_eq!(only_match(vec![(printer("One"), 1), (printer("Two"), 2)], &uid), Ok(1));
        assert_eq!(only_match(vec![(printer("Two"), 2)], &uid), Err(io(ERROR_NOT_CONNECTED)));
        assert_eq!(only_match(vec![(printer("One"), 1), (printer("One"), 2)], &uid), Err(io(ERROR_NOT_UNIQUE)));
    }

    #[test]
    fn read_requests_are_whole_packets_within_the_limit() {
        for (packet, expected) in [(64, 1024), (512, 1024), (1024, 1024), (100, 1000), (0, 1024), (4096, 4096)] {
            assert_eq!(read_request_bytes(packet), expected, "packet {packet}");
        }
    }

    const ANSWER: &[u8] = b"answer";

    #[test]
    fn a_finished_transfer_gives_only_the_bytes_that_arrived() {
        let read = read_attempt(Ok(()), b"answer and unused space".to_vec(), ANSWER.len()).unwrap();
        assert_eq!(read.data, ANSWER);
        assert!(!read.timed_out);
    }

    #[test]
    fn a_transfer_that_ran_out_of_time_keeps_the_bytes_it_received() {
        let read = read_attempt(Err(TransferError::Cancelled), b"answer....".to_vec(), ANSWER.len()).unwrap();
        assert_eq!(read.data, ANSWER);
        assert!(read.timed_out);

        let nothing = read_attempt(Err(TransferError::Cancelled), vec![0; 64], 0).unwrap();
        assert!(nothing.data.is_empty());
        assert!(nothing.timed_out);
    }

    #[test]
    fn a_transfer_that_failed_is_an_error_even_with_bytes() {
        let failed = read_attempt(Err(TransferError::Disconnected), ANSWER.to_vec(), ANSWER.len());
        assert_eq!(failed.err(), Some(io(TransferError::Disconnected)));
    }

    fn attempt(data: &[u8], timed_out: bool) -> Result<ReadAttempt, DeviceError> {
        Ok(ReadAttempt { data: data.to_vec(), timed_out })
    }

    #[test]
    fn a_read_the_printer_ends_empty_is_asked_again_until_the_answer_comes() {
        let mut attempts = 0;
        let data = read_until_data(Instant::now() + READ_TIMEOUT, |_| {
            attempts += 1;
            if attempts < 3 { attempt(b"", false) } else { attempt(ANSWER, false) }
        });
        assert_eq!(data, Ok(ANSWER.to_vec()));
        assert_eq!(attempts, 3);
    }

    #[test]
    fn a_read_that_runs_out_of_time_reports_what_arrived() {
        let mut attempts = 0;
        let data = read_until_data(Instant::now() + READ_TIMEOUT, |_| {
            attempts += 1;
            attempt(b"", true)
        });
        assert_eq!(data, Ok(Vec::new()));
        assert_eq!(attempts, 1);
    }

    #[test]
    fn a_printer_that_only_ever_ends_reads_empty_is_given_up_on_in_time() {
        let started = Instant::now();
        let mut given = Vec::new();
        let data = read_until_data(started + READ_TIMEOUT, |remaining| {
            given.push(remaining);
            attempt(b"", false)
        });
        assert_eq!(data, Ok(Vec::new()));
        // It stops within one pause of the deadline and never starts a
        // transfer with too little time left to be worth it.
        assert!(started.elapsed() + EMPTY_READ_PAUSE >= READ_TIMEOUT);
        assert!(given.len() > 1);
        assert!(given.iter().all(|remaining| *remaining > EMPTY_READ_PAUSE));
    }

    #[test]
    fn a_failed_read_is_reported_and_not_retried() {
        let mut attempts = 0;
        let data = read_until_data(Instant::now() + READ_TIMEOUT, |_| {
            attempts += 1;
            Err(io(ERROR_STUCK))
        });
        assert_eq!(data, Err(DeviceError::Io(ERROR_STUCK.to_string())));
        assert_eq!(attempts, 1);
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
