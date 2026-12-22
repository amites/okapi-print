//! Lists the USB printers the service can see and, with `--status`, asks each
//! one for its status. The status query prints nothing. Ends with a failure if any
//! printer could not be written to or read from.

use std::process::ExitCode;

use label_print_bridge::devices::DeviceProvider;
use label_print_bridge::usb::UsbPrinters;

const FLAG_STATUS: &str = "--status";
const STATUS_QUERY: &[u8] = b"~HS";
const READ_ATTEMPTS: usize = 20;

fn main() -> ExitCode {
    let ask_status = std::env::args().any(|argument| argument == FLAG_STATUS);
    let printers = UsbPrinters::default();
    let devices = printers.devices();
    let mut failed = false;
    if devices.is_empty() {
        println!("No USB printers found.");
    }
    for device in devices {
        println!("{}", device.to_json());
        if !ask_status {
            continue;
        }
        let started = std::time::Instant::now();
        match printers.write(&device, STATUS_QUERY) {
            Ok(()) => println!("  wrote status query in {:?}", started.elapsed()),
            Err(error) => {
                println!("  write failed: {error:?}");
                failed = true;
                continue;
            }
        }
        for attempt in 1..=READ_ATTEMPTS {
            let started = std::time::Instant::now();
            match printers.read(&device) {
                Ok(data) => println!(
                    "  read {attempt}: {} bytes in {:?} {:?}",
                    data.len(),
                    started.elapsed(),
                    String::from_utf8_lossy(&data)
                ),
                Err(error) => {
                    println!("  read {attempt} failed: {error:?}");
                    failed = true;
                }
            }
        }
    }
    if failed { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}
