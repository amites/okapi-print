use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use label_print_bridge::approval::{NoPrompter, Prompter};
use label_print_bridge::dialog::DialogPrompter;
use label_print_bridge::usb::UsbPrinters;
use label_print_bridge::{Config, DEFAULT_HTTPS_PORT, DEFAULT_HTTP_PORT};

const FLAG_HTTP_PORT: &str = "--http-port";
const FLAG_HTTPS_PORT: &str = "--https-port";
const FLAG_DATA_DIR: &str = "--data-dir";
const FLAG_ALLOW_ORIGIN: &str = "--allow-origin";
const FLAG_NO_PROMPT: &str = "--no-prompt";
const APP_DIR_NAME: &str = "label-print-bridge";

const USAGE: &str = "\
Usage: label-print-bridge [--http-port N] [--https-port N] [--data-dir DIR]
                          [--allow-origin URL]... [--no-prompt]

--allow-origin  A website allowed to use the service while it runs, such as
                https://app.example.com. Repeat for more than one.
--no-prompt     Refuse every other website instead of asking in a dialog.
                Answers saved earlier still apply.
--data-dir      Where the HTTPS certificate, its private key and the saved
                answers about websites are kept.";

/// The per-user directory for this program's files.
fn default_data_dir() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support").join(APP_DIR_NAME)
    } else if cfg!(windows) {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or(home)
            .join(APP_DIR_NAME)
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"))
            .join(APP_DIR_NAME)
    }
}

fn parse(arguments: &[String]) -> Result<Config, String> {
    let mut config = Config {
        http_port: DEFAULT_HTTP_PORT,
        https_port: DEFAULT_HTTPS_PORT,
        data_dir: default_data_dir(),
        allowed_origins: Vec::new(),
        prompter: Arc::new(DialogPrompter::default()),
    };
    let mut rest = arguments.iter();
    while let Some(flag) = rest.next() {
        if flag == FLAG_NO_PROMPT {
            config.prompter = Arc::new(NoPrompter) as Arc<dyn Prompter>;
            continue;
        }
        let value = rest.next().ok_or_else(|| format!("{flag} needs a value"))?;
        let port = || value.parse::<u16>().map_err(|_| format!("{flag}: {value} is not a port"));
        match flag.as_str() {
            FLAG_HTTP_PORT => config.http_port = port()?,
            FLAG_HTTPS_PORT => config.https_port = port()?,
            FLAG_DATA_DIR => config.data_dir = PathBuf::from(value),
            FLAG_ALLOW_ORIGIN => config.allowed_origins.push(value.clone()),
            other => return Err(format!("unknown option {other}")),
        }
    }
    Ok(config)
}

#[tokio::main]
async fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let config = match parse(&arguments) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("{error}\n\n{USAGE}");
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

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(list: &[&str]) -> Vec<String> {
        list.iter().map(|item| item.to_string()).collect()
    }

    #[test]
    fn defaults_to_the_protocol_ports_and_no_websites() {
        let config = parse(&[]).unwrap();
        assert_eq!((config.http_port, config.https_port), (9100, 9101));
        assert!(config.allowed_origins.is_empty());
    }

    #[test]
    fn collects_allowed_origins() {
        let config = parse(&arguments(&[
            FLAG_ALLOW_ORIGIN, "https://a.example.test", FLAG_ALLOW_ORIGIN, "https://b.example.test",
            FLAG_HTTP_PORT, "19100",
        ]))
        .unwrap();
        assert_eq!(config.allowed_origins.len(), 2);
        assert_eq!(config.http_port, 19100);
    }

    #[test]
    fn the_dialog_can_be_turned_off_anywhere_on_the_command_line() {
        // A website nobody is asked about is refused by this prompter.
        let config = parse(&arguments(&[FLAG_NO_PROMPT, FLAG_HTTP_PORT, "19100", FLAG_NO_PROMPT])).unwrap();
        assert_eq!(config.http_port, 19100);
        assert_eq!(config.prompter.ask("https://a.example.test"), None);
    }

    #[test]
    fn rejects_bad_arguments() {
        assert!(parse(&arguments(&[FLAG_HTTP_PORT])).is_err());
        assert!(parse(&arguments(&[FLAG_HTTP_PORT, "x"])).is_err());
        assert!(parse(&arguments(&["--nope", "1"])).is_err());
    }
}
