//! Vector icons drawn with the painter.
//!
//! Emoji glyphs were the obvious first choice, but the bundled emoji font only
//! covers part of what is needed here and the rest renders as tofu boxes. Drawing
//! them keeps every icon crisp at any DPI and consistent with the custom widgets.
//!
//! All shapes are authored on a 16×16 grid and mapped into the target rectangle.

use egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, pos2, vec2};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Close,
    /// Two sliders.
    Settings,
    /// Sound wave: the noise filter.
    Wave,
    Keyboard,
    Mic,
    MicMuted,
    /// Circle with a bar: blocked.
    Block,
    Trash,
}

/// Side of the design grid.
const GRID: f32 = 16.0;
/// Fraction of the button the icon occupies.
const SCALE: f32 = 0.66;

struct Canvas {
    origin: Pos2,
    unit: f32,
}

impl Canvas {
    fn new(rect: Rect) -> Self {
        let size = rect.width().min(rect.height()) * SCALE;
        Self {
            origin: rect.center() - vec2(size / 2.0, size / 2.0),
            unit: size / GRID,
        }
    }

    /// Grid coordinates to screen coordinates.
    fn at(&self, x: f32, y: f32) -> Pos2 {
        pos2(self.origin.x + x * self.unit, self.origin.y + y * self.unit)
    }

    fn length(&self, value: f32) -> f32 {
        value * self.unit
    }
}

/// `background` is used to punch a gap where a shape overlaps another, so the
/// icon stays legible against whatever the button is filled with.
pub fn draw(painter: &Painter, rect: Rect, icon: Icon, color: Color32, background: Color32) {
    let canvas = Canvas::new(rect);
    // Scale the stroke with the icon so it stays proportional when zoomed.
    let stroke = Stroke::new(canvas.length(1.35).max(1.0), color);

    match icon {
        Icon::Close => {
            painter.line_segment([canvas.at(4.0, 4.0), canvas.at(12.0, 12.0)], stroke);
            painter.line_segment([canvas.at(12.0, 4.0), canvas.at(4.0, 12.0)], stroke);
        }

        Icon::Settings => {
            // Two sliders rather than three: at button size three rows sit so close
            // that the knobs eat the lines and the whole icon reads as noise.
            let line = Stroke::new(canvas.length(1.2).max(1.0), color);
            let knob_radius = canvas.length(2.4);

            for (y, knob_x) in [(5.5, 10.5), (10.5, 5.5)] {
                painter.line_segment([canvas.at(2.0, y), canvas.at(14.0, y)], line);
                painter.circle(
                    canvas.at(knob_x, y),
                    knob_radius,
                    color,
                    Stroke::new(canvas.length(1.3), background),
                );
            }
        }

        Icon::Wave => {
            // Bars of different height, like a level display.
            for (x, half) in [
                (2.5, 1.5),
                (5.25, 4.0),
                (8.0, 6.0),
                (10.75, 3.5),
                (13.5, 1.8),
            ] {
                painter.line_segment([canvas.at(x, 8.0 - half), canvas.at(x, 8.0 + half)], stroke);
            }
        }

        Icon::Keyboard => {
            let body = Rect::from_min_max(canvas.at(1.5, 4.0), canvas.at(14.5, 12.5));
            painter.rect_stroke(body, canvas.length(1.5), stroke, egui::StrokeKind::Middle);
            for row in [6.4, 8.6] {
                for column in 0..5 {
                    let x = 4.0 + column as f32 * 2.0;
                    painter.circle_filled(canvas.at(x, row), canvas.length(0.55), color);
                }
            }
            painter.line_segment([canvas.at(5.5, 10.6), canvas.at(10.5, 10.6)], stroke);
        }

        Icon::Mic | Icon::MicMuted => {
            // Capsule.
            let capsule = Rect::from_min_max(canvas.at(5.6, 1.6), canvas.at(10.4, 10.0));
            painter.rect_filled(capsule, canvas.length(2.4), color);
            // Cradle.
            let centre = canvas.at(8.0, 7.6);
            let radius = canvas.length(4.6);
            let points: Vec<Pos2> = (0..=16)
                .map(|step| {
                    let angle = std::f32::consts::PI * step as f32 / 16.0;
                    pos2(
                        centre.x + radius * angle.cos(),
                        centre.y + radius * angle.sin(),
                    )
                })
                .collect();
            painter.add(Shape::line(points, stroke));
            painter.line_segment([canvas.at(8.0, 12.2), canvas.at(8.0, 14.4)], stroke);
            painter.line_segment([canvas.at(5.4, 14.4), canvas.at(10.6, 14.4)], stroke);
            if icon == Icon::MicMuted {
                // A slash with a gap cut out of the shape below it.
                painter.line_segment(
                    [canvas.at(2.4, 2.4), canvas.at(13.6, 13.6)],
                    Stroke::new(canvas.length(3.4), background),
                );
                painter.line_segment([canvas.at(2.4, 2.4), canvas.at(13.6, 13.6)], stroke);
            }
        }

        Icon::Block => {
            painter.circle_stroke(canvas.at(8.0, 8.0), canvas.length(6.0), stroke);
            painter.line_segment([canvas.at(3.8, 12.2), canvas.at(12.2, 3.8)], stroke);
        }

        Icon::Trash => {
            painter.line_segment([canvas.at(2.8, 4.6), canvas.at(13.2, 4.6)], stroke);

            // Lid handle.
            painter.add(Shape::line(
                vec![
                    canvas.at(6.3, 4.6),
                    canvas.at(6.3, 2.6),
                    canvas.at(9.7, 2.6),
                    canvas.at(9.7, 4.6),
                ],
                stroke,
            ));

            // Body.
            painter.add(Shape::line(
                vec![
                    canvas.at(4.3, 4.6),
                    canvas.at(5.1, 13.6),
                    canvas.at(10.9, 13.6),
                    canvas.at(11.7, 4.6),
                ],
                stroke,
            ));
        }
    }
}
