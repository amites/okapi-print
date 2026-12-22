//! The dialog that asks the user about a website.
//!
//! On macOS it is shown with the system's own `osascript`. The website's
//! address and every other piece of text reach the script as arguments, never
//! as script text, and only addresses that passed the check in `origin.rs`
//! get this far. On Windows it is an ordinary message box. Other systems have
//! no dialog yet; there, websites are added
//! in the app's settings window or named when the service starts.

use std::time::Duration;

use crate::approval::{Answer, Prompter};

#[cfg(any(target_os = "macos", windows))]
const TITLE: &str = "label-print-bridge";
const QUESTION_BEFORE: &str = "The website ";
const QUESTION_AFTER: &str = " wants to use the label printers connected to this computer.\n\n\
Allow it only if you are using that website to print right now. Your answer is remembered.";
#[cfg(any(target_os = "macos", windows))]
const BUTTON_BLOCK: &str = "Block";
#[cfg(any(target_os = "macos", windows))]
const BUTTON_ALLOW: &str = "Allow";

/// The dialog closes by itself after this long. Shorter than the time a
/// request waits, so the request that raised it sees the outcome.
pub const DEFAULT_PATIENCE: Duration = Duration::from_secs(30);

pub fn question(origin: &str) -> String {
    format!("{QUESTION_BEFORE}{origin}{QUESTION_AFTER}")
}

pub struct DialogPrompter {
    pub patience: Duration,
}

impl Default for DialogPrompter {
    fn default() -> DialogPrompter {
        DialogPrompter {
            patience: DEFAULT_PATIENCE,
        }
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::process::{Command, Stdio};
    use std::time::Instant;

    use super::*;

    /// The full path, so a program of the same name elsewhere is never run.
    const OSASCRIPT: &str = "/usr/bin/osascript";
    const GAVE_UP: &str = "gave up";
    /// How long past the dialog's own time limit the script may take.
    const GRACE: Duration = Duration::from_secs(10);
    const POLL: Duration = Duration::from_millis(100);
    /// Arguments: question, title, block label, allow label, seconds.
    /// Blocking is the default button, so Return or Space cannot allow.
    const SCRIPT: &str = r#"on run argv
    tell current application to activate
    set answer to display dialog (item 1 of argv) with title (item 2 of argv) ¬
        buttons {item 3 of argv, item 4 of argv} default button 1 ¬
        giving up after ((item 5 of argv) as integer) with icon caution
    if gave up of answer then return "gave up"
    return button returned of answer
end run"#;

    impl Prompter for DialogPrompter {
        fn ask(&self, origin: &str) -> Option<Answer> {
            let seconds = self.patience.as_secs().max(1).to_string();
            let mut child = Command::new(OSASCRIPT)
                .args(["-e", SCRIPT, "--", &question(origin), TITLE, BUTTON_BLOCK, BUTTON_ALLOW, &seconds])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .ok()?;
            // The dialog closes itself; this is for a script that hangs
            // before or after showing it.
            let deadline = Instant::now() + self.patience + GRACE;
            while child.try_wait().ok()?.is_none() {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(POLL);
            }
            // The answer is one word, far less than a pipe holds.
            let output = child.wait_with_output().ok()?;
            if !output.status.success() {
                return None;
            }
            match String::from_utf8_lossy(&output.stdout).trim() {
                BUTTON_ALLOW => Some(Answer::Allow),
                BUTTON_BLOCK => Some(Answer::Block),
                GAVE_UP => None,
                _ => None,
            }
        }
    }
}

#[cfg(windows)]
mod windows {
    use std::cell::Cell;
    use std::ptr::null_mut;

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, EndDialog, GetDlgItem, KillTimer, MessageBoxW, SetDlgItemTextW, SetTimer, SetWindowsHookExW,
        UnhookWindowsHookEx, HCBT_ACTIVATE, IDNO, IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_SETFOREGROUND, MB_TOPMOST,
        MB_YESNO, WH_CBT,
    };

    use super::*;

    /// Allowing is not possible until the dialog has been up this long, so
    /// typing or clicking already under way when it appears cannot do it.
    const ALLOW_AFTER: Duration = Duration::from_secs(1);

    thread_local! {
        /// The dialog this thread is showing, once it is on the screen.
        static DIALOG: Cell<HWND> = const { Cell::new(null_mut()) };
        static GAVE_UP: Cell<bool> = const { Cell::new(false) };
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    /// Puts our words on the buttons just before the dialog appears.
    unsafe extern "system" fn on_window(code: i32, window: WPARAM, detail: LPARAM) -> LRESULT {
        if code == HCBT_ACTIVATE as i32 && DIALOG.get().is_null() {
            let dialog = window as HWND;
            DIALOG.set(dialog);
            SetDlgItemTextW(dialog, IDYES, wide(BUTTON_ALLOW).as_ptr());
            SetDlgItemTextW(dialog, IDNO, wide(BUTTON_BLOCK).as_ptr());
            EnableWindow(GetDlgItem(dialog, IDYES), 0);
        }
        CallNextHookEx(null_mut(), code, window, detail)
    }

    /// Makes allowing possible once the dialog has been seen.
    unsafe extern "system" fn on_seen(_: HWND, _: u32, timer: usize, _: u32) {
        if !DIALOG.get().is_null() {
            EnableWindow(GetDlgItem(DIALOG.get(), IDYES), 1);
            KillTimer(null_mut(), timer);
        }
    }

    /// Closes a dialog nobody answered.
    unsafe extern "system" fn on_timeout(_: HWND, _: u32, _: usize, _: u32) {
        GAVE_UP.set(true);
        if !DIALOG.get().is_null() {
            EndDialog(DIALOG.get(), IDNO as isize);
        }
    }

    fn show(origin: &str, patience: Duration) -> Option<Answer> {
        let (text, title) = (wide(&question(origin)), wide(TITLE));
        let patience = u32::try_from(patience.as_millis()).unwrap_or(u32::MAX);
        // SAFETY: the functions stay valid, and the hook and the timers
        // belong to this thread and are removed before it ends. The texts
        // end with a zero and outlive the dialog.
        let button = unsafe {
            let hook = SetWindowsHookExW(WH_CBT, Some(on_window), null_mut(), GetCurrentThreadId());
            if hook.is_null() {
                return None;
            }
            let timer = SetTimer(null_mut(), 0, patience, Some(on_timeout));
            let seen = SetTimer(null_mut(), 0, ALLOW_AFTER.as_millis() as u32, Some(on_seen));
            // Blocking is the default button, so Return or Space cannot allow.
            let button = if timer == 0 || seen == 0 {
                0
            } else {
                MessageBoxW(
                    null_mut(),
                    text.as_ptr(),
                    title.as_ptr(),
                    MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_SETFOREGROUND | MB_TOPMOST,
                )
            };
            KillTimer(null_mut(), timer);
            KillTimer(null_mut(), seen);
            UnhookWindowsHookEx(hook);
            button
        };
        match button {
            _ if GAVE_UP.get() => None,
            IDYES => Some(Answer::Allow),
            IDNO => Some(Answer::Block),
            _ => None,
        }
    }

    impl Prompter for DialogPrompter {
        fn ask(&self, origin: &str) -> Option<Answer> {
            let (origin, patience) = (origin.to_string(), self.patience);
            // On a thread of its own, which the hook and the timer end with.
            std::thread::spawn(move || show(&origin, patience)).join().ok().flatten()
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
impl Prompter for DialogPrompter {
    fn ask(&self, _origin: &str) -> Option<Answer> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_question_names_the_website() {
        let question = question("https://app.example.test");
        assert!(question.contains("https://app.example.test"));
        assert!(question.starts_with(QUESTION_BEFORE));
    }
}
