use egui::{
    Align2, Color32, CornerRadius, FontFamily, FontId, Frame, Pos2, Rect, Stroke, StrokeKind, Ui,
    Vec2,
};

use crate::app::GlosynApp;

const ACCENT: Color32 = Color32::from_rgb(76, 154, 255);
const ACCENT_BRIGHT: Color32 = Color32::from_rgb(124, 181, 255);

fn hud_bg() -> Color32 {
    Color32::from_rgba_unmultiplied(15, 17, 22, 238)
}

fn hud_border() -> Color32 {
    Color32::from_rgba_unmultiplied(255, 255, 255, 42)
}

fn guide_line() -> Color32 {
    Color32::from_rgba_unmultiplied(76, 154, 255, 76)
}

pub fn draw_snip(app: &mut GlosynApp, ctx: &egui::Context) {
    let Some(texture) = app.snip.texture.clone() else {
        return;
    };
    let Some(monitor) = app.snip.screenshot.as_ref().map(|s| s.monitor.clone()) else {
        return;
    };
    let scale = monitor.scale.max(0.5);
    let mut finish_rect: Option<(Rect, Rect)> = None;
    ctx.set_cursor_icon(egui::CursorIcon::Crosshair);

    egui::CentralPanel::default()
        .frame(Frame::NONE.fill(Color32::BLACK))
        .show(ctx, |ui| {
            let rect = ui.max_rect();
            ui.painter().image(
                texture.id(),
                rect,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                app.cancel_snip(ctx);
                return;
            }
            if ui.input(|i| i.pointer.secondary_clicked()) {
                if app.snip.start.is_some() {
                    app.snip.start = None;
                    app.snip.current = None;
                } else {
                    app.cancel_snip(ctx);
                    return;
                }
            }
            let pointer = ui.input(|i| i.pointer.interact_pos());
            if ui.input(|i| i.pointer.primary_pressed())
                && let Some(pos) = pointer
            {
                app.snip.start = Some(pos);
                app.snip.current = Some(pos);
            }
            if ui.input(|i| i.pointer.primary_down())
                && let (Some(_start), Some(pos)) = (app.snip.start, pointer)
            {
                app.snip.current = Some(Pos2::new(
                    pos.x.clamp(rect.min.x, rect.max.x),
                    pos.y.clamp(rect.min.y, rect.max.y),
                ));
            }
            if ui.input(|i| i.pointer.primary_released()) {
                if let (Some(start), Some(current)) = (app.snip.start, app.snip.current) {
                    let sel = Rect::from_two_pos(start, current);
                    if sel.width() > 6.0 && sel.height() > 6.0 {
                        finish_rect = Some((rect, sel));
                    }
                }
                app.snip.start = None;
                app.snip.current = None;
            }

            if let (Some(start), Some(current)) = (app.snip.start, app.snip.current) {
                let sel = Rect::from_two_pos(start, current);
                let dim = Color32::from_rgba_unmultiplied(8, 10, 14, 152);
                paint_outside(ui, rect, sel, dim);
                paint_crosshair(ui, rect, current, guide_line());

                // Subtle outer contrast halo + crisp cobalt frame
                ui.painter().rect_stroke(
                    sel.expand(1.0),
                    0,
                    Stroke::new(1.0_f32, Color32::from_black_alpha(140)),
                    StrokeKind::Outside,
                );
                ui.painter()
                    .rect_stroke(sel, 0, Stroke::new(1.5_f32, ACCENT), StrokeKind::Inside);
                paint_corners(ui, sel, ACCENT_BRIGHT);

                // Top-left dimension pill (cropped selection is passed to local Windows Media OCR).
                let w_px = (sel.width() * scale).round() as i32;
                let h_px = (sel.height() * scale).round() as i32;
                let too_small = sel.width() <= 6.0 || sel.height() <= 6.0;
                paint_dimension_pill(ui, rect, sel, &format!("{w_px} × {h_px} px"));
                paint_magnifier_loupe(
                    ui,
                    rect,
                    current,
                    &texture,
                    scale,
                    &format!("{w_px} × {h_px} px"),
                );
                paint_bottom_hud(
                    ui,
                    rect,
                    if too_small {
                        "继续拖动框选待翻译文字区域  /  右键重选  /  Esc 取消"
                    } else {
                        "松开鼠标立即识别并翻译  /  右键重选  /  Esc 取消"
                    },
                );
            } else if app.snip.start.is_none() {
                ui.painter()
                    .rect_filled(rect, 0, Color32::from_rgba_unmultiplied(8, 10, 14, 118));
                if let Some(pos) = pointer {
                    paint_crosshair(ui, rect, pos, guide_line());
                    let px_x = ((pos.x - rect.min.x) * scale).round() as i32;
                    let px_y = ((pos.y - rect.min.y) * scale).round() as i32;
                    paint_magnifier_loupe(
                        ui,
                        rect,
                        pos,
                        &texture,
                        scale,
                        &format!("{px_x}, {px_y} px"),
                    );
                }
                paint_bottom_hud(ui, rect, "拖动鼠标框选待翻译文字区域  /  右键或 Esc 取消");
            }
        });

    if let Some((ui_rect, sel)) = finish_rect {
        let cropped = app.snip.screenshot.as_ref().and_then(|shot| {
            let image = &shot.image;
            let ui_w = ui_rect.width().max(1.0);
            let ui_h = ui_rect.height().max(1.0);
            let norm_min_x = ((sel.min.x - ui_rect.min.x) / ui_w).clamp(0.0, 1.0);
            let norm_min_y = ((sel.min.y - ui_rect.min.y) / ui_h).clamp(0.0, 1.0);
            let norm_max_x = ((sel.max.x - ui_rect.min.x) / ui_w).clamp(0.0, 1.0);
            let norm_max_y = ((sel.max.y - ui_rect.min.y) / ui_h).clamp(0.0, 1.0);

            let x = (norm_min_x * image.width() as f32).floor() as u32;
            let y = (norm_min_y * image.height() as f32).floor() as u32;
            let x2 = (norm_max_x * image.width() as f32).ceil() as u32;
            let y2 = (norm_max_y * image.height() as f32).ceil() as u32;
            let w = x2.saturating_sub(x).min(image.width().saturating_sub(x));
            let h = y2.saturating_sub(y).min(image.height().saturating_sub(y));
            if w > 2 && h > 2 {
                Some(image::imageops::crop_imm(image, x, y, w, h).to_image())
            } else {
                None
            }
        });
        if let Some(crop) = cropped {
            let anchor_logical = Pos2::new(
                monitor.logical_x() + (sel.min.x - ui_rect.min.x) + 8.0,
                monitor.logical_y() + (sel.max.y - ui_rect.min.y) + 8.0,
            );
            app.start_ocr_from_snip(ctx, crop, anchor_logical, &monitor);
        }
    }
}

/// GPU-rendered 3.5x precision magnifier loupe that auto-flips away from screen edges
/// so users can frame small UI text and subtitles with single-pixel accuracy.
fn paint_magnifier_loupe(
    ui: &Ui,
    screen_rect: Rect,
    cursor: Pos2,
    texture: &egui::TextureHandle,
    _scale: f32,
    caption: &str,
) {
    let view_size = Vec2::new(124.0, 82.0);
    let footer_h = 20.0;
    let card_size = Vec2::new(view_size.x, view_size.y + footer_h);
    let offset = Vec2::new(22.0, 22.0);

    let x = if cursor.x + offset.x + card_size.x + 12.0 <= screen_rect.max.x {
        cursor.x + offset.x
    } else {
        (cursor.x - offset.x - card_size.x).max(screen_rect.min.x + 8.0)
    };
    let y = if cursor.y + offset.y + card_size.y + 56.0 <= screen_rect.max.y {
        cursor.y + offset.y
    } else {
        (cursor.y - offset.y - card_size.y).max(screen_rect.min.y + 8.0)
    };

    let card_rect = Rect::from_min_size(Pos2::new(x, y), card_size);
    let view_rect = Rect::from_min_size(card_rect.min, view_size);
    let footer_rect = Rect::from_min_size(
        Pos2::new(card_rect.min.x, view_rect.max.y),
        Vec2::new(view_size.x, footer_h),
    );

    let zoom = 3.5_f32;
    let ui_w = screen_rect.width().max(1.0);
    let ui_h = screen_rect.height().max(1.0);
    let half_u = (view_size.x / zoom) * 0.5 / ui_w;
    let half_v = (view_size.y / zoom) * 0.5 / ui_h;
    let cu = ((cursor.x - screen_rect.min.x) / ui_w).clamp(half_u, (1.0 - half_u).max(half_u));
    let cv = ((cursor.y - screen_rect.min.y) / ui_h).clamp(half_v, (1.0 - half_v).max(half_v));
    let uv = Rect::from_min_max(
        Pos2::new((cu - half_u).clamp(0.0, 1.0), (cv - half_v).clamp(0.0, 1.0)),
        Pos2::new((cu + half_u).clamp(0.0, 1.0), (cv + half_v).clamp(0.0, 1.0)),
    );

    let p = ui.painter();
    p.rect_filled(card_rect, CornerRadius::same(8), hud_bg());

    let clipped = p.with_clip_rect(view_rect.shrink(1.0));
    clipped.image(texture.id(), view_rect, uv, Color32::WHITE);
    let c = view_rect.center();
    let ch_stroke = Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(76, 154, 255, 190));
    clipped.line_segment(
        [
            Pos2::new(view_rect.left(), c.y),
            Pos2::new(view_rect.right(), c.y),
        ],
        ch_stroke,
    );
    clipped.line_segment(
        [
            Pos2::new(c.x, view_rect.top()),
            Pos2::new(c.x, view_rect.bottom()),
        ],
        ch_stroke,
    );
    clipped.rect_stroke(
        Rect::from_center_size(c, Vec2::splat(5.0)),
        0,
        Stroke::new(1.2_f32, ACCENT_BRIGHT),
        StrokeKind::Outside,
    );

    p.line_segment(
        [
            Pos2::new(footer_rect.left() + 1.0, footer_rect.top()),
            Pos2::new(footer_rect.right() - 1.0, footer_rect.top()),
        ],
        Stroke::new(1.0_f32, hud_border()),
    );
    p.text(
        footer_rect.center(),
        Align2::CENTER_CENTER,
        format!("3.5×  {caption}"),
        FontId::new(10.5, FontFamily::Monospace),
        Color32::from_rgb(226, 230, 238),
    );
    p.rect_stroke(
        card_rect,
        CornerRadius::same(8),
        Stroke::new(1.0_f32, hud_border()),
        StrokeKind::Inside,
    );
}

fn paint_crosshair(ui: &Ui, rect: Rect, pos: Pos2, color: Color32) {
    let p = ui.painter();
    p.line_segment(
        [
            Pos2::new(rect.left(), pos.y),
            Pos2::new(rect.right(), pos.y),
        ],
        Stroke::new(1.0_f32, color),
    );
    p.line_segment(
        [
            Pos2::new(pos.x, rect.top()),
            Pos2::new(pos.x, rect.bottom()),
        ],
        Stroke::new(1.0_f32, color),
    );
}

fn paint_dimension_pill(ui: &Ui, rect: Rect, sel: Rect, label: &str) {
    let p = ui.painter();
    let s_dim = crate::theme::sz(ui.ctx(), 11.5);
    let galley = p.layout_no_wrap(
        label.to_owned(),
        FontId::new(s_dim, FontFamily::Monospace),
        Color32::from_rgb(242, 243, 246),
    );
    let badge_size = galley.size() + Vec2::new(24.0, 10.0);
    let label_y = if sel.min.y - badge_size.y - 8.0 >= rect.min.y + 4.0 {
        sel.min.y - badge_size.y - 8.0
    } else {
        (sel.min.y + 8.0).min(rect.max.y - badge_size.y - 4.0)
    };
    let label_x = sel.min.x.clamp(
        rect.min.x + 6.0,
        (rect.max.x - badge_size.x - 6.0).max(rect.min.x),
    );
    let bg = Rect::from_min_size(Pos2::new(label_x, label_y), badge_size);
    p.rect_filled(bg, CornerRadius::same(7), hud_bg());
    p.rect_stroke(
        bg,
        CornerRadius::same(7),
        Stroke::new(1.0_f32, hud_border()),
        StrokeKind::Inside,
    );
    p.circle_filled(Pos2::new(bg.left() + 10.0, bg.center().y), 3.0, ACCENT);
    p.galley(
        Pos2::new(bg.left() + 18.0, bg.center().y - galley.size().y * 0.5),
        galley,
        Color32::WHITE,
    );
}

fn paint_bottom_hud(ui: &Ui, rect: Rect, text: &str) {
    let p = ui.painter();
    let s_hud = crate::theme::sz(ui.ctx(), 12.5);
    let max_text_w = (rect.width() - 60.0).max(160.0);
    let galley = p.layout(
        text.to_owned(),
        FontId::new(s_hud, FontFamily::Proportional),
        Color32::from_rgb(236, 238, 243),
        max_text_w,
    );
    let pill_size = galley.size() + Vec2::new(34.0, 16.0);
    let center = Pos2::new(rect.center().x, rect.max.y - 36.0);
    let bg = Rect::from_center_size(center, pill_size);
    p.rect_filled(bg, CornerRadius::same(18), hud_bg());
    p.rect_stroke(
        bg,
        CornerRadius::same(18),
        Stroke::new(1.0_f32, hud_border()),
        StrokeKind::Inside,
    );
    p.circle_filled(Pos2::new(bg.left() + 14.0, bg.center().y), 3.5, ACCENT);
    p.galley(
        Pos2::new(bg.left() + 24.0, bg.center().y - galley.size().y * 0.5),
        galley,
        Color32::WHITE,
    );
}

fn paint_corners(ui: &Ui, sel: Rect, color: Color32) {
    let p = ui.painter();
    let len = 11.0_f32.min(sel.width() * 0.35).min(sel.height() * 0.35);
    let stroke = Stroke::new(2.5_f32, color);
    let corners = [
        (sel.left_top(), Vec2::new(len, 0.0), Vec2::new(0.0, len)),
        (sel.right_top(), Vec2::new(-len, 0.0), Vec2::new(0.0, len)),
        (sel.left_bottom(), Vec2::new(len, 0.0), Vec2::new(0.0, -len)),
        (
            sel.right_bottom(),
            Vec2::new(-len, 0.0),
            Vec2::new(0.0, -len),
        ),
    ];
    for (pt, dx, dy) in corners {
        p.line_segment([pt, pt + dx], stroke);
        p.line_segment([pt, pt + dy], stroke);
    }
}

fn paint_outside(ui: &Ui, rect: Rect, sel: Rect, color: Color32) {
    let p = ui.painter();
    p.rect_filled(
        Rect::from_min_max(rect.min, Pos2::new(rect.max.x, sel.min.y)),
        0,
        color,
    );
    p.rect_filled(
        Rect::from_min_max(Pos2::new(rect.min.x, sel.max.y), rect.max),
        0,
        color,
    );
    p.rect_filled(
        Rect::from_min_max(
            Pos2::new(rect.min.x, sel.min.y),
            Pos2::new(sel.min.x, sel.max.y),
        ),
        0,
        color,
    );
    p.rect_filled(
        Rect::from_min_max(
            Pos2::new(sel.max.x, sel.min.y),
            Pos2::new(rect.max.x, sel.max.y),
        ),
        0,
        color,
    );
}
