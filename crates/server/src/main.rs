use std::process::ExitCode;
use std::sync::Arc;

use label_print_bridge::cli::{parse, OPTIONS_HELP};
use label_print_bridge::usb::UsbPrinters;

const USAGE: &str = "\
Usage: label-print-bridge [--http-port N] [--https-port N] [--data-dir DIR]
                          [--allow-origin URL]... [--no-prompt]";

#[tokio::main]
async fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let config = match parse(&arguments) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("{error}\n\n{USAGE}\n\n{OPTIONS_HELP}");
            return ExitCode::from(2);
        }
    };
    let running = match label_print_bridge::start(config, Arc::new(UsbPrinters::default())).await {
        Ok(running) => running,
        Err(error) => {
            eprintln!("could not start: {error}");
            return ExitCode::FAILURE;
        }
    };
    println!("Listening on http://{} and https://{}", running.http, running.https);
    let _ = tokio::signal::ctrl_c().await;
    running.stop();
    ExitCode::SUCCESS
}
