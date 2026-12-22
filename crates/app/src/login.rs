//! Starting the app when the user logs in. Off unless the user turns it on.

use auto_launch::{AutoLaunch, AutoLaunchBuilder};

use crate::strings::{ERROR_LOGIN_UNAVAILABLE, LOGIN_ITEM_NAME};

pub struct LoginItem {
    entry: Option<AutoLaunch>,
}

impl LoginItem {
    /// The entry for this copy of the app. Nothing is written until
    /// [`LoginItem::set`] is called.
    pub fn for_this_app() -> LoginItem {
        let path = std::env::current_exe().ok().and_then(|path| path.to_str().map(str::to_string));
        let entry = path.and_then(|path| {
            let mut builder = AutoLaunchBuilder::new();
            builder.set_app_name(LOGIN_ITEM_NAME).set_app_path(&path);
            // For the current user only: nothing here needs an administrator.
            #[cfg(target_os = "macos")]
            builder.set_macos_launch_mode(auto_launch::MacOSLaunchMode::LaunchAgent);
            #[cfg(windows)]
            builder.set_windows_enable_mode(auto_launch::WindowsEnableMode::CurrentUser);
            builder.build().ok()
        });
        LoginItem { entry }
    }

    /// An entry that can never be turned on, for tests.
    #[cfg(test)]
    pub fn unavailable() -> LoginItem {
        LoginItem { entry: None }
    }

    pub fn enabled(&self) -> bool {
        self.entry
            .as_ref()
            .is_some_and(|entry| entry.is_enabled().unwrap_or(false))
    }

    pub fn set(&self, enabled: bool) -> Result<(), String> {
        let entry = self.entry.as_ref().ok_or_else(|| ERROR_LOGIN_UNAVAILABLE.to_string())?;
        let changed = if enabled { entry.enable() } else { entry.disable() };
        changed.map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unavailable_entry_is_off_and_cannot_be_turned_on() {
        let item = LoginItem::unavailable();
        assert!(!item.enabled());
        assert_eq!(item.set(true), Err(ERROR_LOGIN_UNAVAILABLE.to_string()));
    }

    /// Writes the real entry for the current user and removes it again, so it
    /// only runs when asked for: `cargo test -- --ignored`. It does nothing
    /// if the entry is already there, so a real setting is never undone.
    #[test]
    #[ignore = "changes the current user's login items for a moment"]
    fn the_real_entry_can_be_turned_on_and_off() {
        let item = LoginItem::for_this_app();
        if item.enabled() {
            return;
        }
        item.set(true).unwrap();
        let on = item.enabled();
        item.set(false).unwrap();
        assert!(on);
        assert!(!item.enabled());
    }
}
