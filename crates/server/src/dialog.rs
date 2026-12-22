//! The dialog that asks the user about a website.
//!
//! On macOS it is shown with the system's own `osascript`. The website's
//! address and every other piece of text reach the script as arguments, never
//! as script text, and only addresses that passed the check in `origin.rs`
//! get this far. Other systems have no dialog yet; there, websites are added
//! in the app's settings window or named when the service starts.

use std::time::Duration;

use crate::approval::{Answer, Prompter};

#[cfg(target_os = "macos")]
const TITLE: &str = "label-print-bridge";
const QUESTION_BEFORE: &str = "The website ";
const QUESTION_AFTER: &str = " wants to use the label printers connected to this computer.\n\n\
Allow it only if you are using that website to print right now. Your answer is remembered.";
#[cfg(target_os = "macos")]
const BUTTON_BLOCK: &str = "Block";
#[cfg(target_os = "macos")]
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

#[cfg(not(target_os = "macos"))]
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
