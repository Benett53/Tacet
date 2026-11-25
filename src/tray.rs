//! Tray icon, as a StatusNotifierItem over D-Bus.
//!
//! The icon shows the state at a glance: muted, recording, or idle. Left
//! click opens the window, middle click toggles mute. It is what keeps Tacet
//! reachable while the window is closed and the gate runs in the background.

use std::sync::OnceLock;

use crossbeam_channel::{Receiver, Sender, unbounded};
use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::{CheckmarkItem, MenuItem, StandardItem};

use crate::pngutil;

/// A page of the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Programs,
    Filter,
    Shortcuts,
    Settings,
}

impl Tab {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "programs" => Tab::Programs,
            "filter" => Tab::Filter,
            "shortcuts" => Tab::Shortcuts,
            "settings" => Tab::Settings,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayMessage {
    Show,
    ShowSettings,
    ShowTab(Tab),
    Quit,
    ToggleMute,
    SetMuted(bool),
    ToggleFilter,
    /// Hold the input level at this percent (`tacet --level`).
    SetLevel(u16),
}

static SENDER: OnceLock<Sender<TrayMessage>> = OnceLock::new();
static WAKE: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// Hand a message to the UI. Also used by the single-instance listener.
pub fn notify(message: TrayMessage) {
    if let Some(sender) = SENDER.get() {
        let _ = sender.send(message);
    }
    if let Some(wake) = WAKE.get() {
        wake();
    }
}

/// What the icon and menu show.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrayState {
    pub muted: bool,
    /// Labels of the programs recording right now.
    pub recording: Vec<String>,
    pub filter_available: bool,
    pub filter_on: bool,
    pub push_to_talk: bool,
}

struct MicTray {
    state: TrayState,
    fallback: Vec<ksni::Icon>,
}

impl ksni::Tray for MicTray {
    fn id(&self) -> String {
        "tacet".into()
    }

    fn title(&self) -> String {
        "Tacet".into()
    }

    fn category(&self) -> ksni::Category {
        ksni::Category::Hardware
    }

    fn icon_name(&self) -> String {
        if self.state.muted {
            "microphone-sensitivity-muted"
        } else if !self.state.recording.is_empty() {
            "mic-on"
        } else {
            "mic-ready"
        }
        .into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.fallback.clone()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        let mut lines = Vec::new();
        if self.state.muted {
            lines.push(if self.state.push_to_talk {
                "Muted (push-to-talk)".to_string()
            } else {
                "Microphone muted".to_string()
            });
        }
        if self.state.recording.is_empty() {
            lines.push("No program is recording".into());
        } else {
            lines.push(format!("Recording: {}", self.state.recording.join(", ")));
        }
        ksni::ToolTip {
            title: "Tacet".into(),
            description: lines.join("\n"),
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        notify(TrayMessage::Show);
    }

    fn secondary_activate(&mut self, _x: i32, _y: i32) {
        notify(TrayMessage::ToggleMute);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let mut items: Vec<MenuItem<Self>> = vec![
            CheckmarkItem {
                label: "Mute microphone".into(),
                checked: self.state.muted,
                activate: Box::new(|_: &mut Self| notify(TrayMessage::ToggleMute)),
                ..Default::default()
            }
            .into(),
        ];
        if self.state.filter_available {
            items.push(
                CheckmarkItem {
                    label: "Noise filter".into(),
                    checked: self.state.filter_on,
                    activate: Box::new(|_: &mut Self| notify(TrayMessage::ToggleFilter)),
                    ..Default::default()
                }
                .into(),
            );
        }
        items.extend([
            MenuItem::Separator,
            StandardItem {
                label: "Open".into(),
                activate: Box::new(|_: &mut Self| notify(TrayMessage::Show)),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Settings".into(),
                activate: Box::new(|_: &mut Self| notify(TrayMessage::ShowSettings)),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Quit".into(),
                icon_name: "application-exit".into(),
                activate: Box::new(|_: &mut Self| notify(TrayMessage::Quit)),
                ..Default::default()
            }
            .into(),
        ]);
        items
    }
}

/// ARGB32 in network byte order, as the StatusNotifierItem spec wants it.
fn pixmaps() -> Vec<ksni::Icon> {
    [pngutil::OWN_ICON_32, pngutil::OWN_ICON_64]
        .into_iter()
        .filter_map(pngutil::decode)
        .map(|image| ksni::Icon {
            width: image.width as i32,
            height: image.height as i32,
            data: image
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|p| [p[3], p[0], p[1], p[2]])
                .collect(),
        })
        .collect()
}

pub struct Tray {
    handle: Option<Handle<MicTray>>,
    shown: TrayState,
}

impl Tray {
    /// Push a new state to the icon; does nothing if it is unchanged.
    pub fn update(&mut self, state: TrayState) {
        if state == self.shown {
            return;
        }
        self.shown = state.clone();
        if let Some(handle) = &self.handle {
            handle.update(move |tray| tray.state = state);
        }
    }
}

/// Register the tray icon. Without a StatusNotifierItem host the icon does
/// not appear; the window can still be opened by starting Tacet again.
pub fn spawn<F>(wake: F) -> (Tray, Receiver<TrayMessage>)
where
    F: Fn() + Send + Sync + 'static,
{
    let (tx, rx) = unbounded();
    let _ = SENDER.set(tx);
    let _ = WAKE.set(Box::new(wake));

    let tray = MicTray {
        state: TrayState::default(),
        fallback: pixmaps(),
    };
    let handle = match tray.spawn() {
        Ok(handle) => Some(handle),
        Err(error) => {
            eprintln!("tacet: tray icon unavailable: {error}");
            None
        }
    };
    (
        Tray {
            handle,
            shown: TrayState::default(),
        },
        rx,
    )
}
