use std::time::{Duration, Instant};

use egui::{
    Align, CornerRadius, FontFamily, Frame, Label, Layout, Margin, Pos2, Rect, RichText, Sense,
    Stroke, Vec2,
};

use crate::app::{GlosynApp, Mode};
use crate::audio::VoiceAccent;
use crate::config;
use crate::naming;
use crate::theme::service_color;
use crate::translate::Service;

use super::{
    Icon, check_timed_feedback, consume_app_shortcut, draw_dictionary_entry, draw_naming_pills,
    fade, icon_button, icon_button_active, keep_window_in_work_area, paint_hairline,
    paint_window_frame, paint_window_shell, pulsing_dot, skeleton, speaker_button, status_dot, sz,
    tip_with_hk, toggle_speak,
};

pub fn draw_minimal(app: &mut GlosynApp, ctx: &egui::Context) {
    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        app.request_hide(ctx);
        return;
    }

    let can_copy = !app.minimal.recognizing && !app.minimal.text.trim().is_empty();
    let has_source = !app.bubble.source.trim().is_empty();

    let copy_primary = can_copy
        && consume_app_shortcut(
            ctx,
            app.settings
                .hotkeys
                .active_combo(config::HK_APP_COPY_PRIMARY),
        );
    let copy_num1 = can_copy
        && consume_app_shortcut(
            ctx,
            app.settings
                .hotkeys
                .active_combo(config::HK_APP_COPY_NUMBERED),
        );
    if copy_primary || copy_num1 {
        ctx.copy_text(app.minimal.text.clone());
        app.minimal.copied_at = Some(Instant::now());
        app.minimal.copied_style = None;
    }
    if consume_app_shortcut(ctx, app.settings.hotkeys.active_combo(config::HK_APP_PIN)) {
        app.minimal.pinned = !app.minimal.pinned;
    }
    let mut expand_clicked =
        ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
    let mut open_settings_services = false;
    let mut star_clicked = false;
    let mut speak_request: Option<(String, String, VoiceAccent)> = None;
    let mut naming_copy: Option<(String, String)> = None;

    let reveal = app.reveal_opacity(ctx);
    let p = app.palette();
    let radius = app.panel_corner_radius(16);
    let min_width = app.minimal_width();
    let max_min_height = app.max_minimal_height();
    let screen_rect = ctx.screen_rect();
    paint_window_shell(
        &ctx.layer_painter(egui::LayerId::background()),
        screen_rect,
        &p,
        radius,
        reveal,
    );

    let copied_recently = check_timed_feedback(ctx, app.minimal.copied_at, Duration::from_secs(1));
    let copied_full_text = copied_recently && app.minimal.copied_style.is_none();
    let is_starred = has_source
        && app
            .history
            .is_starred(&app.bubble.source, &app.bubble.target_lang);

    // 1. Anchored Top Drag Handle Strip
    let top_resp = egui::TopBottomPanel::top("minimal-drag-strip")
        .frame(Frame::NONE.inner_margin(Margin::ZERO))
        .show_separator_line(false)
        .exact_height(16.0)
        .show(ctx, |ui| {
            ui.set_opacity(reveal);
            let (grab_rect, grab_resp) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 16.0), Sense::drag());
            if grab_resp.drag_started() {
                ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }
            let pill_color = if grab_resp.hovered() {
                p.muted
            } else {
                p.border_strong
            };
            let pill_rect = Rect::from_center_size(
                grab_rect.center() + Vec2::new(0.0, 1.0),
                Vec2::new(32.0, 3.0),
            );
            ui.painter()
                .rect_filled(pill_rect, CornerRadius::same(2), pill_color);
        });
    let top_h = top_resp.response.rect.height();

    // 2. Anchored Quiet Bottom Micro-Dock (never clipped while height animates)
    let bottom_resp = egui::TopBottomPanel::bottom("minimal-micro-dock")
        .frame(
            Frame::NONE
                .fill(fade(p.sidebar, reveal))
                .corner_radius(CornerRadius {
                    nw: 0,
                    ne: 0,
                    sw: radius,
                    se: radius,
                })
                .inner_margin(Margin::ZERO),
        )
        .show_separator_line(false)
        .show(ctx, |ui| {
            ui.set_opacity(reveal);
            let prev_spacing_y = ui.spacing().item_spacing.y;
            ui.spacing_mut().item_spacing.y = 0.0;
            paint_hairline(ui, &p);
            Frame::NONE
                .inner_margin(Margin {
                    left: 14,
                    right: 10,
                    top: 7,
                    bottom: 7,
                })
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = prev_spacing_y;
                    let mut left_end_x = ui.min_rect().left();
                    let mut right_start_x = ui.min_rect().right();
                    let s_meta = sz(ui, 11.5);
                    let s_sub = sz(ui, 10.5);
                    let scale = crate::theme::ui_scale(ui.ctx());
                    let btn_count = 3 + usize::from(can_copy) * (2 + usize::from(has_source));
                    let right_reserve = (btn_count as f32 * (27.0 * scale) + 12.0).round();

                    let dock_row = ui.horizontal(|ui| {
                        let max_left = (ui.available_width() - right_reserve).max(72.0);
                        ui.scope(|ui| {
                            ui.set_max_width(max_left);
                            ui.spacing_mut().item_spacing.x = 6.0;
                            if app.minimal.recognizing {
                                pulsing_dot(ui, p.accent, 7.0);
                                ui.add(
                                    Label::new(
                                        RichText::new("正在识别文字…")
                                            .size(s_meta)
                                            .color(p.accent_text),
                                    )
                                    .truncate(),
                                );
                            } else if app.minimal.loading && app.minimal.text.is_empty() {
                                pulsing_dot(ui, p.accent, 7.0);
                                ui.add(
                                    Label::new(
                                        RichText::new("正在翻译…")
                                            .size(s_meta)
                                            .color(p.accent_text),
                                    )
                                    .truncate(),
                                );
                            } else if let Some(svc) = app.minimal.service {
                                if app.minimal.streaming {
                                    pulsing_dot(ui, service_color(svc), 7.0);
                                } else {
                                    status_dot(ui, service_color(svc), 7.0);
                                }
                                ui.add(
                                    Label::new(
                                        RichText::new(svc.label(&app.settings.services))
                                            .size(s_meta)
                                            .color(p.muted),
                                    )
                                    .truncate(),
                                );
                                if app.minimal.streaming {
                                    ui.add(
                                        Label::new(
                                            RichText::new("生成中…")
                                                .size(s_sub)
                                                .color(p.accent_text),
                                        )
                                        .truncate(),
                                    );
                                } else if let Some(elapsed) = app.minimal.elapsed {
                                    let ms = elapsed.as_millis();
                                    let label = if ms < 100 {
                                        format!("{ms}ms")
                                    } else {
                                        format!("{:.2}s", elapsed.as_secs_f32())
                                    };
                                    ui.add(
                                        Label::new(
                                            RichText::new(label)
                                                .size(s_sub)
                                                .family(FontFamily::Monospace)
                                                .color(p.clear),
                                        )
                                        .truncate(),
                                    );
                                }
                            } else {
                                status_dot(ui, p.accent, 7.0);
                                ui.add(
                                    Label::new(
                                        RichText::new("极简浮窗").size(s_meta).color(p.muted),
                                    )
                                    .truncate(),
                                );
                            }
                            left_end_x = ui.min_rect().right();
                        });

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            if icon_button(ui, Icon::Close, p.muted, "隐藏浮窗 (Esc)").clicked()
                            {
                                app.request_hide(ctx);
                            }
                            let pin_tip = tip_with_hk(
                                if app.minimal.pinned {
                                    "取消固定"
                                } else {
                                    "固定浮窗"
                                },
                                app.settings.hotkeys.active_combo(config::HK_APP_PIN),
                            );
                            let pin = icon_button_active(
                                ui,
                                if app.minimal.pinned {
                                    Icon::PinActive
                                } else {
                                    Icon::Pin
                                },
                                app.minimal.pinned,
                                &p,
                                &pin_tip,
                            );
                            if pin.clicked() {
                                app.minimal.pinned = !app.minimal.pinned;
                            }
                            if icon_button(ui, Icon::Expand, p.muted, "展开至完整翻译面板 (Enter)")
                                .clicked()
                            {
                                expand_clicked = true;
                            }
                            if can_copy {
                                let copy_icon = if copied_full_text {
                                    Icon::Check
                                } else {
                                    Icon::Copy
                                };
                                let copy_color = if copied_full_text { p.green } else { p.muted };
                                let copy_hk = app
                                    .settings
                                    .hotkeys
                                    .active_combo(config::HK_APP_COPY_PRIMARY)
                                    .or_else(|| {
                                        app.settings
                                            .hotkeys
                                            .active_combo(config::HK_APP_COPY_NUMBERED)
                                    });
                                let copy_tip = tip_with_hk("复制译文", copy_hk);
                                if icon_button(ui, copy_icon, copy_color, &copy_tip).clicked() {
                                    ctx.copy_text(app.minimal.text.clone());
                                    app.minimal.copied_at = Some(Instant::now());
                                    app.minimal.copied_style = None;
                                }
                                if has_source {
                                    let star_icon = if is_starred {
                                        Icon::StarFilled
                                    } else {
                                        Icon::Star
                                    };
                                    let star_col = if is_starred { p.amber } else { p.muted };
                                    let star_tip = if is_starred {
                                        "从生词本移除"
                                    } else {
                                        "收藏至生词本"
                                    };
                                    if icon_button(ui, star_icon, star_col, star_tip).clicked() {
                                        star_clicked = true;
                                    }
                                }
                                if speaker_button(ui, "minimal", &p, "朗读译文").clicked() {
                                    toggle_speak(
                                        "minimal",
                                        app.minimal.text.clone(),
                                        VoiceAccent::Auto,
                                        &app.settings,
                                        ctx,
                                    );
                                }
                            }
                            right_start_x = ui.min_rect().left();
                        });
                    });

                    // Allow dragging from the unoccupied left/middle area of the bottom dock.
                    let dr = dock_row.response.rect;
                    let drag_right = (right_start_x - 4.0).max(left_end_x);
                    if drag_right > dr.left() + 24.0 {
                        let left_drag = Rect::from_min_max(dr.min, Pos2::new(drag_right, dr.max.y));
                        if ui
                            .interact(left_drag, ui.id().with("minimal-dock-drag"), Sense::drag())
                            .drag_started()
                        {
                            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                        }
                    }
                });
        });
    let dock_h = bottom_resp.response.rect.height();

    // 3. Primary translation, dictionary and naming controls.
    let max_scroll_h = (max_min_height - top_h - dock_h - 14.0).max(60.0);
    let mut scroll_content_h = 36.0_f32;
    let source_word_for_audio = app.bubble.source.trim().to_owned();

    // Resolve naming candidate: prefer English translation output (e.g. CJK -> EN),
    // otherwise fall back to English/identifier source text (e.g. EN -> CJK).
    let naming_candidate: Option<String> = if !app.settings.copy_formats.is_empty()
        && !app.minimal.recognizing
        && app.minimal.error.is_none()
    {
        if !app.minimal.streaming && naming::is_identifier_like(&app.minimal.text) {
            Some(app.minimal.text.clone())
        } else if naming::is_convertible_source(&app.bubble.source) {
            Some(app.bubble.source.clone())
        } else {
            None
        }
    } else {
        None
    };

    egui::CentralPanel::default()
        .frame(Frame::NONE.inner_margin(Margin {
            left: 16,
            right: 16,
            top: 2,
            bottom: 12,
        }))
        .show(ctx, |ui| {
            ui.set_opacity(reveal);
            let s_body = sz(ui, 15.0);
            let s_err = sz(ui, 13.0);
            let s_btn = sz(ui, 11.5);
            let scroll = ui
                .scope(|ui| {
                    ui.spacing_mut().scroll.floating = false;
                    ui.spacing_mut().scroll.bar_width = 4.0;
                    ui.visuals_mut().widgets.inactive.bg_fill = p.muted.gamma_multiply(0.45);
                    ui.visuals_mut().widgets.hovered.bg_fill = p.muted;
                    ui.visuals_mut().widgets.active.bg_fill = p.fg;
                    egui::ScrollArea::vertical()
                        .id_salt(("minimal-translation-scroll", app.minimal_scroll_generation))
                        .max_height(max_scroll_h)
                        .scroll_bar_visibility(
                            egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                        )
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            let has_entry = app.minimal.dictionary.is_some();
                            if (app.minimal.recognizing || app.minimal.loading)
                                && !has_entry
                                && app.minimal.text.is_empty()
                            {
                                skeleton(ui, &p, 0.5);
                            } else if let Some(error) = &app.minimal.error
                                && !has_entry
                            {
                                ui.label(RichText::new(error).size(s_err).color(p.red));
                                if error.contains("未配置")
                                    || error.contains("凭据")
                                    || error.contains("凭证")
                                    || error.contains("密钥")
                                    || error.contains("权限")
                                {
                                    ui.add_space(6.0);
                                    let btn = egui::Button::new(
                                        RichText::new("打开翻译服务设置")
                                            .size(s_btn)
                                            .color(p.accent_text),
                                    )
                                    .fill(p.accent_soft)
                                    .stroke(Stroke::new(1.0_f32, p.accent_border))
                                    .corner_radius(6);
                                    if ui
                                        .add(btn)
                                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                                        .clicked()
                                    {
                                        open_settings_services = true;
                                    }
                                }
                            } else if app.minimal.text.trim().is_empty() && !has_entry {
                                ui.label(RichText::new("暂无可用译文").size(s_err).color(p.muted));
                            } else {
                                let show_text = !app.minimal.text.is_empty()
                                    && (app.minimal.service != Some(Service::Dictionary)
                                        || !has_entry);
                                if show_text {
                                    ui.add(
                                        Label::new(
                                            RichText::new(&app.minimal.text)
                                                .size(s_body)
                                                .color(p.fg),
                                        )
                                        .wrap()
                                        .selectable(true),
                                    );
                                }

                                // Compact verb/noun POS, phonetics, word forms & derivatives
                                if let Some(dict) = &app.minimal.dictionary {
                                    if show_text {
                                        paint_hairline(ui, &p);
                                    }
                                    let dict_act = draw_dictionary_entry(
                                        ui,
                                        dict,
                                        "min:dict",
                                        true,
                                        app.settings.dict_sense_limit,
                                        &p,
                                    );
                                    if let Some((id, accent)) = dict_act.speak {
                                        speak_request =
                                            Some((id, source_word_for_audio.clone(), accent));
                                    }
                                }

                                if let Some(cand) = &naming_candidate {
                                    paint_hairline(ui, &p);
                                    if let Some(res) = draw_naming_pills(
                                        ui,
                                        cand,
                                        &app.settings.copy_formats,
                                        copied_recently,
                                        app.minimal.copied_style.as_deref(),
                                        &p,
                                    ) {
                                        naming_copy = Some(res);
                                    }
                                }
                            }
                        })
                })
                .inner;
            scroll_content_h = scroll.content_size.y;
        });

    paint_window_frame(ctx, screen_rect, &p, radius, reveal, app.dwm_rounded);

    if let Some((id, word, accent)) = speak_request {
        toggle_speak(&id, word, accent, &app.settings, ctx);
    }
    if let Some((style, formatted)) = naming_copy {
        ctx.copy_text(formatted);
        app.minimal.copied_at = Some(Instant::now());
        app.minimal.copied_style = Some(style);
    }
    if star_clicked {
        app.toggle_current_star();
    }
    if app.mode != Mode::Minimal {
        return;
    }
    if open_settings_services {
        app.open_settings(ctx);
        if let Some(ui) = &mut app.settings_ui {
            ui.tab = crate::app::SettingsTab::Services;
        }
        return;
    }
    if expand_clicked {
        app.expand_minimal_to_bubble(ctx);
        return;
    }

    let desired = (top_h + dock_h + 14.0 + scroll_content_h.min(max_scroll_h))
        .ceil()
        .clamp(92.0, max_min_height);
    let anim_id = egui::Id::new(("minimal-window-height", app.minimal.height_anim_gen));
    let animated = ctx
        .animate_value_with_time(anim_id, desired, 0.14)
        .clamp(92.0, max_min_height);
    let prev = app.minimal_height;
    app.minimal_height = animated;
    app.sync_window_size(ctx, Mode::Minimal, Vec2::new(min_width, animated));
    if (prev - animated).abs() > 0.5 || (animated - desired).abs() > 0.5 {
        keep_window_in_work_area(ctx, min_width, animated);
    }
}
