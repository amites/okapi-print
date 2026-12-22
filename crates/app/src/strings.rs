//! Every piece of text the app shows outside the settings page, which keeps
//! its own in `assets/settings.html`.

pub const APP_NAME: &str = "Label Print Bridge";
/// The name the start-at-login entry is saved under.
pub const LOGIN_ITEM_NAME: &str = "label-print-bridge";

pub const MENU_SETTINGS: &str = "Settings…";
pub const MENU_START_AT_LOGIN: &str = "Start at login";
pub const MENU_QUIT: &str = "Quit";
#[cfg(target_os = "macos")]
pub const MENU_EDIT: &str = "Edit";

pub const STATUS_STARTING: &str = "Starting…";
pub const STATUS_STOPPED: &str = "Not running";
pub const PRINTERS_NONE: &str = "No printers connected";
pub const PRINTERS_MANY_SUFFIX: &str = "printers connected";

pub fn status_running(http: u16, https: u16) -> String {
    format!("Running on ports {http} and {https}")
}

pub fn printers(names: &[String]) -> String {
    match names {
        [] => PRINTERS_NONE.to_string(),
        [only] => only.clone(),
        many => format!("{} {PRINTERS_MANY_SUFFIX}", many.len()),
    }
}

pub const ERROR_PORTS_IN_USE: &str = "Another program is using the printer ports. Quit Zebra Browser Print, or \
     another copy of this app, then choose Try again.";
pub const ERROR_UNKNOWN_REQUEST: &str = "The settings page sent a request this app does not understand.";
pub const ERROR_NOT_RUNNING: &str = "The service is not running, so this cannot be changed right now.";
pub const ERROR_UNKNOWN_PRINTER: &str = "That printer is no longer connected.";
pub const ERROR_LOGIN_UNAVAILABLE: &str = "Starting at login is not available on this system.";
pub const ERROR_OPEN_FOLDER: &str = "Could not open the folder";

/// Opens the settings window as soon as the app starts.
pub const FLAG_SHOW_SETTINGS: &str = "--show-settings";

pub const USAGE: &str = "\
Usage: label-print-bridge-app [--show-settings] [--http-port N] [--https-port N]
                              [--data-dir DIR] [--allow-origin URL]... [--no-prompt]

--show-settings Open the settings window at start, not only the tray icon.";
