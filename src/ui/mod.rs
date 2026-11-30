//! Glosyn 2.0 egui rendering primitives and shared custom widgets.

mod bubble;
mod minimal;
mod settings;
mod snip;

use std::sync::OnceLock;

use egui::{
    Align2, Color32, CornerRadius, FontFamily, FontId, Frame, Margin, Pos2, Rect, RichText, Sense,
    Stroke, StrokeKind, Ui, Vec2,
};

use crate::audio::{self, VoiceAccent};
use crate::theme::Palette;

pub use bubble::draw_bubble;
pub use minimal::draw_minimal;
pub use settings::draw_settings;
pub use snip::draw_snip;

pub(super) fn is_identifier_like(text: &str) -> bool {
    crate::naming::is_identifier_like(text)
}

pub(super) fn sz(ui: &Ui, base: f32) -> f32 {
    crate::theme::sz(ui.ctx(), base)
}

/// Evaluates whether a transient feedback state (such as a `✓` copied icon) is
/// still within `window`, and deterministically schedules a follow-up repaint
/// slightly past `window` so Windows timer coalescing never leaves icons stuck.
pub(super) fn check_timed_feedback(
    ctx: &egui::Context,
    started: Option<std::time::Instant>,
    window: std::time::Duration,
) -> bool {
    let Some(at) = started else {
        return false;
    };
    let elapsed = at.elapsed();
    if elapsed < window {
        let remaining = (window + std::time::Duration::from_millis(24)).saturating_sub(elapsed);
        ctx.request_repaint_after(remaining.max(std::time::Duration::from_millis(16)));
        true
    } else {
        false
    }
}

pub(super) fn fade(color: Color32, opacity: f32) -> Color32 {
    let alpha = (color.a() as f32 * opacity.clamp(0.0, 1.0)).round() as u8;
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
}

/// Base translucent panel surface painted on the background layer.
pub(super) fn paint_window_shell(
    painter: &egui::Painter,
    rect: Rect,
    p: &Palette,
    radius: u8,
    opacity: f32,
) {
    let corners = CornerRadius::same(radius);
    painter.rect_filled(rect, corners, fade(p.panel, opacity));
}

/// Crisp 1px perimeter bezel and top-edge specular highlight painted above child
/// panels (`SidePanel` / `TopBottomPanel` / `CentralPanel`) so recessed sidebars
/// and footers never overwrite the window border at corners or seams.
pub(super) fn paint_window_frame(
    ctx: &egui::Context,
    rect: Rect,
    p: &Palette,
    radius: u8,
    opacity: f32,
) {
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::new("glosyn-window-bezel"),
    ));
    let corners = CornerRadius::same(radius);
    painter.rect_stroke(
        rect,
        corners,
        Stroke::new(1.0_f32, fade(p.border_strong, opacity)),
        StrokeKind::Inside,
    );
    let inset = (radius as f32).max(12.0);
    if rect.width() > inset * 2.0 {
        painter.line_segment(
            [
                Pos2::new(rect.left() + inset, rect.top() + 1.0),
                Pos2::new(rect.right() - inset, rect.top() + 1.0),
            ],
            Stroke::new(1.0_f32, fade(p.top_edge, opacity)),
        );
    }
}

pub(super) fn paint_card_edge(ui: &Ui, rect: Rect, p: &Palette, radius: u8) {
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(radius),
        Stroke::new(1.0_f32, p.border),
        StrokeKind::Inside,
    );
    let inset = (radius as f32).max(8.0);
    if rect.width() > inset * 2.0 {
        ui.painter().line_segment(
            [
                Pos2::new(rect.left() + inset, rect.top() + 1.0),
                Pos2::new(rect.right() - inset, rect.top() + 1.0),
            ],
            Stroke::new(1.0_f32, p.top_edge),
        );
    }
}

pub(super) fn paint_hairline(ui: &mut Ui, p: &Palette) {
    let width = ui.available_width().max(1.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 1.0), Sense::hover());
    ui.painter().line_segment(
        [
            Pos2::new(rect.left(), rect.center().y),
            Pos2::new(rect.right(), rect.center().y),
        ],
        Stroke::new(1.0_f32, p.border),
    );
}

pub(super) fn status_dot(ui: &mut Ui, color: Color32, diameter: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(diameter + 2.0), Sense::hover());
    ui.painter()
        .circle_filled(rect.center(), diameter * 0.5, color);
}

pub(super) fn pulsing_dot(ui: &mut Ui, color: Color32, diameter: f32) {
    let phase = (ui.ctx().input(|i| i.time) * 3.6).rem_euclid(std::f64::consts::TAU) as f32;
    let pulse = 0.45 + 0.55 * (phase.sin() * 0.5 + 0.5);
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(diameter + 2.0), Sense::hover());
    ui.painter().circle_filled(
        rect.center(),
        diameter * 0.5 * (0.85 + 0.15 * pulse),
        color.gamma_multiply(pulse),
    );
    ui.ctx()
        .request_repaint_after(std::time::Duration::from_millis(33));
}

pub(super) fn status_badge(ui: &mut Ui, text: &str, fg: Color32, bg: Color32) {
    let s = sz(ui, 11.0);
    Frame::NONE
        .fill(bg)
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(s).color(fg));
        });
}

pub(super) fn mono_pill(ui: &mut Ui, text: &str, fg: Color32, bg: Color32) {
    // Measure against a full row. The wrapping layout moves a chip to the next
    // row first, and only text wider than an entire row wraps inside the chip.
    let width = (ui.max_rect().width() - 12.0).floor().max(1.0);
    let font = FontId::new(sz(ui, 10.5), FontFamily::Monospace);
    let galley = ui.painter().layout(text.to_owned(), font, fg, width);
    let (rect, _) = ui.allocate_exact_size(galley.size() + Vec2::new(12.0, 4.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(5), bg);
    ui.painter()
        .galley(rect.min + Vec2::new(6.0, 2.0), galley, fg);
}

/// Custom animated pill toggle switch, scaling proportionally with `ui_scale`.
pub(super) fn toggle_switch(ui: &mut Ui, on: &mut bool, p: &Palette) -> egui::Response {
    let scale = crate::theme::ui_scale(ui.ctx()).clamp(0.92, 1.20);
    let desired_size = Vec2::new((34.0 * scale).round(), (20.0 * scale).round());
    let (rect, mut response) = ui.allocate_exact_size(desired_size, Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    let how_on = ui.ctx().animate_bool_responsive(response.id, *on);
    let bg = lerp_color(p.toggle_off, p.accent, how_on);
    let painter = ui.painter();
    let radius = rect.height() * 0.5;
    painter.rect_filled(rect, CornerRadius::same(radius as u8), bg);
    if response.hovered() {
        painter.rect_stroke(
            rect,
            CornerRadius::same(radius as u8),
            Stroke::new(1.0_f32, p.border_strong),
            StrokeKind::Inside,
        );
    }
    let thumb_r = rect.height() * 0.34;
    let thumb_x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), how_on);
    let thumb_center = Pos2::new(thumb_x, rect.center().y);
    painter.circle_filled(thumb_center + Vec2::new(0.0, 0.8), thumb_r, p.shadow);
    painter.circle_filled(thumb_center, thumb_r, Color32::WHITE);
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| -> u8 { (x as f32 + (y as f32 - x as f32) * t).round() as u8 };
    Color32::from_rgba_unmultiplied(
        mix(a.r(), b.r()),
        mix(a.g(), b.g()),
        mix(a.b(), b.b()),
        mix(a.a(), b.a()),
    )
}

pub(super) fn skeleton(ui: &mut Ui, p: &Palette, seed: f32) {
    let phase =
        (ui.ctx().input(|i| i.time) * 2.6 + seed as f64).rem_euclid(std::f64::consts::TAU) as f32;
    let alpha = 0.38 + 0.30 * (phase.sin() * 0.5 + 0.5);
    for (i, frac) in [0.90_f32, 0.68].into_iter().enumerate() {
        let width = (ui.available_width() * frac).max(40.0);
        let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 9.0), Sense::hover());
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(5),
            p.muted.gamma_multiply(alpha * (1.0 - i as f32 * 0.22)),
        );
        ui.add_space(4.0);
    }
    ui.ctx()
        .request_repaint_after(std::time::Duration::from_millis(33));
}

#[derive(Clone, Copy)]
pub(super) enum Icon {
    Close,
    Pin,
    PinActive,
    Speaker,
    SpeakerPlaying,
    Copy,
    Paste,
    Check,
    Swap,
    ChevronUp,
    ChevronDown,
    Gear,
    Sliders,
    Clock,
    Star,
    StarFilled,
    Expand,
    Compress,
    Stop,
    Eye,
    EyeOff,
    ArrowUp,
    ArrowDown,
    Grid,
    Keyboard,
    Info,
    Search,
}

pub(super) fn icon_button(
    ui: &mut Ui,
    icon: Icon,
    color: Color32,
    tooltip: &str,
) -> egui::Response {
    icon_button_ex(ui, icon, color, None, tooltip)
}

pub(super) fn icon_button_active(
    ui: &mut Ui,
    icon: Icon,
    active: bool,
    p: &Palette,
    tooltip: &str,
) -> egui::Response {
    let color = if active { p.accent_text } else { p.muted };
    let fill = if active { Some(p.accent_soft) } else { None };
    icon_button_ex(ui, icon, color, fill, tooltip)
}

fn icon_button_ex(
    ui: &mut Ui,
    icon: Icon,
    color: Color32,
    active_fill: Option<Color32>,
    tooltip: &str,
) -> egui::Response {
    let side = (25.0 * crate::theme::ui_scale(ui.ctx())).round().max(24.0);
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(side), Sense::click());
    let bg = if response.hovered() {
        Some(ui.visuals().widgets.hovered.bg_fill)
    } else {
        active_fill
    };
    if let Some(fill) = bg {
        ui.painter().rect_filled(rect, CornerRadius::same(7), fill);
    }
    let draw_color = if response.hovered() && active_fill.is_none() {
        ui.visuals().widgets.hovered.fg_stroke.color
    } else {
        color
    };
    paint_icon(ui.painter(), rect.center(), icon, draw_color);
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(tooltip)
}

pub(super) fn paint_icon(painter: &egui::Painter, c: Pos2, icon: Icon, color: Color32) {
    let stroke = Stroke::new(1.4_f32, color);
    match icon {
        Icon::Close => {
            painter.line_segment([c + Vec2::new(-4.0, -4.0), c + Vec2::new(4.0, 4.0)], stroke);
            painter.line_segment([c + Vec2::new(4.0, -4.0), c + Vec2::new(-4.0, 4.0)], stroke);
        }
        Icon::Pin => {
            let head = vec![
                c + Vec2::new(-3.0, -5.0),
                c + Vec2::new(3.0, -5.0),
                c + Vec2::new(2.0, -0.5),
                c + Vec2::new(4.5, 1.5),
                c + Vec2::new(-4.5, 1.5),
                c + Vec2::new(-2.0, -0.5),
            ];
            painter.add(egui::Shape::closed_line(head, stroke));
            painter.line_segment([c + Vec2::new(0.0, 1.5), c + Vec2::new(0.0, 6.0)], stroke);
        }
        Icon::PinActive => {
            let head = vec![
                c + Vec2::new(-3.0, -5.0),
                c + Vec2::new(3.0, -5.0),
                c + Vec2::new(2.0, -0.5),
                c + Vec2::new(4.5, 1.5),
                c + Vec2::new(-4.5, 1.5),
                c + Vec2::new(-2.0, -0.5),
            ];
            painter.add(egui::Shape::convex_polygon(head, color, Stroke::NONE));
            painter.line_segment([c + Vec2::new(0.0, 1.5), c + Vec2::new(0.0, 6.0)], stroke);
        }
        Icon::Speaker => {
            let points = vec![
                c + Vec2::new(-6.0, -2.0),
                c + Vec2::new(-2.8, -2.0),
                c + Vec2::new(1.2, -5.2),
                c + Vec2::new(1.2, 5.2),
                c + Vec2::new(-2.8, 2.0),
                c + Vec2::new(-6.0, 2.0),
            ];
            painter.add(egui::Shape::convex_polygon(points, color, Stroke::NONE));
            for radius in [3.5_f32, 6.0] {
                let mut arc = Vec::new();
                for step in 0..=8 {
                    let angle = -0.62 + 1.24 * step as f32 / 8.0;
                    arc.push(c + Vec2::new(1.2 + radius * angle.cos(), radius * angle.sin()));
                }
                painter.add(egui::Shape::line(arc, Stroke::new(1.2_f32, color)));
            }
        }
        Icon::SpeakerPlaying => {
            let phase =
                (painter.ctx().input(|i| i.time) * 7.5).rem_euclid(std::f64::consts::TAU) as f32;
            let points = vec![
                c + Vec2::new(-6.2, -2.0),
                c + Vec2::new(-3.0, -2.0),
                c + Vec2::new(0.8, -5.2),
                c + Vec2::new(0.8, 5.2),
                c + Vec2::new(-3.0, 2.0),
                c + Vec2::new(-6.2, 2.0),
            ];
            painter.add(egui::Shape::convex_polygon(points, color, Stroke::NONE));
            for (idx, x) in [3.1_f32, 5.4, 7.7].into_iter().enumerate() {
                let wave = ((phase + idx as f32 * 1.1).sin() * 0.5 + 0.5) * 3.2 + 1.5;
                painter.line_segment(
                    [c + Vec2::new(x, -wave), c + Vec2::new(x, wave)],
                    Stroke::new(1.3_f32, color),
                );
            }
            painter
                .ctx()
                .request_repaint_after(std::time::Duration::from_millis(33));
        }
        Icon::Copy => {
            let front = Rect::from_center_size(c + Vec2::new(1.5, 1.5), Vec2::new(8.5, 9.5));
            let back = Rect::from_center_size(c + Vec2::new(-1.8, -1.8), Vec2::new(8.5, 9.5));
            painter.rect_stroke(back, CornerRadius::same(2), stroke, StrokeKind::Inside);
            painter.rect_stroke(front, CornerRadius::same(2), stroke, StrokeKind::Inside);
        }
        Icon::Paste => {
            let board = Rect::from_center_size(c + Vec2::new(0.0, 1.0), Vec2::new(9.5, 10.5));
            let clip = Rect::from_center_size(c + Vec2::new(0.0, -4.4), Vec2::new(5.0, 2.6));
            painter.rect_stroke(board, CornerRadius::same(2), stroke, StrokeKind::Inside);
            painter.rect_filled(clip, CornerRadius::same(1), color);
        }
        Icon::Check => {
            painter.line_segment(
                [c + Vec2::new(-4.5, 0.2), c + Vec2::new(-1.2, 3.6)],
                Stroke::new(1.8_f32, color),
            );
            painter.line_segment(
                [c + Vec2::new(-1.2, 3.6), c + Vec2::new(4.8, -3.4)],
                Stroke::new(1.8_f32, color),
            );
        }
        Icon::Swap => {
            painter.line_segment(
                [c + Vec2::new(-5.5, -2.5), c + Vec2::new(5.5, -2.5)],
                stroke,
            );
            painter.line_segment([c + Vec2::new(5.5, -2.5), c + Vec2::new(2.8, -5.2)], stroke);
            painter.line_segment([c + Vec2::new(-5.5, 2.5), c + Vec2::new(5.5, 2.5)], stroke);
            painter.line_segment([c + Vec2::new(-5.5, 2.5), c + Vec2::new(-2.8, 5.2)], stroke);
        }
        Icon::ChevronUp => {
            painter.line_segment([c + Vec2::new(-3.8, 1.8), c + Vec2::new(0.0, -2.0)], stroke);
            painter.line_segment([c + Vec2::new(0.0, -2.0), c + Vec2::new(3.8, 1.8)], stroke);
        }
        Icon::ChevronDown => {
            painter.line_segment([c + Vec2::new(-3.8, -1.8), c + Vec2::new(0.0, 2.0)], stroke);
            painter.line_segment([c + Vec2::new(0.0, 2.0), c + Vec2::new(3.8, -1.8)], stroke);
        }
        Icon::Gear => {
            painter.circle_stroke(c, 2.8, stroke);
            for i in 0..8 {
                let angle = i as f32 * std::f32::consts::TAU / 8.0;
                let dir = Vec2::new(angle.cos(), angle.sin());
                painter.line_segment([c + dir * 4.4, c + dir * 6.0], stroke);
            }
        }
        Icon::Sliders => {
            for (y, knob_x) in [(-4.0_f32, -2.0_f32), (0.0, 2.5), (4.0, -1.0)] {
                painter.line_segment([c + Vec2::new(-5.5, y), c + Vec2::new(5.5, y)], stroke);
                painter.circle_filled(c + Vec2::new(knob_x, y), 1.8, color);
            }
        }
        Icon::Clock => {
            painter.circle_stroke(c, 5.6, stroke);
            painter.line_segment([c + Vec2::new(0.0, -3.2), c], stroke);
            painter.line_segment([c, c + Vec2::new(2.5, 1.5)], stroke);
        }
        Icon::Star | Icon::StarFilled => {
            let mut pts = Vec::with_capacity(10);
            for i in 0..10 {
                let angle = -std::f32::consts::FRAC_PI_2 + i as f32 * std::f32::consts::PI / 5.0;
                let r = if i % 2 == 0 { 6.0 } else { 2.6 };
                pts.push(c + Vec2::new(r * angle.cos(), r * angle.sin()));
            }
            if matches!(icon, Icon::StarFilled) {
                // Draw as 5 triangles from center so non-convex star fills cleanly.
                for i in 0..10 {
                    let next = (i + 1) % 10;
                    painter.add(egui::Shape::convex_polygon(
                        vec![c, pts[i], pts[next]],
                        color,
                        Stroke::NONE,
                    ));
                }
            } else {
                painter.add(egui::Shape::closed_line(pts, stroke));
            }
        }
        Icon::Expand => {
            painter.line_segment([c + Vec2::new(-4.8, 4.8), c + Vec2::new(4.8, -4.8)], stroke);
            painter.line_segment([c + Vec2::new(1.0, -4.8), c + Vec2::new(4.8, -4.8)], stroke);
            painter.line_segment([c + Vec2::new(4.8, -4.8), c + Vec2::new(4.8, -1.0)], stroke);
            painter.line_segment([c + Vec2::new(-4.8, 4.8), c + Vec2::new(-1.0, 4.8)], stroke);
            painter.line_segment([c + Vec2::new(-4.8, 4.8), c + Vec2::new(-4.8, 1.0)], stroke);
        }
        Icon::Compress => {
            painter.line_segment([c + Vec2::new(-5.2, 5.2), c + Vec2::new(-1.2, 1.2)], stroke);
            painter.line_segment([c + Vec2::new(-4.4, 1.2), c + Vec2::new(-1.2, 1.2)], stroke);
            painter.line_segment([c + Vec2::new(-1.2, 4.4), c + Vec2::new(-1.2, 1.2)], stroke);
            painter.line_segment([c + Vec2::new(5.2, -5.2), c + Vec2::new(1.2, -1.2)], stroke);
            painter.line_segment([c + Vec2::new(4.4, -1.2), c + Vec2::new(1.2, -1.2)], stroke);
            painter.line_segment([c + Vec2::new(1.2, -4.4), c + Vec2::new(1.2, -1.2)], stroke);
        }
        Icon::Stop => {
            let sq = Rect::from_center_size(c, Vec2::splat(7.5));
            painter.rect_filled(sq, CornerRadius::same(2), color);
        }
        Icon::Eye | Icon::EyeOff => {
            let mut upper = Vec::with_capacity(9);
            let mut lower = Vec::with_capacity(9);
            for step in 0..=8 {
                let t = step as f32 / 8.0;
                let x = -5.5 + 11.0 * t;
                let y = 3.4 * (t * std::f32::consts::PI).sin();
                upper.push(c + Vec2::new(x, -y));
                lower.push(c + Vec2::new(x, y));
            }
            painter.add(egui::Shape::line(upper, stroke));
            painter.add(egui::Shape::line(lower, stroke));
            painter.circle_filled(c, 1.6, color);
            if matches!(icon, Icon::EyeOff) {
                painter.line_segment([c + Vec2::new(-5.2, 4.6), c + Vec2::new(5.2, -4.6)], stroke);
            }
        }
        Icon::ArrowUp => {
            painter.line_segment([c + Vec2::new(0.0, 4.0), c + Vec2::new(0.0, -4.0)], stroke);
            painter.line_segment(
                [c + Vec2::new(-3.0, -1.0), c + Vec2::new(0.0, -4.0)],
                stroke,
            );
            painter.line_segment([c + Vec2::new(3.0, -1.0), c + Vec2::new(0.0, -4.0)], stroke);
        }
        Icon::ArrowDown => {
            painter.line_segment([c + Vec2::new(0.0, -4.0), c + Vec2::new(0.0, 4.0)], stroke);
            painter.line_segment([c + Vec2::new(-3.0, 1.0), c + Vec2::new(0.0, 4.0)], stroke);
            painter.line_segment([c + Vec2::new(3.0, 1.0), c + Vec2::new(0.0, 4.0)], stroke);
        }
        Icon::Grid => {
            let s = Vec2::splat(4.5);
            for (dx, dy) in [(-3.2, -3.2), (3.2, -3.2), (-3.2, 3.2), (3.2, 3.2)] {
                let r = Rect::from_center_size(c + Vec2::new(dx, dy), s);
                painter.rect_stroke(r, CornerRadius::same(1), stroke, StrokeKind::Inside);
            }
        }
        Icon::Keyboard => {
            let r = Rect::from_center_size(c, Vec2::new(12.0, 8.5));
            painter.rect_stroke(r, CornerRadius::same(2), stroke, StrokeKind::Inside);
            for dx in [-3.0_f32, 0.0, 3.0] {
                painter.circle_filled(c + Vec2::new(dx, -1.2), 0.9, color);
            }
            painter.line_segment([c + Vec2::new(-3.0, 1.8), c + Vec2::new(3.0, 1.8)], stroke);
        }
        Icon::Info => {
            painter.circle_stroke(c, 5.5, stroke);
            painter.circle_filled(c + Vec2::new(0.0, -2.2), 0.9, color);
            painter.line_segment([c + Vec2::new(0.0, -0.2), c + Vec2::new(0.0, 3.2)], stroke);
        }
        Icon::Search => {
            let lens = c + Vec2::new(-1.0, -1.0);
            painter.circle_stroke(lens, 4.0, stroke);
            painter.line_segment(
                [lens + Vec2::new(2.8, 2.8), c + Vec2::new(5.0, 5.0)],
                stroke,
            );
        }
    }
}

pub(super) fn logo(ui: &mut Ui, p: &Palette, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let dark = ui.visuals().dark_mode;
    static ICON_DARK: OnceLock<Option<egui::ColorImage>> = OnceLock::new();
    static ICON_LIGHT: OnceLock<Option<egui::ColorImage>> = OnceLock::new();
    let (id, tex_name, cache, bytes): (egui::Id, &str, &OnceLock<Option<egui::ColorImage>>, &[u8]) =
        if dark {
            (
                egui::Id::new("glosyn-app-logo-texture-dark"),
                "glosyn-app-logo-dark",
                &ICON_DARK,
                include_bytes!("../../assets/icon.png"),
            )
        } else {
            (
                egui::Id::new("glosyn-app-logo-texture-light"),
                "glosyn-app-logo-light",
                &ICON_LIGHT,
                include_bytes!("../../assets/icon-light.png"),
            )
        };
    let texture = ui
        .ctx()
        .data(|data| data.get_temp::<egui::TextureHandle>(id))
        .or_else(|| {
            let img = cache
                .get_or_init(|| {
                    let decoded = image::load_from_memory(bytes).ok()?.to_rgba8();
                    let (w, h) = decoded.dimensions();
                    Some(egui::ColorImage::from_rgba_unmultiplied(
                        [w as usize, h as usize],
                        decoded.as_raw(),
                    ))
                })
                .clone()?;
            let handle = ui
                .ctx()
                .load_texture(tex_name, img, egui::TextureOptions::LINEAR);
            ui.ctx()
                .data_mut(|data| data.insert_temp(id, handle.clone()));
            Some(handle)
        });
    if let Some(handle) = texture {
        ui.painter().image(
            handle.id(),
            rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
    } else {
        ui.painter()
            .circle_filled(rect.center(), size / 2.0, p.accent);
        ui.painter().text(
            rect.center() + Vec2::new(0.0, 0.5),
            Align2::CENTER_CENTER,
            "G",
            FontId::new(size * 0.55, FontFamily::Proportional),
            Color32::WHITE,
        );
    }
}

/// Interactive speaker button with live playback wave animation and click-to-stop.
pub(super) fn speaker_button(
    ui: &mut Ui,
    target_id: &str,
    p: &Palette,
    idle_tooltip: &str,
) -> egui::Response {
    let playing = audio::is_playing(target_id);
    let icon = if playing {
        Icon::SpeakerPlaying
    } else {
        Icon::Speaker
    };
    let tip = if playing {
        "正在朗读（点击停止）"
    } else {
        idle_tooltip
    };
    icon_button_active(ui, icon, playing, p, tip)
}

pub(super) fn toggle_speak(
    target_id: &str,
    text: String,
    accent: VoiceAccent,
    ctx: &egui::Context,
) {
    audio::toggle_speak(target_id, text, accent, ctx.clone());
}

/// Draw the non-activating floating micro-badge next to selected text.
pub fn draw_badge(app: &mut crate::app::GlosynApp, ctx: &egui::Context) {
    let p = app.palette();
    let radius = app.panel_corner_radius(9);
    let rect = ctx.screen_rect();
    let t = (app.badge.shown_at.elapsed().as_secs_f32() / 0.11).clamp(0.0, 1.0);
    let ease = 0.35 + 0.65 * (1.0 - (1.0 - t) * (1.0 - t));
    if t < 1.0 {
        ctx.request_repaint_after(std::time::Duration::from_millis(16));
    }
    paint_window_shell(
        &ctx.layer_painter(egui::LayerId::background()),
        rect,
        &p,
        radius,
        ease,
    );
    let mut clicked = false;
    egui::CentralPanel::default()
        .frame(Frame::NONE.inner_margin(Margin::ZERO))
        .show(ctx, |ui| {
            ui.set_opacity(ease);
            let (r, resp) = ui.allocate_exact_size(rect.size(), Sense::click());
            if resp.hovered() {
                ui.painter()
                    .rect_filled(r, CornerRadius::same(radius), p.accent_soft);
            }
            let icon_sz = (r.width().min(r.height()) * 0.6).clamp(16.0, 24.0);
            let icon_rect = Rect::from_center_size(r.center(), Vec2::splat(icon_sz));
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(icon_rect));
            logo(&mut child, &p, icon_sz);
            if resp
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text("点击或双击 Ctrl 翻译选中文字")
                .clicked()
            {
                clicked = true;
            }
        });
    paint_window_frame(ctx, rect, &p, radius, ease);
    if clicked {
        app.activate_selection_badge(ctx);
    }
}

/// Keep a floating window (`Bubble` or `Minimal`) within its monitor's usable
/// work area (respecting the Windows taskbar) as its height grows dynamically,
/// without interfering with active pointer drags at high refresh rates.
pub(super) fn keep_window_in_work_area(ctx: &egui::Context, width: f32, height: f32) {
    if ctx.input(|i| i.pointer.any_down()) {
        return;
    }
    let hwnd = crate::platform::main_window();
    let Some((left, top, right, bottom_rect)) = crate::platform::window_rect(hwnd) else {
        return;
    };
    let center_x = (left + right) / 2;
    let center_y = (top + bottom_rect) / 2;
    let Some(info) = crate::screen::monitor_at_point(center_x, center_y) else {
        return;
    };
    let scale = info.scale.max(0.5);
    let bottom = top as f32 + height * scale;
    let right_edge = left as f32 + width * scale;
    let max_bottom = (info.work_y + info.work_height as i32) as f32 - 12.0 * scale;
    let max_right = (info.work_x + info.work_width as i32) as f32 - 12.0 * scale;

    if bottom > max_bottom || right_edge > max_right {
        let (cur_lx, cur_ly) = info.physical_to_logical(left, top);
        let min_lx = info.logical_work_x() + 12.0;
        let min_ly = info.logical_work_y() + 12.0;
        let max_lx = (info.logical_work_x() + info.logical_work_width() - width - 12.0).max(min_lx);
        let max_ly =
            (info.logical_work_y() + info.logical_work_height() - height - 12.0).max(min_ly);
        let next_x = cur_lx.clamp(min_lx, max_lx);
        let next_y = cur_ly.clamp(min_ly, max_ly);
        if (next_x - cur_lx).abs() > 0.5 || (next_y - cur_ly).abs() > 0.5 {
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(Pos2::new(
                next_x, next_y,
            )));
        }
    }
}

pub(super) fn tip_with_hk(label: &str, combo: Option<&str>) -> String {
    match combo.map(str::trim).filter(|s| !s.is_empty()) {
        Some(hk) => format!("{label} ({hk})"),
        None => label.to_owned(),
    }
}

pub(super) fn parse_egui_shortcut(combo: &str) -> Option<(egui::Modifiers, egui::Key)> {
    let mut mods = egui::Modifiers::NONE;
    let mut key = None;
    for part in combo.split('+').map(str::trim).filter(|p| !p.is_empty()) {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods.ctrl = true,
            "alt" | "option" => mods.alt = true,
            "shift" => mods.shift = true,
            "win" | "super" | "meta" | "cmd" => mods.mac_cmd = true,
            other => key = egui_key_from_str(other),
        }
    }
    Some((mods, key?))
}

fn egui_key_from_str(name: &str) -> Option<egui::Key> {
    Some(match name {
        "a" => egui::Key::A,
        "b" => egui::Key::B,
        "c" => egui::Key::C,
        "d" => egui::Key::D,
        "e" => egui::Key::E,
        "f" => egui::Key::F,
        "g" => egui::Key::G,
        "h" => egui::Key::H,
        "i" => egui::Key::I,
        "j" => egui::Key::J,
        "k" => egui::Key::K,
        "l" => egui::Key::L,
        "m" => egui::Key::M,
        "n" => egui::Key::N,
        "o" => egui::Key::O,
        "p" => egui::Key::P,
        "q" => egui::Key::Q,
        "r" => egui::Key::R,
        "s" => egui::Key::S,
        "t" => egui::Key::T,
        "u" => egui::Key::U,
        "v" => egui::Key::V,
        "w" => egui::Key::W,
        "x" => egui::Key::X,
        "y" => egui::Key::Y,
        "z" => egui::Key::Z,
        "0" => egui::Key::Num0,
        "1" => egui::Key::Num1,
        "2" => egui::Key::Num2,
        "3" => egui::Key::Num3,
        "4" => egui::Key::Num4,
        "5" => egui::Key::Num5,
        "6" => egui::Key::Num6,
        "7" => egui::Key::Num7,
        "8" => egui::Key::Num8,
        "9" => egui::Key::Num9,
        "space" => egui::Key::Space,
        "enter" | "return" => egui::Key::Enter,
        "tab" => egui::Key::Tab,
        "escape" | "esc" => egui::Key::Escape,
        "f1" => egui::Key::F1,
        "f2" => egui::Key::F2,
        "f3" => egui::Key::F3,
        "f4" => egui::Key::F4,
        "f5" => egui::Key::F5,
        "f6" => egui::Key::F6,
        "f7" => egui::Key::F7,
        "f8" => egui::Key::F8,
        "f9" => egui::Key::F9,
        "f10" => egui::Key::F10,
        "f11" => egui::Key::F11,
        "f12" => egui::Key::F12,
        "minus" | "-" => egui::Key::Minus,
        "equals" | "=" => egui::Key::Equals,
        "comma" | "," => egui::Key::Comma,
        "period" | "." => egui::Key::Period,
        "slash" | "/" => egui::Key::Slash,
        "semicolon" | ";" => egui::Key::Semicolon,
        "quote" | "'" => egui::Key::Quote,
        "bracketleft" | "[" => egui::Key::OpenBracket,
        "bracketright" | "]" => egui::Key::CloseBracket,
        "backslash" | "\\" => egui::Key::Backslash,
        "backquote" | "`" => egui::Key::Backtick,
        _ => return None,
    })
}

/// Consume an active configurable panel shortcut (`None` means disabled by user).
pub(super) fn consume_app_shortcut(ctx: &egui::Context, combo: Option<&str>) -> bool {
    let Some((mods, key)) = combo.and_then(parse_egui_shortcut) else {
        return false;
    };
    consume_matching_key(ctx, mods, |k| k == key).is_some()
}

const NUMBER_KEYS: [egui::Key; 9] = [
    egui::Key::Num1,
    egui::Key::Num2,
    egui::Key::Num3,
    egui::Key::Num4,
    egui::Key::Num5,
    egui::Key::Num6,
    egui::Key::Num7,
    egui::Key::Num8,
    egui::Key::Num9,
];

pub(super) fn numbered_copy_index(ctx: &egui::Context, combo: Option<&str>) -> Option<usize> {
    let (mods, egui::Key::Num1) = parse_egui_shortcut(combo?)? else {
        return None;
    };
    let key = consume_matching_key(ctx, mods, |key| NUMBER_KEYS.contains(&key))?;
    NUMBER_KEYS.iter().position(|&k| k == key)
}

fn consume_matching_key(
    ctx: &egui::Context,
    mods: egui::Modifiers,
    accepts: impl Fn(egui::Key) -> bool,
) -> Option<egui::Key> {
    ctx.input_mut(|input| {
        let (index, key) = input.events.iter().enumerate().find_map(|(index, event)| {
            let (key, actual) = shortcut_key(event, input.modifiers)?;
            (accepts(key)
                && mods.ctrl == actual.ctrl
                && mods.shift == actual.shift
                && mods.alt == actual.alt
                && mods.mac_cmd == crate::platform::is_win_key_down())
            .then_some((index, key))
        })?;
        input.events.remove(index);
        Some(key)
    })
}

/// egui-winit delivers Ctrl+C/X/V as clipboard commands, including when Shift is held.
pub(super) fn shortcut_key(
    event: &egui::Event,
    current: egui::Modifiers,
) -> Option<(egui::Key, egui::Modifiers)> {
    match event {
        egui::Event::Key {
            key,
            physical_key,
            modifiers,
            pressed: true,
            repeat: false,
            ..
        } => {
            let key = physical_key
                .filter(|k| modifiers.shift && NUMBER_KEYS.contains(k))
                .unwrap_or(*key);
            Some((key, *modifiers))
        }
        egui::Event::Copy if current.ctrl => Some((egui::Key::C, current)),
        egui::Event::Cut if current.ctrl => Some((egui::Key::X, current)),
        egui::Event::Paste(_) if current.ctrl => Some((egui::Key::V, current)),
        _ => None,
    }
}

/// Keep conversion previews in tooltips so the controls stay stable as the source changes.
pub(super) fn draw_naming_pills(
    ui: &mut Ui,
    source_text: &str,
    copy_formats: &[String],
    copied_recently: bool,
    copied_style: Option<&str>,
    p: &Palette,
) -> Option<(String, String)> {
    let candidates = crate::naming::format_candidates(source_text, copy_formats);
    if candidates.is_empty() {
        return None;
    }
    let mut triggered: Option<(String, String)> = None;
    let scale = crate::theme::ui_scale(ui.ctx());
    let s_lbl = sz(ui, 10.5);
    let s_pill = sz(ui, 11.0);
    let min_h = (22.0 * scale).round().max(21.0);

    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(5.0, 5.0);
        ui.label(RichText::new("命名转换").size(s_lbl).color(p.clear));
        for (style, formatted) in candidates {
            let this_copied = copied_recently && copied_style == Some(style.as_str());
            let style_lbl = crate::naming::label(&style);
            let pill = egui::Button::new(
                RichText::new(if this_copied { "已复制" } else { style_lbl })
                    .size(s_pill)
                    .color(if this_copied { p.green } else { p.fg }),
            )
            .fill(if this_copied { p.green_soft } else { p.pill })
            .stroke(Stroke::new(
                1.0_f32,
                if this_copied {
                    p.green.gamma_multiply(0.50)
                } else {
                    p.border
                },
            ))
            .corner_radius(6)
            .min_size(Vec2::new(0.0, min_h));
            if ui
                .add(pill)
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(format!("点击复制{style_lbl}：{formatted}"))
                .clicked()
            {
                triggered = Some((style, formatted));
            }
        }
    });
    triggered
}

fn pos_badge_style(pos: &str, compact: bool, p: &Palette) -> (String, Color32, Color32) {
    let zh = crate::translate::pos_chinese_label(pos);
    let text = if zh.is_empty() || compact {
        if zh.is_empty() {
            pos.to_owned()
        } else {
            format!("{pos} {zh}")
        }
    } else {
        format!("{pos} {zh}")
    };
    let (fg, bg) = if pos.starts_with('v') || pos == "aux." {
        (p.green, p.green_soft)
    } else if pos.starts_with('n') || pos == "pl." {
        (p.accent_text, p.accent_soft)
    } else if pos.starts_with("adj") || pos.starts_with("adv") || pos == "a." || pos == "ad." {
        (p.amber, p.amber.gamma_multiply(0.16))
    } else {
        (p.muted, p.pill)
    };
    (text, fg, bg)
}

/// Shared structured lexical dictionary view (UK/US phonetics, lemma badge,
/// verb/noun/adjective POS badges, word inflections, and derivational family).
pub(super) fn draw_dictionary_entry(
    ui: &mut Ui,
    entry: &crate::translate::DictionaryEntry,
    id_prefix: &str,
    compact: bool,
    p: &Palette,
) -> Option<(String, VoiceAccent)> {
    let mut clicked_voice: Option<(String, VoiceAccent)> = None;
    let has_phonetics = !entry.us_phonetic.is_empty()
        || !entry.uk_phonetic.is_empty()
        || !entry.phonetic.is_empty();
    let has_header_pills = has_phonetics || entry.base_lemma.is_some();

    if has_header_pills {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
            let mut shown = false;
            if !entry.us_phonetic.is_empty() {
                let target_id = format!("{id_prefix}:us");
                if phonetic_audio_pill(ui, &target_id, &format!("美 /{}/", entry.us_phonetic), p)
                    .clicked()
                {
                    clicked_voice = Some((target_id, VoiceAccent::Us));
                }
                shown = true;
            }
            if !entry.uk_phonetic.is_empty() {
                let target_id = format!("{id_prefix}:uk");
                if phonetic_audio_pill(ui, &target_id, &format!("英 /{}/", entry.uk_phonetic), p)
                    .clicked()
                {
                    clicked_voice = Some((target_id, VoiceAccent::Uk));
                }
                shown = true;
            }
            if !shown && !entry.phonetic.is_empty() {
                let target_id = format!("{id_prefix}:ipa");
                if phonetic_audio_pill(ui, &target_id, &format!("/{}/", entry.phonetic), p)
                    .clicked()
                {
                    clicked_voice = Some((target_id, VoiceAccent::Auto));
                }
            }
            if let Some(lemma) = &entry.base_lemma {
                mono_pill(ui, &format!("原型 {lemma}"), p.accent_text, p.accent_soft);
            }
        });
        ui.add_space(if compact { 4.0 } else { 6.0 });
    }

    let s_meaning = sz(ui, if compact { 13.0 } else { 14.0 });
    let items = entry.resolved_pos_items();
    let max_items = if compact { 5 } else { items.len() };
    for item in items.into_iter().take(max_items) {
        if !item.pos.is_empty() {
            let (badge_txt, badge_fg, badge_bg) = pos_badge_style(&item.pos, compact, p);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                status_badge(ui, &badge_txt, badge_fg, badge_bg);
                ui.add(
                    egui::Label::new(RichText::new(&item.meaning).size(s_meaning).color(p.fg))
                        .wrap()
                        .selectable(true),
                );
            });
            ui.add_space(2.5);
        } else {
            ui.add(
                egui::Label::new(RichText::new(&item.meaning).size(s_meaning).color(p.fg))
                    .wrap()
                    .selectable(true),
            );
            ui.add_space(2.0);
        }
    }

    if !entry.word_forms.is_empty() {
        ui.add_space(if compact { 2.0 } else { 4.0 });
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(5.0, 4.0);
            ui.label(RichText::new("词形").size(sz(ui, 10.5)).color(p.clear));
            for (rel, wf) in &entry.word_forms {
                mono_pill(ui, &format!("{rel} {wf}"), p.muted, p.pill);
            }
        });
    }

    if !entry.derivatives.is_empty() {
        ui.add_space(if compact { 2.0 } else { 4.0 });
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(5.0, 4.0);
            ui.label(RichText::new("同根词").size(sz(ui, 10.5)).color(p.clear));
            for (pos, desc) in &entry.derivatives {
                let label = if pos.is_empty() {
                    desc.clone()
                } else {
                    format!("{pos} {desc}")
                };
                mono_pill(ui, &label, p.muted, p.pill);
            }
        });
    }

    clicked_voice
}

fn phonetic_audio_pill(ui: &mut Ui, target_id: &str, text: &str, p: &Palette) -> egui::Response {
    let playing = audio::is_playing(target_id);
    let font = FontId::new(sz(ui, 11.0), FontFamily::Monospace);
    let fg_base = if playing { p.accent_text } else { p.muted };
    let width = (ui.max_rect().width() - 30.0).floor().max(1.0);
    let galley = ui.painter().layout(text.to_owned(), font, fg_base, width);
    let height = (galley.size().y + 8.0).max(22.0);
    let desired = Vec2::new(galley.size().x + 30.0, height);
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());

    let fill = if playing {
        p.accent_soft
    } else if resp.hovered() {
        p.hover
    } else {
        p.pill
    };
    let border = if playing {
        p.accent_border
    } else if resp.hovered() {
        p.border_strong
    } else {
        p.border
    };
    let fg = if playing {
        p.accent_text
    } else if resp.hovered() {
        p.fg
    } else {
        p.muted
    };

    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(6), fill);
    painter.rect_stroke(
        rect,
        CornerRadius::same(6),
        Stroke::new(1.0_f32, border),
        StrokeKind::Inside,
    );
    paint_icon(
        painter,
        Pos2::new(rect.left() + 12.0, rect.center().y),
        if playing {
            Icon::SpeakerPlaying
        } else {
            Icon::Speaker
        },
        fg,
    );
    painter.galley(
        Pos2::new(rect.left() + 23.0, rect.center().y - galley.size().y * 0.5),
        galley,
        fg,
    );

    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(if playing {
            "正在播放词典真人发音（点击停止）"
        } else {
            "点击播放词典真人发音"
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexical_chips_wrap_long_tokens_and_render_every_form() {
        let ctx = egui::Context::default();
        crate::theme::install_scaled(&ctx, false, 1.25);
        let token = "uninterrupted".repeat(16);
        let entry = crate::translate::DictionaryEntry {
            base_lemma: Some(token.clone()),
            us_phonetic: token.clone(),
            word_forms: (0..16)
                .map(|n| (format!("form {n}"), token.clone()))
                .collect(),
            derivatives: (0..8)
                .map(|n| ("n.".into(), format!("family {n}")))
                .collect(),
            ..Default::default()
        };
        for compact in [false, true] {
            let mut heights = Vec::new();
            for width in [190.0, 410.0] {
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, 9000.0))),
                    ..Default::default()
                };
                let mut rect = Rect::NOTHING;
                let output = ctx.run(input, |ctx| {
                    egui::CentralPanel::default()
                        .frame(Frame::NONE)
                        .show(ctx, |ui| {
                            rect = ui
                                .scope(|ui| {
                                    draw_dictionary_entry(
                                        ui,
                                        &entry,
                                        "test",
                                        compact,
                                        &crate::theme::palette(false),
                                    )
                                })
                                .response
                                .rect;
                        });
                });
                assert!(rect.width() <= width + 1.0, "{rect:?} exceeds {width}");
                let labels: Vec<_> = output
                    .shapes
                    .iter()
                    .filter_map(|s| match &s.shape {
                        egui::Shape::Text(text) => Some(text.galley.as_ref()),
                        _ => None,
                    })
                    .collect();
                assert!(
                    labels
                        .iter()
                        .any(|g| g.text().starts_with("form 15 ") && g.rows.len() > 1)
                );
                assert!(labels.iter().any(|g| g.text() == "n. family 7"));
                heights.push(rect.height());
            }
            assert!(heights[0] > heights[1]);
        }
    }

    #[test]
    fn identifier_detection_supports_english_phrases_and_rejects_sentences() {
        assert!(is_identifier_like("user_id"));
        assert!(is_identifier_like("getUserProfile"));
        assert!(is_identifier_like("Get user configuration"));
        assert!(is_identifier_like("Get user configuration."));
        assert!(is_identifier_like("http server port 8080"));
        assert!(!is_identifier_like("你好世界"));
        assert!(!is_identifier_like("Hello, how are you?"));
        assert!(!is_identifier_like("First line\nSecond line"));
        assert!(!is_identifier_like(
            "one two three four five six seven eight nine words"
        ));
    }
}
