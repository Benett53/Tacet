//! Desktop notifications and the on-screen display, over D-Bus.
//!
//! Notifications use the freedesktop interface every desktop implements. The
//! "Block" button on a notification arrives back as `ActionInvoked`. The OSD
//! (the bubble KDE shows when the volume changes) is Plasma only and is
//! skipped quietly elsewhere.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crossbeam_channel::{Receiver, unbounded};
use zbus::MatchRule;
use zbus::blocking::{Connection, MessageIterator};
use zbus::message::Type as MessageType;
use zbus::zvariant::Value;

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
const BLOCK: &str = "block";

/// The user pressed "Block" on the notification about this program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockRequest(pub String);

pub struct Notifier {
    connection: Option<Connection>,
    /// Notification id → program key, for the "Block" button.
    pending: Arc<Mutex<HashMap<u32, String>>>,
}

impl Notifier {
    pub fn start<F>(wake: F) -> (Self, Receiver<BlockRequest>)
    where
        F: Fn() + Send + 'static,
    {
        let (tx, rx) = unbounded();
        let pending: Arc<Mutex<HashMap<u32, String>>> = Arc::default();
        let connection = Connection::session().ok();

        if let Some(connection) = &connection
            && let Ok(rule) = MatchRule::builder()
                .msg_type(MessageType::Signal)
                .interface(SERVICE)
                .map(|builder| builder.build())
            && let Ok(messages) = MessageIterator::for_match_rule(rule, connection, Some(32))
        {
            let pending = pending.clone();
            let _ = std::thread::Builder::new()
                .name("tacet-notify".into())
                .spawn(move || {
                    for message in messages.flatten() {
                        let header = message.header();
                        match header.member().map(|m| m.as_str()) {
                            Some("ActionInvoked") => {
                                let Ok((id, action)) =
                                    message.body().deserialize::<(u32, String)>()
                                else {
                                    continue;
                                };
                                let key = pending.lock().ok().and_then(|mut map| map.remove(&id));
                                if action == BLOCK
                                    && let Some(key) = key
                                {
                                    let _ = tx.send(BlockRequest(key));
                                    wake();
                                }
                            }
                            Some("NotificationClosed") => {
                                if let Ok((id, _)) = message.body().deserialize::<(u32, u32)>()
                                    && let Ok(mut map) = pending.lock()
                                {
                                    map.remove(&id);
                                }
                            }
                            _ => {}
                        }
                    }
                });
        }

        (
            Self {
                connection,
                pending,
            },
            rx,
        )
    }

    fn send(&self, summary: &str, body: &str, icon: &str, actions: &[&str]) -> Option<u32> {
        let connection = self.connection.as_ref()?;
        let mut hints: HashMap<&str, Value> = HashMap::new();
        hints.insert("desktop-entry", Value::from("tacet"));
        hints.insert("urgency", Value::from(1u8));
        let reply = connection
            .call_method(
                Some(SERVICE),
                PATH,
                Some(SERVICE),
                "Notify",
                &(
                    "Tacet",
                    0u32,
                    icon,
                    summary,
                    body,
                    actions.to_vec(),
                    hints,
                    6000i32,
                ),
            )
            .ok()?;
        reply.body().deserialize::<u32>().ok()
    }

    /// A program recorded for the first time; offers to block it.
    pub fn new_program(&self, key: &str, label: &str) {
        if let Some(id) = self.send(
            &format!("{label} is using the microphone"),
            "First time this program records. Block it if that is unexpected.",
            "audio-input-microphone",
            &[BLOCK, "Block"],
        ) && let Ok(mut map) = self.pending.lock()
        {
            map.insert(id, key.to_string());
        }
    }

    /// A blocked program tried to record.
    pub fn blocked(&self, label: &str) {
        self.send(
            &format!("{label} was blocked"),
            "It tried to use the microphone and only receives silence.",
            "microphone-sensitivity-muted",
            &[],
        );
    }

    /// Plasma's on-screen display, as for the volume keys.
    pub fn osd(&self, muted: bool) {
        let Some(connection) = &self.connection else {
            return;
        };
        let (icon, text) = if muted {
            ("microphone-sensitivity-muted", "Microphone muted")
        } else {
            ("microphone-sensitivity-high", "Microphone on")
        };
        let _ = connection.call_method(
            Some("org.kde.plasmashell"),
            "/org/kde/osdService",
            Some("org.kde.osdService"),
            "showText",
            &(icon, text),
        );
    }
}
