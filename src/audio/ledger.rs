//! Which recording streams Tacet muted and still has to give back.
//!
//! WirePlumber remembers the mute state of a stream per program and restores
//! it the next time that program records. A mute set by Tacet would therefore
//! outlive Tacet. Every mute is noted here, on disk, until it has been undone.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Stream properties WirePlumber builds its storage key from; the first one a
/// stream has is the one that counts.
pub const RESTORE_PROPERTIES: [&str; 4] = [
    "application.id",
    "application.name",
    "media.name",
    "node.name",
];

/// A mute that WirePlumber will have stored.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Entry {
    /// Program key, as used by the rules.
    pub program: String,
    pub property: String,
    pub value: String,
    pub channels: u8,
}

impl Entry {
    /// Whether a new stream with the same key can be opened to undo this one.
    /// Every libpulse client has an application name, so a key made of
    /// anything further down the list cannot be imitated.
    pub fn reproducible(&self) -> bool {
        matches!(
            self.property.as_str(),
            "application.id" | "application.name"
        )
    }
}

#[derive(Debug)]
pub struct Ledger {
    path: PathBuf,
    entries: BTreeSet<Entry>,
}

impl Ledger {
    pub fn load(path: &Path) -> Self {
        let entries = std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        Self {
            path: path.to_path_buf(),
            entries,
        }
    }

    pub fn entries(&self) -> Vec<Entry> {
        self.entries.iter().cloned().collect()
    }

    pub fn add(&mut self, entry: Entry) {
        if self.entries.insert(entry) {
            self.save();
        }
    }

    /// Drop every entry WirePlumber stores under the same key.
    pub fn remove_key(&mut self, property: &str, value: &str) {
        let before = self.entries.len();
        self.entries
            .retain(|entry| entry.property != property || entry.value != value);
        if self.entries.len() != before {
            self.save();
        }
    }

    fn save(&self) {
        let result = if self.entries.is_empty() {
            match std::fs::remove_file(&self.path) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            }
        } else {
            self.write()
        };
        if let Err(error) = result {
            eprintln!("tacet: could not write {}: {error}", self.path.display());
        }
    }

    fn write(&self) -> std::io::Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string_pretty(&self.entries)?;
        let temporary = self.path.with_extension("tmp");
        std::fs::write(&temporary, text)?;
        std::fs::rename(&temporary, &self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(program: &str, value: &str) -> Entry {
        Entry {
            program: program.into(),
            property: "application.name".into(),
            value: value.into(),
            channels: 2,
        }
    }

    #[test]
    fn mutes_survive_a_restart_until_they_are_undone() {
        let dir = std::env::temp_dir().join(format!("tacet-ledger-{}", std::process::id()));
        let path = dir.join("muted.json");

        let mut ledger = Ledger::load(&path);
        ledger.add(entry("discord", "Discord"));
        ledger.add(entry("zoom", "Zoom"));
        assert_eq!(Ledger::load(&path).entries().len(), 2);

        ledger.remove_key("application.name", "Zoom");
        assert_eq!(Ledger::load(&path).entries(), [entry("discord", "Discord")]);

        ledger.remove_key("application.name", "Discord");
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
