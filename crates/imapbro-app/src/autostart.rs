//! Starting with Windows: the user's choice, on the settings screen.
//!
//! It is a value under the user's own `Run` key in the registry, which
//! needs no administrator: the program's path and `--background`. Started
//! that way the app opens no window if it keeps an icon in the notification
//! area (`tray.rs`); it is there, and syncs by the clock. Without the icon
//! it opens its window as ever. A start with `--background` while the app
//! already runs does nothing at all.
//!
//! The registry is the one place that says whether it is on: nothing is
//! kept in the settings, so a value removed by the uninstaller or by hand
//! is simply off. A value that names a program elsewhere, left by an
//! installation that was moved, counts as off too, and turning it on writes
//! this program's path.
//!
//! Only on Windows.

/// On the command line of a start that Windows made, not the user.
pub const FLAG: &str = "--background";

/// Whether the app starts with Windows.
pub fn is_on() -> bool {
    imp::read().is_some_and(|command| Some(command) == imp::command())
}

/// Turns starting with Windows on or off.
pub fn set(on: bool) -> Result<(), String> {
    imp::write(on)
}

#[cfg(windows)]
mod imp {
    use winsafe::{HKEY, RegistryValue, co};

    use super::FLAG;

    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const NAME: &str = "ImapBro";

    /// Environment variable naming another key to write to, so that a test
    /// never makes the computer start a test build. Only in a build with
    /// the test driver.
    #[cfg(feature = "test-driver")]
    const KEY_VARIABLE: &str = "IMAPBRO_TEST_AUTOSTART";

    fn key() -> String {
        #[cfg(feature = "test-driver")]
        if let Ok(key) = std::env::var(KEY_VARIABLE)
            && !key.is_empty()
        {
            return key;
        }
        RUN.to_owned()
    }

    /// What Windows is to run: this program, in quotes, and the flag.
    pub fn command() -> Option<String> {
        let program = std::env::current_exe().ok()?;
        Some(format!("\"{}\" {FLAG}", program.display()))
    }

    pub fn read() -> Option<String> {
        let key = HKEY::CURRENT_USER
            .RegOpenKeyEx(
                Some(&key()),
                co::REG_OPTION::default(),
                co::KEY::QUERY_VALUE,
            )
            .ok()?;
        match key.RegQueryValueEx(Some(NAME)).ok()? {
            RegistryValue::Sz(command) => Some(command),
            _ => None,
        }
    }

    pub fn write(on: bool) -> Result<(), String> {
        let failed = |error: co::ERROR| format!("the registry: {error}");
        let (key, _) = HKEY::CURRENT_USER
            .RegCreateKeyEx(
                &key(),
                None,
                co::REG_OPTION::NON_VOLATILE,
                co::KEY::SET_VALUE,
                None,
            )
            .map_err(failed)?;
        if on {
            let command = command().ok_or("the program does not know where it is")?;
            key.RegSetValueEx(Some(NAME), RegistryValue::Sz(command))
                .map_err(failed)
        } else {
            match key.RegDeleteValue(Some(NAME)) {
                // Not there is what was asked for.
                Err(error) if error != co::ERROR::FILE_NOT_FOUND => Err(failed(error)),
                _ => Ok(()),
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn command() -> Option<String> {
        None
    }

    pub fn read() -> Option<String> {
        None
    }

    pub fn write(_: bool) -> Result<(), String> {
        Err("only on Windows".to_owned())
    }
}
