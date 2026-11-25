//! Where the window opens the first time, and whether it is shown.
//!
//! The window runs through XWayland (see `main.rs`), so both questions go to
//! the X server. It opens centred on the primary monitor; after that the
//! window manager keeps it wherever the user moves it.

use std::sync::OnceLock;

use x11rb::connection::Connection;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xproto::{ConnectionExt as _, MapState};
use x11rb::rust_connection::RustConnection;

fn connection() -> Option<&'static (RustConnection, usize)> {
    static CONNECTION: OnceLock<Option<(RustConnection, usize)>> = OnceLock::new();
    CONNECTION
        .get_or_init(|| x11rb::connect(None).ok())
        .as_ref()
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Rect {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

/// Monitor rectangles in X pixels, primary first.
fn monitors() -> Vec<Rect> {
    let Some((conn, screen)) = connection() else {
        return Vec::new();
    };
    let root = conn.setup().roots[*screen].root;
    let Some(reply) = conn
        .randr_get_monitors(root, true)
        .ok()
        .and_then(|cookie| cookie.reply().ok())
    else {
        return Vec::new();
    };
    let mut list: Vec<(bool, Rect)> = reply
        .monitors
        .iter()
        .map(|m| {
            (
                m.primary,
                Rect {
                    x: f32::from(m.x),
                    y: f32::from(m.y),
                    width: f32::from(m.width),
                    height: f32::from(m.height),
                },
            )
        })
        .collect();
    list.sort_by_key(|(primary, _)| !primary);
    list.into_iter().map(|(_, rect)| rect).collect()
}

fn centred_on(monitor: Rect, width: f32, height: f32) -> (f32, f32) {
    (
        (monitor.x + (monitor.width - width) / 2.0).max(monitor.x),
        (monitor.y + (monitor.height - height) / 2.0).max(monitor.y),
    )
}

/// Top left corner that centres a window of `size` points on the primary
/// monitor. `current_scale` converts pixels to points.
pub fn centred(size: egui::Vec2, current_scale: f32) -> Option<egui::Pos2> {
    let scale = if current_scale > 0.0 {
        current_scale
    } else {
        1.0
    };
    let (x, y) = centred_on(*monitors().first()?, size.x * scale, size.y * scale);
    Some(egui::pos2(x / scale, y / scale))
}

/// Whether the X window is mapped, i.e. really on screen.
pub fn is_mapped(window: u32) -> bool {
    let Some((conn, _)) = connection() else {
        return false;
    };
    conn.get_window_attributes(window)
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .is_some_and(|attributes| attributes.map_state == MapState::VIEWABLE)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Rect = Rect {
        x: 0.0,
        y: 0.0,
        width: 3440.0,
        height: 1440.0,
    };

    #[test]
    fn the_window_is_centred() {
        assert_eq!(centred_on(SCREEN, 940.0, 640.0), (1250.0, 400.0));
    }

    #[test]
    fn a_window_larger_than_the_screen_starts_at_its_corner() {
        assert_eq!(centred_on(SCREEN, 4000.0, 2000.0), (0.0, 0.0));
    }
}
