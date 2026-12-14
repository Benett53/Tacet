//! Everything that talks to the sound server.
//!
//! PipeWire serves the PulseAudio protocol through `pipewire-pulse` on every
//! current desktop, and that protocol covers what Tacet needs: recording
//! streams ("source outputs") with their program, inputs ("sources"), mute,
//! volume and moving a stream to another input. Native PipeWire streams show
//! up there as well.

mod engine;
mod ledger;

use std::collections::{BTreeMap, BTreeSet};

pub use engine::{AudioHandle, MAX_PERCENT, spawn};

/// An input as the sound server lists it. Monitors of outputs are left out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceInfo {
    pub name: String,
    pub description: String,
    pub muted: bool,
    /// Percent of the nominal level; above 100 is amplification.
    pub volume: u16,
    /// A filter-chain or other virtual input rather than hardware.
    pub virtual_source: bool,
}

/// One program that records, merged over all of its streams.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recorder {
    pub key: String,
    pub label: String,
    /// Icon name or path, resolved by the UI.
    pub icon: Option<String>,
    /// Executable or kind ("Steam game · hl2.exe").
    pub detail: String,
    /// At least one stream records; otherwise the program only holds the
    /// microphone open (paused).
    pub active: bool,
    pub pid: u32,
    /// Source name of its first stream.
    pub source: String,
    /// Every stream of the program is muted.
    pub muted: bool,
    pub streams: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub sources: Vec<SourceInfo>,
    pub default_source: String,
    pub recorders: Vec<Recorder>,
}

impl Snapshot {
    pub fn source(&self, name: &str) -> Option<&SourceInfo> {
        self.sources.iter().find(|source| source.name == name)
    }

    /// The microphone counts as muted when the default input is.
    pub fn mic_muted(&self) -> bool {
        self.source(&self.default_source)
            .is_some_and(|source| source.muted)
    }
}

/// What the engine enforces on its own, without waiting for the UI: a
/// blocked program must not hear anything, not even for a frame.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rules {
    pub blocked: BTreeSet<String>,
    /// Program key → source name.
    pub routes: BTreeMap<String, String>,
    /// Source name and percent to hold, if the level lock is on.
    pub level: Option<(String, u16)>,
    /// Name of the noise filter's own input, held at 100 % while the level
    /// lock is on, so the filter output is not quieter than the microphone.
    pub filter_source: Option<String>,
}

#[derive(Debug, Clone)]
pub enum Command {
    Rules(Rules),
    /// Mute or unmute every stream of a program, for now.
    SetAppMuted {
        key: String,
        muted: bool,
    },
    /// Move a program to an input; `None` returns it to the default.
    MoveApp {
        key: String,
        source: Option<String>,
    },
    /// Mute or unmute every input. Inputs that appear while muted are muted too.
    SetMicMuted(bool),
    SetSourceVolume {
        name: String,
        percent: u16,
    },
    SetDefaultSource(String),
    /// Run the level meter on the default input (only while the window shows).
    Meter(bool),
    Refresh,
    Shutdown,
}

#[derive(Debug, Clone)]
pub enum Event {
    Snapshot(Snapshot),
    /// A program started recording (a stream of it is running, not paused).
    Started {
        key: String,
        label: String,
        blocked: bool,
    },
    /// Peak of the default input, 0.0–1.0.
    Peak(f32),
    Problem(String),
}

/// Inputs every program can be pointed at, filter first.
pub fn selectable_sources(snapshot: &Snapshot) -> Vec<&SourceInfo> {
    let mut list: Vec<&SourceInfo> = snapshot.sources.iter().collect();
    list.sort_by_key(|source| (!source.virtual_source, source.description.to_lowercase()));
    list
}
