//! Replays the fixtures recorded from the reference service against this
//! implementation, over real sockets.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use conformance::http::Target;
use conformance::Options;
use label_print_bridge::devices::{Device, DeviceError, DeviceProvider, NoDevices, DEVICE_TYPE_PRINTER};

mod common;
use common::start;

/// The website the recorded preflight case claims to come from.
const SUITE_ORIGIN: &str = "https://conformance-probe.invalid";
const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/reference");

#[tokio::test(flavor = "multi_thread")]
async fn matches_the_reference_on_every_case_that_needs_no_printer() {
    let (running, data_dir) = start("conformance", &[SUITE_ORIGIN], Arc::new(NoDevices)).await;
    let http = Target::parse(&format!("http://{}", running.http)).unwrap();
    let https = Target::parse(&format!("https://{}", running.https)).unwrap();

    let passed = tokio::task::spawn_blocking(move || {
        let mut options = Options::for_check(http, https, PathBuf::from(FIXTURES));
        options.skip_hardware = true;
        conformance::check(&options)
    })
    .await
    .unwrap();

    running.stop();
    let _ = std::fs::remove_dir_all(data_dir);
    assert_eq!(passed, Ok(true), "see the per-case output above");
}

/// A printer that exists only in memory: it answers the status query the way
/// the recorded printer did, some time after the write, as real ones do.
struct PretendPrinter {
    pending: Mutex<Vec<u8>>,
    writes: Mutex<Vec<Vec<u8>>>,
}

const STATUS_QUERY: &[u8] = b"~HS";
const STATUS_ANSWER: &[u8] =
    b"\x02014,0,0,0812,000,0,0,0,000,0,0,0\x03\r\n\x02001,0,0,0,1,2,4,0,00000000,1,000\x03\r\n\x020000,0\x03\r\n";

impl DeviceProvider for PretendPrinter {
    fn devices(&self) -> Vec<Device> {
        vec![Device {
            name: "Pretend Printer (PRETEND01)".to_string(),
            uid: "usb#vid_0000&pid_0000#PRETEND01#bus_001#addr_002#model_Pretend".to_string(),
            connection: "usb".to_string(),
            device_type: DEVICE_TYPE_PRINTER.to_string(),
            provider: "pretend.Provider".to_string(),
            manufacturer: "Pretend".to_string(),
        }]
    }

    fn write(&self, _device: &Device, data: &[u8]) -> Result<(), DeviceError> {
        self.writes.lock().unwrap().push(data.to_vec());
        if data == STATUS_QUERY {
            self.pending.lock().unwrap().extend_from_slice(STATUS_ANSWER);
        }
        Ok(())
    }

    fn read(&self, _device: &Device) -> Result<Vec<u8>, DeviceError> {
        Ok(std::mem::take(&mut *self.pending.lock().unwrap()))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn matches_the_reference_on_every_case_with_a_pretend_printer() {
    let printer = Arc::new(PretendPrinter {
        pending: Mutex::new(Vec::new()),
        writes: Mutex::new(Vec::new()),
    });
    let (running, data_dir) = start("conformance-printer", &[SUITE_ORIGIN], printer.clone()).await;
    let http = Target::parse(&format!("http://{}", running.http)).unwrap();
    let https = Target::parse(&format!("https://{}", running.https)).unwrap();

    let passed = tokio::task::spawn_blocking(move || {
        conformance::check(&Options::for_check(http, https, PathBuf::from(FIXTURES)))
    })
    .await
    .unwrap();

    running.stop();
    let _ = std::fs::remove_dir_all(data_dir);
    assert_eq!(passed, Ok(true), "see the per-case output above");
    // Nothing but the status query may ever reach a printer from the suite.
    let writes = printer.writes.lock().unwrap();
    assert!(!writes.is_empty());
    assert!(writes.iter().all(|data| data == STATUS_QUERY));
}
