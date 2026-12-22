//! Choices the user makes that outlive one run, kept in the data directory.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

const SAVED_FILE: &str = "settings.json";
const SAVED_FILE_PARTIAL: &str = "settings.json.partial";

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Saved {
    /// The identifier of the printer given to a client that asks for the
    /// default one. `None` means the first printer found.
    #[serde(default)]
    default_printer: Option<String>,
}

pub struct Preferences {
    path: PathBuf,
    saved: Mutex<Saved>,
}

fn named(path: &Path, error: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("{}: {error}", path.display()))
}

impl Preferences {
    /// Loads the saved choices from `data_dir`. A file that is missing or
    /// cannot be understood means no choices: nothing here is worth keeping
    /// the service from starting, and the next change writes a good file.
    pub fn load(data_dir: &Path) -> Preferences {
        let path = data_dir.join(SAVED_FILE);
        let saved = fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        Preferences {
            path,
            saved: Mutex::new(saved),
        }
    }

    fn saved(&self) -> std::sync::MutexGuard<'_, Saved> {
        self.saved.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn default_printer(&self) -> Option<String> {
        self.saved().default_printer.clone()
    }

    /// Chooses the default printer by its identifier; `None` goes back to
    /// the first printer found. Blocks on the disk.
    pub fn set_default_printer(&self, uid: Option<String>) -> io::Result<()> {
        // The lock is kept across the write so two changes cannot be saved
        // out of order.
        let mut saved = self.saved();
        let changed = Saved {
            default_printer: uid,
        };
        let text = serde_json::to_string_pretty(&changed).map_err(io::Error::other)?;
        let partial = self.path.with_file_name(SAVED_FILE_PARTIAL);
        fs::write(&partial, text + "\n").map_err(|error| named(&partial, error))?;
        fs::rename(&partial, &self.path).map_err(|error| named(&self.path, error))?;
        *saved = changed;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRINTER: &str = "usb#example";

    fn data_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("label-print-bridge-preferences-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn starts_with_no_choice() {
        let dir = data_dir("empty");
        assert_eq!(Preferences::load(&dir).default_printer(), None);
    }

    #[test]
    fn a_choice_is_there_after_loading_again() {
        let dir = data_dir("kept");
        let preferences = Preferences::load(&dir);
        preferences.set_default_printer(Some(PRINTER.to_string())).unwrap();
        assert_eq!(preferences.default_printer().as_deref(), Some(PRINTER));
        assert_eq!(Preferences::load(&dir).default_printer().as_deref(), Some(PRINTER));

        preferences.set_default_printer(None).unwrap();
        assert_eq!(Preferences::load(&dir).default_printer(), None);
    }

    #[test]
    fn a_damaged_file_means_no_choice_and_is_replaced_by_the_next_one() {
        let dir = data_dir("damaged");
        fs::write(dir.join(SAVED_FILE), "{ broken").unwrap();
        let preferences = Preferences::load(&dir);
        assert_eq!(preferences.default_printer(), None);
        preferences.set_default_printer(Some(PRINTER.to_string())).unwrap();
        assert_eq!(Preferences::load(&dir).default_printer().as_deref(), Some(PRINTER));
    }

    #[test]
    fn a_choice_that_cannot_be_saved_is_not_kept() {
        let dir = data_dir("gone");
        let preferences = Preferences::load(&dir);
        fs::remove_dir_all(&dir).unwrap();
        assert!(preferences.set_default_printer(Some(PRINTER.to_string())).is_err());
        assert_eq!(preferences.default_printer(), None);
    }
}
