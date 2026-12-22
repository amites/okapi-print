//! The command-line options, shared by every program that starts the
//! service.

use std::path::PathBuf;
use std::sync::Arc;

use crate::approval::{NoPrompter, Prompter};
use crate::dialog::DialogPrompter;
use crate::{Config, DEFAULT_HTTPS_PORT, DEFAULT_HTTP_PORT};

pub const FLAG_HTTP_PORT: &str = "--http-port";
pub const FLAG_HTTPS_PORT: &str = "--https-port";
pub const FLAG_DATA_DIR: &str = "--data-dir";
pub const FLAG_ALLOW_ORIGIN: &str = "--allow-origin";
pub const FLAG_NO_PROMPT: &str = "--no-prompt";
const APP_DIR_NAME: &str = "label-print-bridge";

/// What the options mean; a program puts its own usage line above this.
pub const OPTIONS_HELP: &str = "\
--http-port     Port for http; 9100 unless given.
--https-port    Port for https; 9101 unless given.
--allow-origin  A website allowed to use the service while it runs, such as
                https://app.example.com. Repeat for more than one.
--no-prompt     Refuse every other website instead of asking in a dialog.
                Answers saved earlier still apply.
--data-dir      Where the HTTPS certificate, its private key, the saved
                answers about websites and the settings are kept.";

/// The per-user directory for this program's files.
pub fn default_data_dir() -> PathBuf {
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

/// Turns the arguments after the program name into a configuration.
pub fn parse(arguments: &[String]) -> Result<Config, String> {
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
