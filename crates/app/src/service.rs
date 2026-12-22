//! Runs the print service inside the app and answers what the tray menu and
//! the settings page ask of it.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use label_print_bridge::cli;
use label_print_bridge::devices::{DeviceProvider, DEVICE_TYPE_PRINTER};
use label_print_bridge::Running;
use serde::{Deserialize, Serialize};
use tokio::runtime::Runtime;

use crate::login::LoginItem;
use crate::strings::{ERROR_NOT_RUNNING, ERROR_OPEN_FOLDER, ERROR_PORTS_IN_USE, ERROR_UNKNOWN_PRINTER};

enum State {
    Running(Running),
    Stopped(String),
}

pub struct Service {
    runtime: Runtime,
    arguments: Vec<String>,
    data_dir: PathBuf,
    printers: Arc<dyn DeviceProvider>,
    login: LoginItem,
    state: Mutex<State>,
}

/// Everything the tray menu and the settings page show, at one moment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub running: bool,
    pub http_port: Option<u16>,
    pub https_port: Option<u16>,
    /// Why the service is not running, when it is not.
    pub error: Option<String>,
    pub printers: Vec<Printer>,
    /// The printer the user chose as the default, connected or not.
    pub chosen_printer: Option<String>,
    pub allowed: Vec<String>,
    pub blocked: Vec<String>,
    pub start_at_login: bool,
    pub version: &'static str,
    pub data_dir: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Printer {
    pub uid: String,
    pub name: String,
    pub connection: String,
    /// The printer a website gets when it asks for the default one.
    pub is_default: bool,
}

/// What the settings page can ask for. Every kind is written with braces so
/// that a request carrying anything extra is refused.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "action", rename_all = "camelCase", deny_unknown_fields)]
pub enum Action {
    /// The page has loaded and wants the current state.
    Ready {},
    Allow { origin: String },
    Block { origin: String },
    Forget { origin: String },
    /// `None` goes back to the first printer found.
    SetDefaultPrinter { uid: Option<String> },
    SetStartAtLogin { enabled: bool },
    /// Start the service again after it failed to start.
    Retry {},
    OpenDataFolder {},
}

impl Service {
    /// Checks the options; nothing is started yet.
    pub fn new(arguments: Vec<String>, printers: Arc<dyn DeviceProvider>, login: LoginItem) -> Result<Service, String> {
        let data_dir = cli::parse(&arguments)?.data_dir;
        let runtime = Runtime::new().map_err(|error| error.to_string())?;
        Ok(Service {
            runtime,
            arguments,
            data_dir,
            printers,
            login,
            state: Mutex::new(State::Stopped(String::new())),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Starts the service unless it is running. A failure is kept and shown
    /// in the snapshot.
    pub fn start(&self) {
        let mut state = self.state();
        if matches!(*state, State::Running(_)) {
            return;
        }
        let started = cli::parse(&self.arguments)
            .map_err(|error| error.to_string())
            .and_then(|config| {
                self.runtime
                    .block_on(label_print_bridge::start(config, self.printers.clone()))
                    .map_err(|error| match error.kind() {
                        std::io::ErrorKind::AddrInUse => ERROR_PORTS_IN_USE.to_string(),
                        _ => error.to_string(),
                    })
            });
        *state = match started {
            Ok(running) => State::Running(running),
            Err(error) => State::Stopped(error),
        };
    }

    pub fn stop(&self) {
        let stopped = std::mem::replace(&mut *self.state(), State::Stopped(String::new()));
        if let State::Running(running) = stopped {
            running.stop();
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        let state = self.state();
        let mut snapshot = Snapshot {
            running: false,
            http_port: None,
            https_port: None,
            error: None,
            printers: Vec::new(),
            chosen_printer: None,
            allowed: Vec::new(),
            blocked: Vec::new(),
            start_at_login: self.login.enabled(),
            version: env!("CARGO_PKG_VERSION"),
            data_dir: self.data_dir.display().to_string(),
        };
        match &*state {
            State::Stopped(error) => snapshot.error = Some(error.clone()).filter(|error| !error.is_empty()),
            State::Running(running) => {
                let websites = running.approvals.websites();
                let default = running.devices.default_device(DEVICE_TYPE_PRINTER).map(|device| device.uid);
                snapshot.running = true;
                snapshot.http_port = Some(running.http.port());
                snapshot.https_port = Some(running.https.port());
                snapshot.printers = running
                    .devices
                    .devices()
                    .into_iter()
                    .filter(|device| device.device_type == DEVICE_TYPE_PRINTER)
                    .map(|device| Printer {
                        is_default: default.as_deref() == Some(device.uid.as_str()),
                        uid: device.uid,
                        name: device.name,
                        connection: device.connection,
                    })
                    .collect();
                snapshot.chosen_printer = running.preferences.default_printer();
                snapshot.allowed = websites.allowed;
                snapshot.blocked = websites.blocked;
            }
        }
        snapshot
    }

    /// Does what the settings page asked. The error, if any, is for the
    /// user to read.
    pub fn apply(&self, action: Action) -> Result<(), String> {
        match action {
            Action::Ready {} => Ok(()),
            Action::Retry {} => {
                self.start();
                Ok(())
            }
            Action::SetStartAtLogin { enabled } => self.login.set(enabled),
            Action::OpenDataFolder {} => open_folder(&self.data_dir),
            Action::Allow { origin } => self.running(|running| running.approvals.allow(&origin).map_err(text)),
            Action::Block { origin } => self.running(|running| running.approvals.block(&origin).map_err(text)),
            Action::Forget { origin } => self.running(|running| running.approvals.forget(&origin).map_err(text)),
            Action::SetDefaultPrinter { uid } => self.running(|running| {
                // Only a printer that is here now can be chosen, so the
                // page cannot save some other text.
                let known = |uid: &String| running.devices.devices().iter().any(|device| device.uid == *uid);
                if uid.as_ref().is_some_and(|uid| !known(uid)) {
                    return Err(ERROR_UNKNOWN_PRINTER.to_string());
                }
                running.preferences.set_default_printer(uid).map_err(text)
            }),
        }
    }

    fn running<T>(&self, change: impl FnOnce(&Running) -> Result<T, String>) -> Result<T, String> {
        match &*self.state() {
            State::Running(running) => change(running),
            State::Stopped(_) => Err(ERROR_NOT_RUNNING.to_string()),
        }
    }
}

fn text(error: std::io::Error) -> String {
    error.to_string()
}

/// Shows the folder in the system's file manager.
fn open_folder(folder: &Path) -> Result<(), String> {
    let program = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(windows) {
        "explorer"
    } else {
        "xdg-open"
    };
    let failed = |error: std::io::Error| format!("{ERROR_OPEN_FOLDER} {}: {error}", folder.display());
    if !folder.is_dir() {
        return Err(failed(std::io::ErrorKind::NotFound.into()));
    }
    let mut child = std::process::Command::new(program).arg(folder).spawn().map_err(failed)?;
    // Waited for off to the side, so the finished helper is not left behind.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use label_print_bridge::cli::{FLAG_DATA_DIR, FLAG_HTTPS_PORT, FLAG_HTTP_PORT, FLAG_NO_PROMPT};
    use label_print_bridge::devices::{Device, DeviceError};

    const SITE: &str = "https://app.example.test";
    const FIRST: &str = "usb#first";
    const SECOND: &str = "usb#second";

    struct Two;

    fn printer(uid: &str) -> Device {
        Device {
            name: format!("Printer {uid}"),
            uid: uid.to_string(),
            connection: "usb".to_string(),
            device_type: DEVICE_TYPE_PRINTER.to_string(),
            provider: "example.Provider".to_string(),
            manufacturer: "Example".to_string(),
        }
    }

    impl DeviceProvider for Two {
        fn devices(&self) -> Vec<Device> {
            vec![printer(FIRST), printer(SECOND)]
        }

        fn write(&self, _device: &Device, _data: &[u8]) -> Result<(), DeviceError> {
            Ok(())
        }

        fn read(&self, _device: &Device) -> Result<Vec<u8>, DeviceError> {
            Ok(Vec::new())
        }
    }

    fn arguments(name: &str, http_port: u16) -> Vec<String> {
        let dir = std::env::temp_dir().join(format!("label-print-bridge-app-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        [
            FLAG_HTTP_PORT,
            &http_port.to_string(),
            FLAG_HTTPS_PORT,
            "0",
            FLAG_DATA_DIR,
            dir.to_str().unwrap(),
            FLAG_NO_PROMPT,
        ]
        .iter()
        .map(|item| item.to_string())
        .collect()
    }

    fn service(name: &str) -> Service {
        let service = Service::new(arguments(name, 0), Arc::new(Two), LoginItem::unavailable()).unwrap();
        service.start();
        service
    }

    #[test]
    fn bad_options_are_refused_before_anything_starts() {
        let bad = vec!["--nope".to_string(), "1".to_string()];
        assert!(Service::new(bad, Arc::new(Two), LoginItem::unavailable()).is_err());
    }

    #[test]
    fn a_started_service_reports_its_ports_and_printers() {
        let service = service("running");
        let snapshot = service.snapshot();
        assert!(snapshot.running);
        assert!(snapshot.http_port.is_some_and(|port| port != 0));
        assert!(snapshot.https_port.is_some_and(|port| port != 0));
        assert_eq!(snapshot.error, None);
        let defaults: Vec<bool> = snapshot.printers.iter().map(|printer| printer.is_default).collect();
        assert_eq!(defaults, [true, false]);
        assert!(!snapshot.start_at_login);
        service.stop();
        assert!(!service.snapshot().running);
    }

    #[test]
    fn websites_can_be_allowed_blocked_and_forgotten() {
        let service = service("websites");
        service.apply(Action::Allow { origin: SITE.to_string() }).unwrap();
        assert_eq!(service.snapshot().allowed, [SITE]);
        service.apply(Action::Block { origin: SITE.to_string() }).unwrap();
        let snapshot = service.snapshot();
        assert!(snapshot.allowed.is_empty());
        assert_eq!(snapshot.blocked, [SITE]);
        service.apply(Action::Forget { origin: SITE.to_string() }).unwrap();
        assert!(service.snapshot().blocked.is_empty());

        let refused = service.apply(Action::Allow { origin: "not a website".to_string() });
        assert!(refused.is_err());
        assert!(service.snapshot().allowed.is_empty());
        service.stop();
    }

    #[test]
    fn only_a_connected_printer_can_be_made_the_default() {
        let service = service("printers");
        service.apply(Action::SetDefaultPrinter { uid: Some(SECOND.to_string()) }).unwrap();
        let snapshot = service.snapshot();
        assert_eq!(snapshot.chosen_printer.as_deref(), Some(SECOND));
        let defaults: Vec<bool> = snapshot.printers.iter().map(|printer| printer.is_default).collect();
        assert_eq!(defaults, [false, true]);

        let refused = service.apply(Action::SetDefaultPrinter { uid: Some("usb#other".to_string()) });
        assert_eq!(refused, Err(ERROR_UNKNOWN_PRINTER.to_string()));
        assert_eq!(service.snapshot().chosen_printer.as_deref(), Some(SECOND));

        service.apply(Action::SetDefaultPrinter { uid: None }).unwrap();
        assert_eq!(service.snapshot().chosen_printer, None);
        service.stop();
    }

    #[test]
    fn a_port_in_use_is_explained_and_can_be_tried_again() {
        let holder = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = holder.local_addr().unwrap().port();
        let service = Service::new(arguments("in-use", port), Arc::new(Two), LoginItem::unavailable()).unwrap();
        service.start();
        let snapshot = service.snapshot();
        assert!(!snapshot.running);
        assert_eq!(snapshot.error.as_deref(), Some(ERROR_PORTS_IN_USE));
        assert_eq!(
            service.apply(Action::Allow { origin: SITE.to_string() }),
            Err(ERROR_NOT_RUNNING.to_string())
        );

        drop(holder);
        service.apply(Action::Retry {}).unwrap();
        let snapshot = service.snapshot();
        assert!(snapshot.running);
        assert_eq!(snapshot.http_port, Some(port));
        service.stop();
    }

    #[test]
    fn start_at_login_fails_plainly_where_it_is_unavailable() {
        let service = service("login");
        assert!(service.apply(Action::SetStartAtLogin { enabled: true }).is_err());
        service.stop();
    }

    #[test]
    fn requests_from_the_page_are_read_strictly() {
        let read = |text: &str| serde_json::from_str::<Action>(text);
        assert_eq!(read(r#"{"action":"ready"}"#).unwrap(), Action::Ready {});
        assert_eq!(
            read(r#"{"action":"allow","origin":"https://a.example.test"}"#).unwrap(),
            Action::Allow { origin: "https://a.example.test".to_string() }
        );
        assert_eq!(
            read(r#"{"action":"setDefaultPrinter","uid":null}"#).unwrap(),
            Action::SetDefaultPrinter { uid: None }
        );
        assert_eq!(
            read(r#"{"action":"setStartAtLogin","enabled":true}"#).unwrap(),
            Action::SetStartAtLogin { enabled: true }
        );
        for bad in [
            "",
            "hi",
            r#"{"action":"quit"}"#,
            r#"{"action":"allow"}"#,
            r#"{"action":"allow","origin":1}"#,
            r#"{"action":"ready","extra":1}"#,
        ] {
            assert!(read(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_page_gets_the_names_it_expects() {
        let service = service("names");
        let value = serde_json::to_value(service.snapshot()).unwrap();
        for key in ["running", "httpPort", "httpsPort", "error", "printers", "chosenPrinter", "allowed", "blocked", "startAtLogin", "version", "dataDir"] {
            assert!(value.get(key).is_some(), "{key}");
        }
        assert!(value["printers"][0].get("isDefault").is_some());
        service.stop();
    }
}
