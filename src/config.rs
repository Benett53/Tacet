//! Settings and per-program rules, stored as JSON in `~/.config/tacet`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// What a program may do with the microphone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    #[default]
    Allow,
    /// Every recording stream of the program is muted as soon as it appears:
    /// the program keeps running but only receives silence.
    Block,
}

/// A program that has used the microphone at least once.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct AppEntry {
    pub label: String,
    /// Icon theme name or file path, so the history shows it too.
    pub icon: Option<String>,
    /// Executable or kind, shown under the name.
    pub detail: String,
    pub access: Access,
    /// Input this program records from. `None` follows the system default.
    pub source: Option<String>,
    /// Unix time it last started recording.
    pub last_used: u64,
}

/// Global shortcuts, written like `Ctrl+Alt+M`. Empty means not set.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Shortcuts {
    pub toggle_mute: String,
    pub push_to_talk: String,
    pub push_to_mute: String,
    /// The microphone stays muted except while the push-to-talk key is held.
    pub push_to_talk_mode: bool,
}

/// Keeps the input level where it was set, against programs with automatic
/// gain control (Discord, browsers) that lower it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct LevelLock {
    pub enabled: bool,
    /// Source to hold. Empty: the microphone behind the noise filter, or the
    /// default input without one.
    pub source: String,
    /// Percent, 0–400.
    pub percent: u16,
}

impl Default for LevelLock {
    fn default() -> Self {
        Self {
            enabled: false,
            source: String::new(),
            percent: 100,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterEngine {
    /// DeepFilterNet: neural network, removes almost everything but speech.
    #[default]
    DeepFilter,
    /// RNNoise: lighter, catches steady noise well.
    Rnnoise,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct NoiseFilter {
    /// Whether the filtered microphone is the default input.
    pub enabled: bool,
    pub engine: FilterEngine,
    /// Hardware source the filter listens to. Empty until the filter is
    /// first set up, then the default input of that moment.
    pub microphone: String,
    /// DeepFilterNet: how far noise is pushed down, in dB (0–100).
    pub attenuation_db: u8,
    /// DeepFilterNet: below this level (dB) a frame counts as silence.
    pub min_threshold_db: i8,
    /// RNNoise: voice probability (%) a frame needs to pass.
    pub vad_threshold: u8,
}

impl Default for NoiseFilter {
    fn default() -> Self {
        Self {
            enabled: false,
            engine: FilterEngine::DeepFilter,
            microphone: String::new(),
            attenuation_db: 100,
            min_threshold_db: -10,
            vad_threshold: 50,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Settings {
    pub start_at_login: bool,
    pub check_updates: bool,
    pub last_update_check: u64,
    pub oled_black: bool,
    pub accent: String,
    /// Closing the window keeps Tacet running in the tray, so blocking,
    /// shortcuts and the level lock keep working.
    pub close_to_tray: bool,
    /// Desktop notification when a program records for the first time.
    pub notify_new: bool,
    /// Desktop notification when a blocked program tries to record.
    pub notify_blocked: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            start_at_login: false,
            check_updates: true,
            last_update_check: 0,
            oled_black: true,
            accent: "#4CC2FF".into(),
            close_to_tray: true,
            notify_new: true,
            notify_blocked: true,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Config {
    /// Format of this file; older files are tidied up once on load.
    pub version: u32,
    pub settings: Settings,
    pub shortcuts: Shortcuts,
    pub level: LevelLock,
    pub filter: NoiseFilter,
    /// Keyed by program (see `identity::Resolver`).
    pub apps: BTreeMap<String, AppEntry>,
}

impl Config {
    pub fn access(&self, key: &str) -> Access {
        self.apps.get(key).map(|app| app.access).unwrap_or_default()
    }

    pub fn blocked(&self) -> Vec<String> {
        self.apps
            .iter()
            .filter(|(_, app)| app.access == Access::Block)
            .map(|(key, _)| key.clone())
            .collect()
    }

    pub fn routes(&self) -> BTreeMap<String, String> {
        self.apps
            .iter()
            .filter_map(|(key, app)| Some((key.clone(), app.source.clone()?)))
            .collect()
    }

    /// Record that `key` started recording. Returns whether it never
    /// recorded before (it may have held the microphone open, paused).
    pub fn seen(&mut self, key: &str, label: &str, now: u64) -> bool {
        let new = self.apps.get(key).is_none_or(|app| app.last_used == 0);
        let entry = self.apps.entry(key.to_string()).or_default();
        if !label.is_empty() {
            entry.label = label.to_string();
        }
        entry.last_used = now;
        new
    }

    /// Keep name, icon and detail of a known program current. Returns
    /// whether anything changed. Unknown programs are added without a time.
    pub fn describe(&mut self, key: &str, label: &str, icon: Option<&str>, detail: &str) -> bool {
        let entry = self.apps.entry(key.to_string()).or_default();
        let icon = icon.map(str::to_string);
        if entry.label == label && entry.icon == icon && entry.detail == detail {
            return false;
        }
        entry.label = label.to_string();
        entry.icon = icon;
        entry.detail = detail.to_string();
        true
    }

    /// Forget programs that only have history, no rule.
    pub fn clear_history(&mut self, keep: &[String]) {
        self.apps.retain(|key, app| {
            app.access == Access::Block || app.source.is_some() || keep.contains(key)
        });
    }

    /// Bring an older file up to date. Returns whether it changed.
    ///
    /// Version 0 named programs after their executable and recorded every
    /// screen-share loopback (`venmic-loopback-capture-…`) as a program of
    /// its own. Programs are now named like in a task manager, so the old
    /// history entries without a rule are dropped; they come back with
    /// their proper name the next time they record.
    pub fn migrate(&mut self) -> bool {
        if self.version >= CURRENT_VERSION {
            return false;
        }
        self.clear_history(&[]);
        self.version = CURRENT_VERSION;
        true
    }

    pub fn load(path: &Path) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        match serde_json::from_str::<Config>(text) {
            Ok(config) => config,
            Err(error) => {
                // Keep the unreadable file instead of overwriting it silently.
                let backup = path.with_extension("json.broken");
                let _ = std::fs::rename(path, &backup);
                eprintln!(
                    "tacet: config unreadable ({error}), moved to {}",
                    backup.display()
                );
                Self::default()
            }
        }
    }

    /// Write via a temporary file and rename, so a crash mid-write cannot
    /// leave a truncated file behind.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string_pretty(self)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
        let temporary = path.with_extension("json.tmp");
        std::fs::write(&temporary, text)?;
        std::fs::rename(&temporary, path)
    }
}

pub const CURRENT_VERSION: u32 = 1;

pub fn config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// `~/.config/tacet/config.json`, unless `TACET_CONFIG` names another file.
pub fn config_path() -> PathBuf {
    if let Ok(path) = std::env::var("TACET_CONFIG")
        && !path.trim().is_empty()
    {
        return PathBuf::from(path);
    }
    config_dir().join("tacet").join("config.json")
}

/// Where the audio engine notes the mutes it still has to undo; next to the
/// configuration, so a test build never shares it.
pub fn muted_path(config: &Path) -> PathBuf {
    config.with_extension("muted.json")
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_fields_fall_back_to_defaults() {
        let config: Config = serde_json::from_str(r#"{"settings":{"oled_black":false}}"#).unwrap();
        assert!(!config.settings.oled_black);
        assert!(config.settings.check_updates);
        assert_eq!(config.filter.attenuation_db, 100);
        assert!(config.apps.is_empty());
    }

    #[test]
    fn blocked_programs_and_routes_are_listed() {
        let mut config = Config::default();
        config.seen("discord", "Discord", 1);
        config.seen("zoom", "Zoom", 2);
        config.apps.get_mut("zoom").unwrap().access = Access::Block;
        config.apps.get_mut("discord").unwrap().source = Some("raw".into());
        assert_eq!(config.blocked(), vec!["zoom".to_string()]);
        assert_eq!(
            config.routes().get("discord").map(String::as_str),
            Some("raw")
        );
        assert_eq!(config.access("zoom"), Access::Block);
        assert_eq!(config.access("unknown"), Access::Allow);
    }

    #[test]
    fn old_history_is_dropped_but_rules_stay() {
        let mut config = Config::default();
        config.seen("venmic-loopback-capture-186-114", "Venmic", 1);
        config.seen("zoom", "Zoom", 1);
        config.apps.get_mut("zoom").unwrap().access = Access::Block;
        config.seen("discord", "Discord", 1);
        config.apps.get_mut("discord").unwrap().source = Some("raw".into());
        assert!(config.migrate());
        assert_eq!(config.apps.keys().collect::<Vec<_>>(), ["discord", "zoom"]);
        assert!(!config.migrate());
    }

    #[test]
    fn describing_updates_only_on_change() {
        let mut config = Config::default();
        assert!(config.describe("steam:4000", "Garry's Mod", Some("/i.jpg"), "Steam game"));
        assert!(!config.describe("steam:4000", "Garry's Mod", Some("/i.jpg"), "Steam game"));
        assert_eq!(config.apps["steam:4000"].last_used, 0);
    }

    #[test]
    fn seeing_a_program_twice_is_not_new() {
        let mut config = Config::default();
        assert!(config.seen("obs", "OBS", 1));
        assert!(!config.seen("obs", "", 5));
        assert_eq!(config.apps["obs"].label, "OBS");
        assert_eq!(config.apps["obs"].last_used, 5);
    }

    #[test]
    fn save_then_load_matches() {
        let dir = std::env::temp_dir().join(format!("tacet-config-{}", std::process::id()));
        let path = dir.join("config.json");
        let mut config = Config::default();
        config.shortcuts.toggle_mute = "Ctrl+Alt+M".into();
        config.level.percent = 250;
        config.seen("discord", "Discord", 3);
        config.save(&path).unwrap();
        assert_eq!(Config::load(&path), config);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_broken_file_is_kept_aside() {
        let dir = std::env::temp_dir().join(format!("tacet-broken-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        std::fs::write(&path, "{ not json").unwrap();
        assert_eq!(Config::load(&path), Config::default());
        assert!(path.with_extension("json.broken").exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
