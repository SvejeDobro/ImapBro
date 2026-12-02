//! What the app remembers between runs: where its window was, which font it
//! uses, and which accounts were open in the folder tree.
//!
//! This is the user's taste, not the archive's content, so it lives in the
//! user's profile and not in the archive directory. Losing it loses nothing
//! but convenience; a file that cannot be read is treated as empty.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Environment variable naming the settings file, for trying the app without
/// touching the user's own settings.
const SETTINGS_VARIABLE: &str = "IMAPBRO_SETTINGS";

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WindowPlace {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    #[serde(default)]
    pub maximized: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ArchiveSettings {
    /// The accounts whose folders are shown in the tree.
    #[serde(default)]
    pub expanded_accounts: BTreeSet<i64>,
    /// Sync by itself this often while the app is open; `None` is never.
    #[serde(default)]
    pub auto_sync_minutes: Option<u32>,
    /// Sync as soon as the app has opened the archive.
    #[serde(default)]
    pub sync_on_start: bool,
}

/// A mailbox the user exports mail to and asked to have remembered. Its
/// password is not here: it is in the system's credential store.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ExportProfile {
    /// What the user calls the destination; no two have the same name.
    pub name: String,
    pub host: String,
    pub port: u16,
    /// STARTTLS instead of TLS from the first byte.
    #[serde(default)]
    pub starttls: bool,
    pub username: String,
    /// The folder to export below, if any.
    #[serde(default)]
    pub into: Option<String>,
    /// The SHA-256, in hex, of a certificate the user chose to trust for
    /// the server.
    #[serde(default)]
    pub certificate_pin: Option<String>,
    /// When mail was last exported there (Unix seconds), and how that went,
    /// in the words the screen showed then.
    #[serde(default)]
    pub last_run_at: Option<i64>,
    #[serde(default)]
    pub last_result: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub window: Option<WindowPlace>,
    /// The font the app is drawn in; `None` is the built-in choice.
    #[serde(default)]
    pub font: Option<String>,
    /// Per archive, by the archive's directory.
    #[serde(default)]
    pub archives: BTreeMap<String, ArchiveSettings>,
    /// The archive that was open last; opened again when the app is started
    /// without being told which.
    #[serde(default)]
    pub last_archive: Option<String>,
    /// The language of the app's text, as a code (`en`, `hr`); `None` follows
    /// the system.
    #[serde(default)]
    pub language: Option<String>,
    /// `light` or `dark`; `None` follows the system.
    #[serde(default)]
    pub appearance: Option<String>,
    /// How dates are written, as a code of `when::DateStyle`; `None` is as
    /// the language writes them.
    #[serde(default)]
    pub date_format: Option<String>,
    /// The time zone dates are shown and read in, by name; `None` is the
    /// system's.
    #[serde(default)]
    pub time_zone: Option<String>,
    /// Searches the user kept, as they were typed, in the order they were
    /// kept. They are the user's, not an archive's: a query means the same
    /// in any archive.
    #[serde(default)]
    pub saved_searches: Vec<String>,
    /// Mailboxes to export to, in the order they were kept. Like the
    /// searches they are the user's and not an archive's.
    #[serde(default)]
    pub export_profiles: Vec<ExportProfile>,
    /// The name of the destination that was used last; the export form
    /// starts from it.
    #[serde(default)]
    pub last_export_profile: Option<String>,
    /// A minimized window leaves the taskbar and stays as an icon in the
    /// notification area (`tray.rs`).
    #[serde(default)]
    pub minimize_to_tray: bool,
}

fn settings_path() -> PathBuf {
    if let Some(path) = std::env::var_os(SETTINGS_VARIABLE) {
        return PathBuf::from(path);
    }
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("ImapBro").join("settings.json")
}

/// The folder the settings are in; the app's other files are beside them.
pub fn dir() -> PathBuf {
    let path = settings_path();
    path.parent().map(PathBuf::from).unwrap_or(path)
}

/// Where the web view that shows messages keeps its own files.
pub fn web_data_dir() -> PathBuf {
    if let Some(path) = std::env::var_os(SETTINGS_VARIABLE) {
        return PathBuf::from(path).with_extension("webview");
    }
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("ImapBro").join("webview")
}

impl Settings {
    pub fn load() -> Self {
        Self::load_from(&settings_path())
    }

    fn load_from(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Writes the settings. Failing to is not worth bothering the user with.
    pub fn save(&self) {
        self.save_to(&settings_path());
    }

    fn save_to(&self, path: &Path) {
        let Ok(json) = serde_json::to_vec_pretty(self) else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(path, json);
    }

    /// Keeps a search, once. Returns whether it was new.
    pub fn keep_search(&mut self, text: &str) -> bool {
        let text = text.trim();
        if text.is_empty() || self.saved_searches.iter().any(|kept| kept == text) {
            return false;
        }
        self.saved_searches.push(text.to_owned());
        true
    }

    /// Forgets a kept search.
    pub fn forget_search(&mut self, text: &str) {
        let text = text.trim();
        self.saved_searches.retain(|kept| kept != text);
    }

    /// Keeps a destination, in place of the one with the same name if there
    /// is one.
    pub fn keep_profile(&mut self, profile: ExportProfile) {
        match self
            .export_profiles
            .iter_mut()
            .find(|kept| kept.name.eq_ignore_ascii_case(&profile.name))
        {
            Some(kept) => *kept = profile,
            None => self.export_profiles.push(profile),
        }
    }

    /// Notes that mail was exported to the destination with this name, and
    /// how it went.
    pub fn note_export(&mut self, name: &str, at: i64, result: &str) {
        if let Some(kept) = self
            .export_profiles
            .iter_mut()
            .find(|kept| kept.name.eq_ignore_ascii_case(name))
        {
            kept.last_run_at = Some(at);
            kept.last_result = Some(result.to_owned());
        }
    }

    /// Forgets the destination with this name.
    pub fn forget_profile(&mut self, name: &str) {
        self.export_profiles
            .retain(|kept| !kept.name.eq_ignore_ascii_case(name));
    }

    /// The settings of one archive, by its directory.
    pub fn archive(&mut self, dir: &Path) -> &mut ArchiveSettings {
        self.archives
            .entry(dir.to_string_lossy().into_owned())
            .or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::{ExportProfile, Settings, WindowPlace};
    use std::path::Path;

    #[test]
    fn a_destination_is_kept_under_its_name_and_replaced_by_it() {
        let profile = |name: &str, host: &str| ExportProfile {
            name: name.to_owned(),
            host: host.to_owned(),
            port: 993,
            username: "ana@example.com".to_owned(),
            ..ExportProfile::default()
        };
        let mut settings = Settings::default();
        settings.keep_profile(profile("Privatno", "mail.example.com"));
        settings.keep_profile(profile("Izvoz", "imap.example.org"));
        settings.keep_profile(profile("privatno", "mail.example.net"));
        assert_eq!(settings.export_profiles.len(), 2);
        assert_eq!(settings.export_profiles[0].host, "mail.example.net");
        settings.note_export("PRIVATNO", 1_800_000_000, "Exported: 3");
        assert_eq!(settings.export_profiles[0].last_run_at, Some(1_800_000_000));
        settings.forget_profile("IZVOZ");
        assert_eq!(settings.export_profiles.len(), 1);
    }

    #[test]
    fn a_search_is_kept_once_and_can_be_forgotten() {
        let mut settings = Settings::default();
        assert!(settings.keep_search(" from:ana racun "));
        assert!(!settings.keep_search("from:ana racun"));
        assert!(!settings.keep_search("   "));
        assert!(settings.keep_search("has:attachment"));
        assert_eq!(
            settings.saved_searches,
            ["from:ana racun", "has:attachment"]
        );
        settings.forget_search("from:ana racun ");
        assert_eq!(settings.saved_searches, ["has:attachment"]);
    }

    #[test]
    fn settings_survive_a_round_trip_and_bad_files_count_as_empty() {
        let dir = std::env::temp_dir().join(format!("imapbro-settings-{}", std::process::id()));
        let path = dir.join("nested").join("settings.json");
        assert_eq!(Settings::load_from(&path), Settings::default());

        let mut settings = Settings {
            window: Some(WindowPlace {
                x: 10.,
                y: 20.,
                width: 1400.,
                height: 900.,
                maximized: true,
            }),
            font: Some("IBM Plex Sans".to_owned()),
            ..Settings::default()
        };
        settings
            .archive(Path::new("D:/arhiva"))
            .expanded_accounts
            .extend([2, 5]);
        settings.save_to(&path);
        assert_eq!(Settings::load_from(&path), settings);

        // An older or damaged file must not stop the app from starting.
        std::fs::write(&path, b"{\"window\": 7").unwrap();
        assert_eq!(Settings::load_from(&path), Settings::default());
        std::fs::write(&path, b"{\"font\": \"Inter\", \"unknown\": 1}").unwrap();
        assert_eq!(Settings::load_from(&path).font.as_deref(), Some("Inter"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
