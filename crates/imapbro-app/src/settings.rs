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

    /// The settings of one archive, by its directory.
    pub fn archive(&mut self, dir: &Path) -> &mut ArchiveSettings {
        self.archives
            .entry(dir.to_string_lossy().into_owned())
            .or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::{Settings, WindowPlace};
    use std::path::Path;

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
