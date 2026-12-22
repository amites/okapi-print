//! The print service as a desktop app: an icon in the menu bar or system
//! tray, and a settings window.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod login;
mod service;
mod strings;

use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use label_print_bridge::cli::OPTIONS_HELP;
use label_print_bridge::usb::UsbPrinters;
use muda::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tao::dpi::LogicalSize;
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop, EventLoopBuilder};
use tao::window::{Window, WindowBuilder};
use tray_icon::{TrayIcon, TrayIconBuilder};
use wry::{WebView, WebViewBuilder};

use login::LoginItem;
use service::{Action, Service, Snapshot};

const SETTINGS_PAGE: &str = include_str!("../assets/settings.html");
/// Black on clear; macOS draws it in the menu bar's own colour.
#[cfg(target_os = "macos")]
const TRAY_IMAGE: &[u8] = include_bytes!("../assets/tray-template.png");
#[cfg(not(target_os = "macos"))]
const TRAY_IMAGE: &[u8] = include_bytes!("../assets/icon-64.png");
#[cfg(not(target_os = "macos"))]
const WINDOW_IMAGE: &[u8] = include_bytes!("../assets/icon-64.png");

const WINDOW_SIZE: LogicalSize<f64> = LogicalSize::new(520.0, 640.0);
const WINDOW_MIN_SIZE: LogicalSize<f64> = LogicalSize::new(420.0, 360.0);
/// How often the printers and the service are looked at again.
const REFRESH_EVERY: Duration = Duration::from_secs(2);
/// The address a page built into the app is given. The settings window may
/// show nothing else, so it can never be sent to a website.
const PAGE_ADDRESS: &str = "about:blank";
/// Some systems report the built-in page as a document of this kind while
/// it loads. Only the very first load may be one.
const PAGE_ADDRESS_WHILE_LOADING: &str = "data:text/html";

/// Whether the settings window may go to `address`. `first` is true for the
/// first navigation the window ever makes, which is the built-in page.
fn may_show(address: &str, first: bool) -> bool {
    address == PAGE_ADDRESS || (first && address.starts_with(PAGE_ADDRESS_WHILE_LOADING))
}
const SCRIPT_UPDATE: &str = "window.bridge && window.bridge.update";
const SCRIPT_FAILED: &str = "window.bridge && window.bridge.failed";

enum UserEvent {
    Menu(MenuEvent),
    /// A request from the settings page.
    Page(String),
    Refreshed(Box<Snapshot>),
}

struct Tray {
    _icon: TrayIcon,
    /// Kept for as long as the app runs; see [`install_edit_menu`].
    #[cfg(target_os = "macos")]
    _edit_menu: Option<Menu>,
    status: MenuItem,
    printers: MenuItem,
    settings: MenuItem,
    start_at_login: CheckMenuItem,
    quit: MenuItem,
}

fn decode(png: &[u8]) -> (Vec<u8>, u32, u32) {
    // The images are built into the program, so they always decode.
    let image = image::load_from_memory(png).expect("built-in image").into_rgba8();
    let (width, height) = image.dimensions();
    (image.into_raw(), width, height)
}

impl Tray {
    fn new() -> Result<Tray, String> {
        let status = MenuItem::new(strings::STATUS_STARTING, false, None);
        let printers = MenuItem::new(strings::PRINTERS_NONE, false, None);
        let settings = MenuItem::new(strings::MENU_SETTINGS, true, None);
        let start_at_login = CheckMenuItem::new(strings::MENU_START_AT_LOGIN, true, false, None);
        let quit = MenuItem::new(strings::MENU_QUIT, true, None);
        let menu = Menu::new();
        menu.append_items(&[
            &status,
            &printers,
            &PredefinedMenuItem::separator(),
            &settings,
            &start_at_login,
            &PredefinedMenuItem::separator(),
            &quit,
        ])
        .map_err(|error| error.to_string())?;

        let (pixels, width, height) = decode(TRAY_IMAGE);
        let image = tray_icon::Icon::from_rgba(pixels, width, height).map_err(|error| error.to_string())?;
        let builder = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip(strings::APP_NAME);
        #[cfg(target_os = "macos")]
        let builder = builder.with_icon_templated(image);
        #[cfg(not(target_os = "macos"))]
        let builder = builder.with_icon(image);
        let icon = builder.build().map_err(|error| error.to_string())?;
        Ok(Tray {
            _icon: icon,
            #[cfg(target_os = "macos")]
            _edit_menu: install_edit_menu(),
            status,
            printers,
            settings,
            start_at_login,
            quit,
        })
    }

    fn show(&self, snapshot: &Snapshot) {
        let status = match (snapshot.http_port, snapshot.https_port) {
            (Some(http), Some(https)) => strings::status_running(http, https),
            _ => strings::STATUS_STOPPED.to_string(),
        };
        let names: Vec<String> = snapshot.printers.iter().map(|printer| printer.name.clone()).collect();
        self.status.set_text(status);
        self.printers.set_text(strings::printers(&names));
        self.start_at_login.set_checked(snapshot.start_at_login);
    }
}

/// Lets the settings page's text field take cut, copy and paste from the
/// keyboard on macOS, where those keys go through the application menu.
#[cfg(target_os = "macos")]
fn install_edit_menu() -> Option<Menu> {
    use muda::Submenu;
    let edit = Submenu::with_items(
        strings::MENU_EDIT,
        true,
        &[
            &PredefinedMenuItem::undo(None),
            &PredefinedMenuItem::redo(None),
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::cut(None),
            &PredefinedMenuItem::copy(None),
            &PredefinedMenuItem::paste(None),
            &PredefinedMenuItem::select_all(None),
        ],
    )
    .ok()?;
    // The first menu is the application's own; it has to be there.
    let app = Submenu::with_items(strings::APP_NAME, true, &[&PredefinedMenuItem::close_window(None)]).ok()?;
    let menu = Menu::with_items(&[&app, &edit]).ok()?;
    menu.init_for_nsapp();
    Some(menu)
}

fn build_window(event_loop: &EventLoop<UserEvent>) -> Result<Window, String> {
    let builder = WindowBuilder::new()
        .with_title(strings::APP_NAME)
        .with_inner_size(WINDOW_SIZE)
        .with_min_inner_size(WINDOW_MIN_SIZE)
        .with_visible(false);
    #[cfg(not(target_os = "macos"))]
    let builder = {
        let (pixels, width, height) = decode(WINDOW_IMAGE);
        builder.with_window_icon(tao::window::Icon::from_rgba(pixels, width, height).ok())
    };
    builder.build(event_loop).map_err(|error| error.to_string())
}

fn build_page(window: &Window, event_loop: &EventLoop<UserEvent>) -> Result<WebView, String> {
    let proxy = event_loop.create_proxy();
    let navigated = std::sync::atomic::AtomicBool::new(false);
    let builder = WebViewBuilder::new()
        .with_html(SETTINGS_PAGE)
        .with_devtools(false)
        .with_navigation_handler(move |address| {
            let first = !navigated.swap(true, std::sync::atomic::Ordering::SeqCst);
            may_show(&address, first)
        })
        .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
        .with_ipc_handler(move |request| {
            let _ = proxy.send_event(UserEvent::Page(request.into_body()));
        });
    #[cfg(not(target_os = "linux"))]
    let page = builder.build(window);
    #[cfg(target_os = "linux")]
    let page = {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        // A tao window on Linux is a GTK window with a box to draw in.
        match window.default_vbox() {
            Some(container) => builder.build_gtk(container),
            None => builder.build(window),
        }
    };
    page.map_err(|error| error.to_string())
}

/// Hands the page a value by calling one of its functions. JSON is also
/// valid JavaScript, so the value cannot be read as anything but data.
fn tell_page(page: &WebView, function: &str, value: &impl serde::Serialize) {
    if let Ok(json) = serde_json::to_string(value) {
        let _ = page.evaluate_script(&format!("{function}({json})"));
    }
}

fn main() -> ExitCode {
    let mut arguments: Vec<String> = std::env::args().skip(1).collect();
    // This option is the app's own; the rest are the service's.
    let show_settings = arguments.iter().any(|argument| argument == strings::FLAG_SHOW_SETTINGS);
    arguments.retain(|argument| argument != strings::FLAG_SHOW_SETTINGS);
    let printers = Arc::new(UsbPrinters::default());
    let service = match Service::new(arguments, printers, LoginItem::for_this_app()) {
        Ok(service) => Arc::new(service),
        Err(error) => {
            eprintln!("{error}\n\n{}\n\n{OPTIONS_HELP}", strings::USAGE);
            return ExitCode::from(2);
        }
    };
    service.start();

    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    #[cfg(target_os = "macos")]
    {
        use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};
        // A menu bar app: no icon in the Dock.
        event_loop.set_activation_policy(ActivationPolicy::Accessory);
    }

    let proxy = event_loop.create_proxy();
    MenuEvent::set_event_handler(Some(Arc::new(move |event| {
        let _ = proxy.send_event(UserEvent::Menu(event));
    })));

    let (window, page) = match build_window(&event_loop).and_then(|window| {
        let page = build_page(&window, &event_loop)?;
        Ok((window, page))
    }) {
        Ok(built) => built,
        Err(error) => {
            eprintln!("{error}");
            service.stop();
            return ExitCode::FAILURE;
        }
    };

    // The regular look at the printers and the service happens on its own
    // thread. The menu and the page also look once when the user acts.
    {
        let (service, proxy) = (service.clone(), event_loop.create_proxy());
        std::thread::spawn(move || loop {
            if proxy.send_event(UserEvent::Refreshed(Box::new(service.snapshot()))).is_err() {
                return;
            }
            std::thread::sleep(REFRESH_EVERY);
        });
    }

    let mut tray: Option<Tray> = None;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        let show = |snapshot: &Snapshot, tray: &Option<Tray>| {
            if let Some(tray) = tray {
                tray.show(snapshot);
            }
            tell_page(&page, SCRIPT_UPDATE, snapshot);
        };
        match event {
            // The tray icon can only be made once the event loop is running.
            Event::NewEvents(StartCause::Init) => {
                match Tray::new() {
                    Ok(made) => tray = Some(made),
                    Err(error) => {
                        // Without the icon there is no way to reach the app.
                        eprintln!("{error}");
                        service.stop();
                        *control_flow = ControlFlow::ExitWithCode(1);
                        return;
                    }
                }
                show(&service.snapshot(), &tray);
                if show_settings {
                    window.set_visible(true);
                    window.set_focus();
                }
            }
            Event::UserEvent(UserEvent::Refreshed(snapshot)) => show(&snapshot, &tray),
            Event::UserEvent(UserEvent::Page(request)) => {
                let done = serde_json::from_str::<Action>(&request)
                    .map_err(|_| strings::ERROR_UNKNOWN_REQUEST.to_string())
                    .and_then(|action| service.apply(action));
                if let Err(error) = done {
                    tell_page(&page, SCRIPT_FAILED, &error);
                }
                show(&service.snapshot(), &tray);
            }
            Event::UserEvent(UserEvent::Menu(event)) => {
                let Some(menu) = &tray else { return };
                if event.id == *menu.settings.id() {
                    show(&service.snapshot(), &tray);
                    window.set_visible(true);
                    window.set_focus();
                } else if event.id == *menu.start_at_login.id() {
                    let wanted = menu.start_at_login.is_checked();
                    if let Err(error) = service.apply(Action::SetStartAtLogin { enabled: wanted }) {
                        tell_page(&page, SCRIPT_FAILED, &error);
                    }
                    show(&service.snapshot(), &tray);
                } else if event.id == *menu.quit.id() {
                    service.stop();
                    // Dropped here so the icon leaves the menu bar at once.
                    tray = None;
                    *control_flow = ControlFlow::Exit;
                }
            }
            // Closing the window leaves the app running in the menu bar.
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => window.set_visible(false),
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_settings_window_only_shows_the_built_in_page() {
        assert!(may_show("about:blank", true));
        assert!(may_show("about:blank", false));
        assert!(may_show("data:text/html;charset=utf-8,%3Chtml%3E", true));
        // Once the page is up, no other document is accepted, whatever it is.
        assert!(!may_show("data:text/html,<script>1</script>", false));
        for address in ["https://example.test/", "http://127.0.0.1:9100/", "file:///etc/hosts", "about:srcdoc", "data:image/png,x", ""] {
            assert!(!may_show(address, true), "{address}");
            assert!(!may_show(address, false), "{address}");
        }
    }
}
