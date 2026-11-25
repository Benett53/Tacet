//! Custom widgets.
//!
//! egui's stock `Slider` carries a drag-value box and tick styling that does not
//! suit this app. These are drawn directly, which is both faster (a handful
//! of shapes, no layout nesting) and gives exact control over the look.

use egui::{
    Align, Align2, Color32, FontId, Rect, Response, Sense, Stroke, StrokeKind, Ui, Vec2, pos2,
};

use super::icons::{self, Icon};
use super::theme::{Palette, ROW_CORNER};

// Deliberately chunky: the point of the slider is that it can be grabbed and
// dragged without aiming carefully.
const TRACK_HEIGHT: f32 = 10.0;
const KNOB_RADIUS: f32 = 10.0;
const KNOB_RADIUS_ACTIVE: f32 = 11.5;
/// Extra vertical room so the whole strip responds, not just the track itself.
const HIT_PADDING: f32 = 5.0;

/// A horizontal slider over `min..=max`.
///
/// Returns a response whose `changed()` is true only while the value actually
/// moves, so the caller can send one command per change instead of per frame.
pub fn slider(
    ui: &mut Ui,
    value: &mut i32,
    min: i32,
    max: i32,
    palette: &Palette,
    enabled: bool,
) -> Response {
    let width = ui.available_width();
    let (rect, mut response) = ui.allocate_exact_size(
        Vec2::new(width, KNOB_RADIUS_ACTIVE * 2.0 + HIT_PADDING * 2.0),
        if enabled {
            Sense::click_and_drag()
        } else {
            Sense::hover()
        },
    );

    // Inset by the knob radius so the knob never overhangs the widget bounds.
    let track_left = rect.left() + KNOB_RADIUS_ACTIVE;
    let track_right = rect.right() - KNOB_RADIUS_ACTIVE;
    let track_width = (track_right - track_left).max(1.0);
    let centre_y = rect.center().y;

    if enabled && let Some(pointer) = response.interact_pointer_pos() {
        // Jump straight to the clicked position.
        let ratio = ((pointer.x - track_left) / track_width).clamp(0.0, 1.0);
        let new_value = min + (ratio * (max - min) as f32).round() as i32;

        if new_value != *value {
            *value = new_value;
            response.mark_changed();
        }
    }

    if !ui.is_rect_visible(rect) {
        return response;
    }

    let ratio = ((*value - min) as f32 / (max - min).max(1) as f32).clamp(0.0, 1.0);
    let knob_x = track_left + track_width * ratio;
    let painter = ui.painter();

    let dimmed = if enabled { 1.0 } else { 0.45 };

    // Unfilled track.
    painter.rect_filled(
        Rect::from_min_max(
            pos2(track_left, centre_y - TRACK_HEIGHT / 2.0),
            pos2(track_right, centre_y + TRACK_HEIGHT / 2.0),
        ),
        TRACK_HEIGHT / 2.0,
        palette.track.gamma_multiply(dimmed),
    );

    // Filled portion.
    if knob_x > track_left {
        painter.rect_filled(
            Rect::from_min_max(
                pos2(track_left, centre_y - TRACK_HEIGHT / 2.0),
                pos2(knob_x, centre_y + TRACK_HEIGHT / 2.0),
            ),
            TRACK_HEIGHT / 2.0,
            palette.accent.gamma_multiply(dimmed),
        );
    }

    let radius = if response.dragged() || response.hovered() {
        KNOB_RADIUS_ACTIVE
    } else {
        KNOB_RADIUS
    };

    painter.circle(
        pos2(knob_x, centre_y),
        radius * if enabled { 1.0 } else { 0.85 },
        palette.accent.gamma_multiply(dimmed),
        Stroke::new(2.0, palette.background),
    );

    response
}

/// Small square icon button used for mute, settings and the window controls.
pub fn icon_button(
    ui: &mut Ui,
    icon: Icon,
    tooltip: &str,
    active: bool,
    palette: &Palette,
) -> Response {
    let size = Vec2::splat(30.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());

    if ui.is_rect_visible(rect) {
        let painter = ui.painter();

        let fill = if active {
            palette.accent.gamma_multiply(0.22)
        } else if response.hovered() {
            palette.surface_hover
        } else {
            Color32::TRANSPARENT
        };

        if fill != Color32::TRANSPARENT {
            painter.rect_filled(rect, ROW_CORNER, fill);
        }

        if active {
            painter.rect_stroke(
                rect,
                ROW_CORNER,
                Stroke::new(1.0, palette.accent.gamma_multiply(0.7)),
                StrokeKind::Inside,
            );
        }

        let colour = if active {
            palette.accent
        } else if response.hovered() {
            palette.text
        } else {
            palette.text_dim
        };

        icons::draw(painter, rect, icon, colour, palette.background);
    }

    response.on_hover_text(tooltip)
}

/// Text button with a subtle surface, used in the settings panel.
pub fn chip_button(ui: &mut Ui, label: &str, active: bool, palette: &Palette) -> Response {
    let galley =
        ui.painter()
            .layout_no_wrap(label.to_string(), FontId::proportional(14.0), palette.text);

    let size = Vec2::new(galley.size().x + 22.0, 28.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());

    if ui.is_rect_visible(rect) {
        let painter = ui.painter();

        let fill = if active {
            palette.accent.gamma_multiply(0.22)
        } else if response.hovered() {
            palette.surface_hover
        } else {
            palette.surface
        };

        painter.rect_filled(rect, ROW_CORNER, fill);

        if active {
            painter.rect_stroke(
                rect,
                ROW_CORNER,
                Stroke::new(1.0, palette.accent.gamma_multiply(0.8)),
                StrokeKind::Inside,
            );
        }

        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(14.0),
            if active { palette.accent } else { palette.text },
        );
    }

    response
}

/// A round colour swatch for picking the accent.
pub fn colour_swatch(ui: &mut Ui, colour: Color32, active: bool, palette: &Palette) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::click());

    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        painter.circle_filled(rect.center(), 9.5, colour);

        if active || response.hovered() {
            painter.circle_stroke(
                rect.center(),
                12.0,
                Stroke::new(1.5, if active { colour } else { palette.text_dim }),
            );
        }
    }

    response
}

/// Height of the editable percentage field. Generous on purpose: the old
/// interface had a cramped 30×20 box that was awkward to hit.
const NUMBER_FIELD_HEIGHT: f32 = 30.0;

/// Editable number box.
///
/// Returns the new value while the typed text parses to something different.
/// `editing` holds the raw text of whichever field currently has focus, so a
/// half-typed number is not overwritten by the value it is about to become.
pub fn number_field(
    ui: &mut Ui,
    value: i32,
    range: (i32, i32),
    key: &str,
    editing: &mut Option<(String, String)>,
    palette: &Palette,
    width: f32,
) -> Option<i32> {
    let mut buffer = match editing {
        Some((editing_key, text)) if editing_key == key => text.clone(),
        _ => value.to_string(),
    };

    let response = ui.add_sized(
        Vec2::new(width, NUMBER_FIELD_HEIGHT),
        egui::TextEdit::singleline(&mut buffer)
            .font(FontId::proportional(15.0))
            .horizontal_align(Align::Center)
            .margin(egui::Margin::symmetric(2, 4))
            .text_color(palette.text),
    );

    if response.gained_focus() {
        *editing = Some((key.to_string(), value.to_string()));
        return None;
    }

    if response.lost_focus() {
        *editing = None;
        return None;
    }

    if !response.changed() {
        return None;
    }

    // Discard anything that is not a digit rather than blanking the field, which
    // is what the old interface did and what made it fight the user mid-edit.
    let negative = range.0 < 0 && buffer.trim_start().starts_with('-');
    let digits: String = buffer
        .chars()
        .filter(char::is_ascii_digit)
        .take(3)
        .collect();
    let digits = if negative {
        format!("-{digits}")
    } else {
        digits
    };

    *editing = Some((key.to_string(), digits.clone()));

    // An empty field is a valid intermediate state; nothing is applied yet.
    digits
        .parse::<i32>()
        .ok()
        .map(|parsed| parsed.clamp(range.0, range.1))
}

/// One entry in an unfolded list of choices.
pub fn list_option(ui: &mut Ui, name: &str, current: bool, palette: &Palette) -> Response {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 32.0), Sense::click());

    if ui.is_rect_visible(rect) {
        let painter = ui.painter();

        if current {
            painter.rect_filled(rect, ROW_CORNER, palette.accent.gamma_multiply(0.16));
        } else if response.hovered() {
            painter.rect_filled(rect, ROW_CORNER, palette.surface_hover);
        }

        // A dot marks the device in use, so the list works without colour too.
        if current {
            painter.circle_filled(
                pos2(rect.left() + 14.0, rect.center().y),
                3.5,
                palette.accent,
            );
        }

        let text_rect = Rect::from_min_max(
            pos2(rect.left() + 26.0, rect.top()),
            pos2(rect.right() - 8.0, rect.bottom()),
        );
        let colour = if current {
            palette.accent
        } else {
            palette.text
        };
        let galley = painter.layout(
            name.to_string(),
            FontId::proportional(14.0),
            colour,
            f32::INFINITY,
        );
        painter.with_clip_rect(text_rect).galley(
            pos2(text_rect.left(), rect.center().y - galley.size().y / 2.0),
            galley,
            colour,
        );
    }

    response.on_hover_text(name)
}

/// Text with a small down arrow, for something that unfolds a list. Drawn,
/// because the bundled font has no arrow glyph. Clipped to the space left.
pub fn dropdown(ui: &mut Ui, text: &str, size: f32, colour: Color32, open: bool) -> Response {
    let font = FontId::proportional(size);
    let galley = ui.painter().layout_no_wrap(text.to_string(), font, colour);
    let arrow = 14.0;
    let width = (galley.size().x + arrow).min(ui.available_width());
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(width, galley.size().y.max(16.0)), Sense::click());
    if ui.is_rect_visible(rect) {
        let colour = if response.hovered() {
            colour.gamma_multiply(1.4)
        } else {
            colour
        };
        let text_rect = Rect::from_min_max(rect.min, pos2(rect.right() - arrow, rect.bottom()));
        ui.painter().with_clip_rect(text_rect).galley(
            pos2(rect.left(), rect.center().y - galley.size().y / 2.0),
            galley,
            colour,
        );
        let centre = pos2(rect.right() - 6.0, rect.center().y);
        let s = 3.5;
        let points = if open {
            vec![
                pos2(centre.x - s, centre.y + s / 2.0),
                pos2(centre.x + s, centre.y + s / 2.0),
                pos2(centre.x, centre.y - s / 2.0),
            ]
        } else {
            vec![
                pos2(centre.x - s, centre.y - s / 2.0),
                pos2(centre.x + s, centre.y - s / 2.0),
                pos2(centre.x, centre.y + s / 2.0),
            ]
        };
        ui.painter()
            .add(egui::Shape::convex_polygon(points, colour, Stroke::NONE));
    }
    response
}

/// Entry of the navigation sidebar: icon and label over the full width.
pub fn nav_item(
    ui: &mut Ui,
    icon: Icon,
    label: &str,
    active: bool,
    dot: bool,
    palette: &Palette,
) -> Response {
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 36.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        if active {
            painter.rect_filled(rect, ROW_CORNER, palette.accent.gamma_multiply(0.18));
        } else if response.hovered() {
            painter.rect_filled(rect, ROW_CORNER, palette.surface_hover);
        }
        let colour = if active { palette.accent } else { palette.text };
        let icon_rect =
            Rect::from_center_size(pos2(rect.left() + 18.0, rect.center().y), Vec2::splat(24.0));
        icons::draw(painter, icon_rect, icon, colour, palette.surface);
        painter.text(
            pos2(rect.left() + 38.0, rect.center().y),
            Align2::LEFT_CENTER,
            label,
            FontId::proportional(14.5),
            colour,
        );
        if dot {
            painter.circle_filled(
                pos2(rect.right() - 12.0, rect.center().y),
                3.5,
                palette.accent,
            );
        }
    }
    response
}
