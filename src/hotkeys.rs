//! Global shortcuts through KDE's KGlobalAccel.
//!
//! KGlobalAccel reports both the press and the release of a shortcut, which
//! is what push-to-talk needs; the shortcuts also show up in System Settings
//! → Shortcuts under "Tacet", where they can be changed as well. Desktops
//! without KGlobalAccel can bind `tacet --toggle-mute` and friends instead.

use std::sync::Arc;

use crossbeam_channel::{Receiver, Sender, unbounded};
use zbus::MatchRule;
use zbus::blocking::{Connection, MessageIterator};
use zbus::message::Type as MessageType;

const SERVICE: &str = "org.kde.kglobalaccel";
const PATH: &str = "/kglobalaccel";
const INTERFACE: &str = "org.kde.KGlobalAccel";
const COMPONENT: &str = "tacet";
const COMPONENT_NAME: &str = "Tacet";

/// KGlobalAccel flags.
const SET_PRESENT: u32 = 2;
const NO_AUTOLOADING: u32 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    ToggleMute,
    PushToTalk,
    PushToMute,
}

impl Action {
    pub const ALL: [Action; 3] = [Action::ToggleMute, Action::PushToTalk, Action::PushToMute];

    fn id(self) -> &'static str {
        match self {
            Action::ToggleMute => "toggle-mute",
            Action::PushToTalk => "push-to-talk",
            Action::PushToMute => "push-to-mute",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Action::ToggleMute => "Mute / unmute",
            Action::PushToTalk => "Push-to-talk",
            Action::PushToMute => "Push-to-mute",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|action| action.id() == id)
    }

    fn action_id(self) -> Vec<&'static str> {
        vec![COMPONENT, self.id(), COMPONENT_NAME, self.label()]
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotkeyEvent {
    Pressed(Action),
    Released(Action),
    /// Changed elsewhere, e.g. in System Settings.
    Changed(Action, String),
}

pub struct Hotkeys {
    connection: Option<Connection>,
    /// Why shortcuts are unavailable, shown in the UI.
    pub problem: Option<String>,
}

impl Hotkeys {
    /// Connect to KGlobalAccel and start listening. Nothing is registered yet.
    pub fn start<F>(wake: F) -> (Self, Receiver<HotkeyEvent>)
    where
        F: Fn() + Send + Sync + 'static,
    {
        let (tx, rx) = unbounded();
        let connection = Connection::session()
            .map_err(|error| error.to_string())
            .and_then(|connection| {
                let reachable = connection
                    .call_method(
                        Some("org.freedesktop.DBus"),
                        "/org/freedesktop/DBus",
                        Some("org.freedesktop.DBus"),
                        "NameHasOwner",
                        &(SERVICE),
                    )
                    .ok()
                    .and_then(|reply| reply.body().deserialize::<bool>().ok())
                    .unwrap_or(false);
                if reachable {
                    Ok(connection)
                } else {
                    Err(
                        "KDE's global shortcut service (KGlobalAccel) is not running. \
                         Bind `tacet --toggle-mute` in your desktop's keyboard settings instead."
                            .to_string(),
                    )
                }
            });

        match connection {
            Ok(connection) => {
                let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(wake);
                listen(&connection, tx, wake);
                (
                    Self {
                        connection: Some(connection),
                        problem: None,
                    },
                    rx,
                )
            }
            Err(problem) => (
                Self {
                    connection: None,
                    problem: Some(problem),
                },
                rx,
            ),
        }
    }

    pub fn available(&self) -> bool {
        self.connection.is_some()
    }

    /// Register `action` with `shortcut` (empty: registered without a key).
    /// Returns the shortcut KGlobalAccel actually holds, which is empty when
    /// another program already owns the key.
    pub fn set(&self, action: Action, shortcut: &str) -> Result<String, String> {
        let Some(connection) = &self.connection else {
            return Err(self.problem.clone().unwrap_or_default());
        };
        let keys: Vec<(Vec<i32>,)> = match parse(shortcut) {
            Some(code) => vec![(vec![code],)],
            None if shortcut.trim().is_empty() => Vec::new(),
            None => return Err(format!("{shortcut} is not a key KDE understands")),
        };
        call(connection, "doRegister", &(action.action_id(),))?;
        let reply = connection
            .call_method(
                Some(SERVICE),
                PATH,
                Some(INTERFACE),
                "setShortcutKeys",
                &(action.action_id(), keys, SET_PRESENT | NO_AUTOLOADING),
            )
            .map_err(|error| error.to_string())?;
        let held: Vec<(Vec<i32>,)> = reply.body().deserialize().map_err(|e| e.to_string())?;
        Ok(first_shortcut(&held))
    }

    /// Release every key, so they reach other programs while Tacet is closed.
    pub fn release_all(&self) {
        let Some(connection) = &self.connection else {
            return;
        };
        for action in Action::ALL {
            let _ = call(connection, "setInactive", &(action.action_id(),));
        }
    }
}

fn call<B>(connection: &Connection, method: &str, body: &B) -> Result<(), String>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
{
    connection
        .call_method(Some(SERVICE), PATH, Some(INTERFACE), method, body)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

fn first_shortcut(keys: &[(Vec<i32>,)]) -> String {
    keys.iter()
        .find_map(|(sequence,)| sequence.first().copied().filter(|code| *code != 0))
        .map(describe)
        .unwrap_or_default()
}

fn listen(connection: &Connection, tx: Sender<HotkeyEvent>, wake: Arc<dyn Fn() + Send + Sync>) {
    let component_path = format!("/component/{COMPONENT}");
    let rules = [
        MatchRule::builder()
            .msg_type(MessageType::Signal)
            .interface("org.kde.kglobalaccel.Component")
            .and_then(|builder| builder.path(component_path.as_str()))
            .map(|builder| builder.build()),
        MatchRule::builder()
            .msg_type(MessageType::Signal)
            .interface(INTERFACE)
            .and_then(|builder| builder.member("yourShortcutsChanged"))
            .map(|builder| builder.build()),
    ];
    for rule in rules.into_iter().flatten() {
        let Ok(messages) = MessageIterator::for_match_rule(rule.to_owned(), connection, Some(64))
        else {
            continue;
        };
        let tx = tx.clone();
        let wake = wake.clone();
        let _ = std::thread::Builder::new()
            .name("tacet-hotkeys".into())
            .spawn(move || {
                for message in messages.flatten() {
                    let header = message.header();
                    let member = header.member().map(|m| m.as_str().to_string());
                    let event = match member.as_deref() {
                        Some("globalShortcutPressed") | Some("globalShortcutReleased") => {
                            let Ok((component, action, _)) =
                                message.body().deserialize::<(String, String, i64)>()
                            else {
                                continue;
                            };
                            let Some(action) = Action::from_id(&action) else {
                                continue;
                            };
                            if component != COMPONENT {
                                continue;
                            }
                            if member.as_deref() == Some("globalShortcutPressed") {
                                HotkeyEvent::Pressed(action)
                            } else {
                                HotkeyEvent::Released(action)
                            }
                        }
                        Some("yourShortcutsChanged") => {
                            let Ok((id, keys)) = message
                                .body()
                                .deserialize::<(Vec<String>, Vec<(Vec<i32>,)>)>()
                            else {
                                continue;
                            };
                            if id.first().map(String::as_str) != Some(COMPONENT) {
                                continue;
                            }
                            let Some(action) = id.get(1).and_then(|a| Action::from_id(a)) else {
                                continue;
                            };
                            HotkeyEvent::Changed(action, first_shortcut(&keys))
                        }
                        _ => continue,
                    };
                    if tx.send(event).is_err() {
                        break;
                    }
                    wake();
                }
            });
    }
}

// --- Key codes ---------------------------------------------------------------
//
// KGlobalAccel speaks Qt key codes: the key in the low bits, modifiers on top.

const SHIFT: i32 = 0x0200_0000;
const CTRL: i32 = 0x0400_0000;
const ALT: i32 = 0x0800_0000;
const META: i32 = 0x1000_0000;
const MODIFIERS: i32 = SHIFT | CTRL | ALT | META;

const NAMED: &[(&str, i32)] = &[
    ("Space", 0x20),
    ("Escape", 0x0100_0000),
    ("Tab", 0x0100_0001),
    ("Backspace", 0x0100_0003),
    ("Enter", 0x0100_0004),
    ("Insert", 0x0100_0006),
    ("Delete", 0x0100_0007),
    ("Pause", 0x0100_0008),
    ("Print", 0x0100_0009),
    ("Home", 0x0100_0010),
    ("End", 0x0100_0011),
    ("Left", 0x0100_0012),
    ("Up", 0x0100_0013),
    ("Right", 0x0100_0014),
    ("Down", 0x0100_0015),
    ("PageUp", 0x0100_0016),
    ("PageDown", 0x0100_0017),
    ("CapsLock", 0x0100_0024),
    ("NumLock", 0x0100_0025),
    ("ScrollLock", 0x0100_0026),
    ("MicMute", 0x0100_00ad),
    ("-", 0x2d),
    ("+", 0x2b),
    (",", 0x2c),
    (".", 0x2e),
    ("/", 0x2f),
    (";", 0x3b),
    ("=", 0x3d),
    ("[", 0x5b),
    ("\\", 0x5c),
    ("]", 0x5d),
    ("`", 0x60),
    ("'", 0x27),
];

fn key_code(name: &str) -> Option<i32> {
    if let Some((_, code)) = NAMED.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)) {
        return Some(*code);
    }
    let upper = name.to_ascii_uppercase();
    let mut chars = upper.chars();
    if let (Some(c), None) = (chars.next(), chars.next())
        && (c.is_ascii_uppercase() || c.is_ascii_digit())
    {
        return Some(c as i32);
    }
    let number: i32 = upper.strip_prefix('F')?.parse().ok()?;
    (1..=35)
        .contains(&number)
        .then_some(0x0100_0030 + number - 1)
}

fn key_name(code: i32) -> Option<String> {
    if let Some((name, _)) = NAMED.iter().find(|(_, c)| *c == code) {
        return Some((*name).to_string());
    }
    if (0x41..=0x5a).contains(&code) || (0x30..=0x39).contains(&code) {
        return Some(char::from(code as u8).to_string());
    }
    if (0x0100_0030..0x0100_0030 + 35).contains(&code) {
        return Some(format!("F{}", code - 0x0100_0030 + 1));
    }
    None
}

/// `Ctrl+Alt+M` → Qt key code. `None` for empty or unknown text.
pub fn parse(shortcut: &str) -> Option<i32> {
    let mut modifiers = 0;
    let mut key = None;
    for part in shortcut.split('+').map(str::trim) {
        match part.to_ascii_lowercase().as_str() {
            "" => {
                // "Ctrl++" names the plus key.
                if shortcut.ends_with("++") {
                    key = Some(0x2b);
                }
            }
            "ctrl" | "control" => modifiers |= CTRL,
            "alt" => modifiers |= ALT,
            "shift" => modifiers |= SHIFT,
            "meta" | "super" | "win" => modifiers |= META,
            _ => key = Some(key_code(part)?),
        }
    }
    key.map(|key| key | modifiers)
}

/// Qt key code → `Ctrl+Alt+M`. Unknown keys read as `Key 0x…`.
pub fn describe(code: i32) -> String {
    let mut parts = Vec::new();
    for (flag, name) in [
        (META, "Meta"),
        (CTRL, "Ctrl"),
        (ALT, "Alt"),
        (SHIFT, "Shift"),
    ] {
        if code & flag != 0 {
            parts.push(name.to_string());
        }
    }
    let key = code & !MODIFIERS;
    parts.push(key_name(key).unwrap_or_else(|| format!("Key 0x{key:x}")));
    parts.join("+")
}

/// Shortcut text from a key pressed in the window, or `None` for keys that
/// cannot be a global shortcut (modifiers alone, unknown keys).
pub fn from_egui(key: egui::Key, modifiers: egui::Modifiers) -> Option<String> {
    use egui::Key;
    let name = match key {
        Key::Space => "Space",
        Key::Tab => "Tab",
        Key::Backspace => "Backspace",
        Key::Enter => "Enter",
        Key::Insert => "Insert",
        Key::Delete => "Delete",
        Key::Home => "Home",
        Key::End => "End",
        Key::PageUp => "PageUp",
        Key::PageDown => "PageDown",
        Key::ArrowLeft => "Left",
        Key::ArrowRight => "Right",
        Key::ArrowUp => "Up",
        Key::ArrowDown => "Down",
        Key::Minus => "-",
        Key::Plus => "+",
        Key::Equals => "=",
        Key::Comma => ",",
        Key::Period => ".",
        Key::Slash => "/",
        Key::Backslash => "\\",
        Key::Semicolon => ";",
        Key::OpenBracket => "[",
        Key::CloseBracket => "]",
        Key::Backtick => "`",
        Key::Quote => "'",
        other => {
            let name = other.name();
            // Letters, digits and F1–F35 carry their own name.
            if key_code(name).is_some() {
                name
            } else {
                return None;
            }
        }
    };
    // egui does not report the Meta key on Linux; Meta shortcuts can be set
    // in System Settings and are shown here when read back.
    let mut parts = Vec::new();
    if modifiers.ctrl {
        parts.push("Ctrl");
    }
    if modifiers.alt {
        parts.push("Alt");
    }
    if modifiers.shift {
        parts.push("Shift");
    }
    parts.push(name);
    let text = parts.join("+");
    parse(&text).map(describe)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_round_trip_through_qt_codes() {
        for text in [
            "Ctrl+Alt+M",
            "F13",
            "Meta+Shift+Space",
            "Ctrl+F1",
            "Alt+5",
            "Pause",
        ] {
            let code = parse(text).unwrap_or_else(|| panic!("{text} should parse"));
            assert_eq!(describe(code), text);
        }
    }

    #[test]
    fn known_qt_codes() {
        assert_eq!(parse("Ctrl+Alt+M"), Some(0x0C00_004D));
        assert_eq!(parse("F1"), Some(0x0100_0030));
        assert_eq!(parse("MicMute"), Some(0x0100_00ad));
    }

    #[test]
    fn modifiers_alone_or_unknown_keys_are_rejected() {
        assert_eq!(parse("Ctrl+Alt"), None);
        assert_eq!(parse(""), None);
        assert_eq!(parse("Ctrl+Frobnicate"), None);
    }

    #[test]
    fn case_and_order_do_not_matter() {
        assert_eq!(parse("alt + ctrl + m"), parse("Ctrl+Alt+M"));
    }

    #[test]
    fn keys_from_the_window_become_shortcuts() {
        let modifiers = egui::Modifiers {
            ctrl: true,
            alt: true,
            ..Default::default()
        };
        assert_eq!(
            from_egui(egui::Key::M, modifiers).as_deref(),
            Some("Ctrl+Alt+M")
        );
        assert_eq!(
            from_egui(egui::Key::F13, egui::Modifiers::NONE).as_deref(),
            Some("F13")
        );
    }

    #[test]
    fn the_first_held_key_is_reported() {
        assert_eq!(first_shortcut(&[(vec![0x0C00_004D],)]), "Ctrl+Alt+M");
        assert_eq!(first_shortcut(&[]), "");
        assert_eq!(first_shortcut(&[(vec![0],)]), "");
    }
}
