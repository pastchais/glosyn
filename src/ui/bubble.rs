use std::time::{Duration, Instant};

use egui::{
    Align, Color32, CornerRadius, FontFamily, FontId, Frame, Label, Layout, Margin, Pos2, Rect,
    RichText, Sense, Stroke, StrokeKind, TextEdit, Ui, Vec2,
};

use crate::app::{CardState, GlosynApp, Mode};
use crate::audio::VoiceAccent;
use crate::history::{self, HistoryEntry};
use crate::languages;
use crate::naming;
use crate::theme::{Palette, service_color};
use crate::translate::{self, LlmProfile, Service};

use super::{
    Icon, check_timed_feedback, consume_app_shortcut, draw_dictionary_entry, draw_naming_pills,
    icon_button, icon_button_active, is_identifier_like, keep_window_in_work_area, logo, mono_pill,
    paint_card_edge, paint_hairline, paint_icon, paint_window_frame, paint_window_shell,
    pulsing_dot, skeleton, speaker_button, status_dot, sz, tip_with_hk, toggle_speak,
};
use crate::config;

pub fn draw_bubble(app: &mut GlosynApp, ctx: &egui::Context) {
    let history_filter_id = egui::Id::new("bubble-history-search");

    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) && !egui::Popup::is_any_open(ctx) {
        if app.bubble.show_history || app.bubble.show_services {
            // Progressive dismissal: close open transient drawers before hiding the panel.
            app.bubble.show_history = false;
            app.bubble.show_services = false;
            app.bubble.focus_composer = true;
        } else {
            app.request_hide(ctx);
            return;
        }
    }

    if consume_app_shortcut(ctx, app.settings.hotkeys.active_combo(config::HK_APP_PIN)) {
        app.bubble.pinned = !app.bubble.pinned;
    }
    if consume_app_shortcut(
        ctx,
        app.settings.hotkeys.active_combo(config::HK_APP_HISTORY),
    ) {
        app.bubble.show_history = !app.bubble.show_history;
        if app.bubble.show_history {
            app.bubble.show_services = false;
        }
    }
    let copy_primary_triggered = app
        .bubble
        .cards
        .iter()
        .any(|card| !card.text.trim().is_empty())
        && consume_app_shortcut(
            ctx,
            app.settings
                .hotkeys
                .active_combo(config::HK_APP_COPY_PRIMARY),
        );
    let mut visible = app.bubble.cards.iter_mut().filter(|c| !c.is_suppressed());
    let copy_target = if copy_primary_triggered {
        visible.find(|c| !c.text.trim().is_empty())
    } else {
        super::numbered_copy_index(
            ctx,
            app.settings
                .hotkeys
                .active_combo(config::HK_APP_COPY_NUMBERED),
        )
        .and_then(|index| visible.nth(index))
    };
    if let Some(card) = copy_target
        && !card.text.trim().is_empty()
    {
        ctx.copy_text(card.text.clone());
        card.copied_at = Some(Instant::now());
        card.copied_style = None;
    }

    let reveal = app.reveal_opacity(ctx);
    let p = app.palette();
    let radius = app.panel_corner_radius(16);
    let card_radius = app.card_corner_radius(12);
    let bubble_width = app.bubble_width();
    let inner_width = (bubble_width - 28.0).max(260.0);
    let max_bubble_height = app.max_bubble_height();
    let screen_rect = ctx.screen_rect();
    paint_window_shell(
        &ctx.layer_painter(egui::LayerId::background()),
        screen_rect,
        &p,
        radius,
        reveal,
    );

    let mut open_settings = false;
    let mut collapse_to_minimal = false;
    let visible_count = app
        .bubble
        .cards
        .iter()
        .filter(|card| !card.is_suppressed())
        .count();
    let has_middle_content = app.bubble.recognizing || !app.bubble.cards.is_empty();
    let show_update_bar = match &app.update_state {
        crate::updater::UpdateState::Available(info) => {
            info.asset_url.is_some()
                && app.dismissed_update_tag.as_deref() != Some(info.tag.as_str())
        }
        crate::updater::UpdateState::Downloading { .. }
        | crate::updater::UpdateState::ReadyToRestart { .. }
        | crate::updater::UpdateState::Installing => true,
        _ => false,
    };
    let show_status_row = visible_count > 0 || app.bubble.pinned;
    let show_bottom_bar = show_status_row || show_update_bar;

    // 1. Anchored Top Zone: Header + Optional Drawers + Composer + Optional AI Style Bar
    let top_resp = egui::TopBottomPanel::top("bubble-top-zone")
        .frame(Frame::NONE.inner_margin(Margin {
            left: 14,
            right: 14,
            top: 12,
            bottom: if !has_middle_content && !show_bottom_bar {
                12
            } else {
                8
            },
        }))
        .show_separator_line(false)
        .show(ctx, |ui| {
            ui.set_opacity(reveal);
            ui.set_width(inner_width);
            bubble_top_zone(
                app,
                ctx,
                ui,
                &p,
                card_radius,
                history_filter_id,
                &mut open_settings,
                &mut collapse_to_minimal,
            );
        });
    let top_h = top_resp.response.rect.height();

    if app.mode != Mode::Bubble {
        paint_window_frame(ctx, screen_rect, &p, radius, reveal, app.dwm_rounded);
        return;
    }
    if open_settings {
        app.open_settings(ctx);
        return;
    }
    if collapse_to_minimal {
        app.collapse_bubble_to_minimal(ctx);
        return;
    }

    // 2. Anchored bottom status & inline update bar.
    enum BubbleUpdateAction {
        Download(Box<crate::updater::ReleaseInfo>),
        Apply,
        Dismiss(String),
        OpenAbout,
    }
    let mut update_action: Option<BubbleUpdateAction> = None;
    let bottom_h = if show_bottom_bar {
        let bottom_resp = egui::TopBottomPanel::bottom("bubble-bottom-status")
            .frame(Frame::NONE.inner_margin(Margin {
                left: 14,
                right: 14,
                top: 0,
                bottom: 8,
            }))
            .show_separator_line(false)
            .show(ctx, |ui| {
                ui.set_opacity(reveal);
                ui.set_width(inner_width);
                let prev_y = ui.spacing().item_spacing.y;
                ui.spacing_mut().item_spacing.y = 0.0;
                paint_hairline(ui, &p);
                ui.add_space(7.0);
                ui.spacing_mut().item_spacing.y = prev_y;
                let s_status = sz(ui, 11.0);
                if show_update_bar {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        match &app.update_state {
                            crate::updater::UpdateState::Available(info) => {
                                status_dot(ui, p.green, 6.5);
                                let lbl = ui
                                    .add(
                                        Label::new(
                                            RichText::new(format!("发现新版本 {}", info.tag))
                                                .size(s_status)
                                                .color(p.fg),
                                        )
                                        .sense(Sense::click()),
                                    )
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .on_hover_text("查看更新详情");
                                if lbl.clicked() {
                                    update_action = Some(BubbleUpdateAction::OpenAbout);
                                }
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    if icon_button(ui, Icon::Close, p.clear, "本次暂不提示")
                                        .clicked()
                                    {
                                        update_action =
                                            Some(BubbleUpdateAction::Dismiss(info.tag.clone()));
                                    }
                                    if mini_tag_button(
                                        ui,
                                        "立即更新",
                                        p.accent_text,
                                        p.accent_soft,
                                        p.accent_border,
                                    )
                                    .clicked()
                                    {
                                        update_action = Some(BubbleUpdateAction::Download(
                                            Box::new(info.clone()),
                                        ));
                                    }
                                });
                            }
                            crate::updater::UpdateState::Downloading {
                                info,
                                downloaded,
                                total,
                                source,
                            } => {
                                pulsing_dot(ui, p.accent, 6.5);
                                let pct_txt = if let Some(tot) = total
                                    && *tot > 0
                                {
                                    let pct = (*downloaded as f64 / *tot as f64 * 100.0)
                                        .clamp(0.0, 100.0);
                                    format!("{pct:.0}%")
                                } else {
                                    format!("{:.1} MB", *downloaded as f64 / (1024.0 * 1024.0))
                                };
                                let title = if source.is_empty() {
                                    format!("正在下载 {}…", info.tag)
                                } else {
                                    format!("正在通过 {} 下载 {}…", source, info.tag)
                                };
                                ui.label(RichText::new(title).size(s_status).color(p.accent_text));
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(
                                        RichText::new(pct_txt)
                                            .size(s_status)
                                            .family(FontFamily::Monospace)
                                            .color(p.muted),
                                    );
                                });
                            }
                            crate::updater::UpdateState::ReadyToRestart { info, .. } => {
                                status_dot(ui, p.green, 6.5);
                                ui.label(
                                    RichText::new(format!("新版本 {} 已就绪", info.tag))
                                        .size(s_status)
                                        .color(p.fg),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if mini_tag_button(
                                        ui,
                                        "立即重启",
                                        p.accent_text,
                                        p.accent_soft,
                                        p.accent_border,
                                    )
                                    .clicked()
                                    {
                                        update_action = Some(BubbleUpdateAction::Apply);
                                    }
                                });
                            }
                            crate::updater::UpdateState::Installing => {
                                pulsing_dot(ui, p.accent, 6.5);
                                ui.label(
                                    RichText::new("正在替换程序并重启…")
                                        .size(s_status)
                                        .color(p.accent_text),
                                );
                            }
                            _ => {}
                        }
                    });
                    if show_status_row {
                        ui.add_space(5.0);
                    }
                }
                if show_status_row {
                    ui.horizontal(|ui| {
                        if visible_count > 0 {
                            if let Some(first) = app.settings.hotkeys.numbered_copy(1) {
                                let max_key = visible_count.min(9);
                                let kbd_label = if max_key == 1 {
                                    first
                                } else {
                                    format!("{first}–{max_key}")
                                };
                                mono_pill(ui, &kbd_label, p.muted, p.pill);
                                ui.label(RichText::new("复制译文").size(s_status).color(p.clear));
                            } else if let Some(hk) = app
                                .settings
                                .hotkeys
                                .active_combo(config::HK_APP_COPY_PRIMARY)
                            {
                                mono_pill(ui, hk, p.muted, p.pill);
                                ui.label(
                                    RichText::new("复制首选译文").size(s_status).color(p.clear),
                                );
                            }
                        }
                        if app.bubble.pinned {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(
                                    RichText::new("已固定").size(s_status).color(p.accent_text),
                                );
                            });
                        }
                    });
                }
            });
        bottom_resp.response.rect.height()
    } else {
        0.0
    };
    if let Some(act) = update_action {
        match act {
            BubbleUpdateAction::Download(info) => app.start_update_download(*info, true),
            BubbleUpdateAction::Apply => app.apply_ready_update(ctx, false),
            BubbleUpdateAction::Dismiss(tag) => app.dismissed_update_tag = Some(tag),
            BubbleUpdateAction::OpenAbout => {
                app.open_settings_about(ctx);
                paint_window_frame(ctx, screen_rect, &p, radius, reveal, app.dwm_rounded);
                return;
            }
        }
    }

    // 3. Result Cards Stream: measure ONLY intrinsic child heights (never `CentralPanel`'s
    //    greedy `ui.min_rect().height()`), preventing viewport-height positive feedback loops.
    let max_cards_h = (max_bubble_height - top_h - bottom_h - 4.0).max(96.0);
    let mut middle_content_h = 0.0_f32;
    let mut configure_request: Option<Service> = None;

    if has_middle_content {
        egui::CentralPanel::default()
            .frame(Frame::NONE.inner_margin(Margin {
                left: 14,
                right: 14,
                top: 1,
                bottom: 2,
            }))
            .show(ctx, |ui| {
                ui.set_opacity(reveal);
                ui.set_width(inner_width);

                let cur_visible_count = app
                    .bubble
                    .cards
                    .iter()
                    .filter(|card| !card.is_suppressed())
                    .count();

                if app.bubble.recognizing {
                    let s_ocr = sz(ui, 12.5);
                    let ocr_card = Frame::NONE
                        .fill(p.card)
                        .corner_radius(card_radius)
                        .inner_margin(Margin::symmetric(13, 11))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                pulsing_dot(ui, p.accent, 7.0);
                                ui.label(
                                    RichText::new("正在识别截图文字…")
                                        .size(s_ocr)
                                        .color(p.accent_text),
                                );
                            });
                            ui.add_space(8.0);
                            skeleton(ui, &p, 0.4);
                        });
                    paint_card_edge(ui, ocr_card.response.rect, &p, card_radius);
                    middle_content_h = ocr_card.response.rect.height() + 8.0;
                } else if cur_visible_count == 0 {
                    let start_y = ui.cursor().top();
                    ui.add_space(8.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new("当前服务暂无可用译文")
                                .size(sz(ui, 12.5))
                                .color(p.muted),
                        );
                    });
                    ui.add_space(10.0);
                    middle_content_h = (ui.cursor().top() - start_y).max(0.0);
                } else {
                    let mut copy_request: Option<String> = None;
                    let mut speak_request: Option<(String, String, VoiceAccent)> = None;
                    let mut lookup_request: Option<String> = None;
                    let mut retry_request: Option<Service> = None;
                    let mut stop_request: Option<Service> = None;
                    let source_word_for_audio = app.bubble.source.trim().to_owned();
                    let any_card_has_dict = app
                        .bubble
                        .cards
                        .iter()
                        .any(|c| !c.is_suppressed() && c.dictionary.is_some());

                    let scroll_out = egui::ScrollArea::vertical()
                        .id_salt("bubble-cards-scroll")
                        .max_height(max_cards_h)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            let card_count = app.bubble.cards.len();
                            let mut visible_idx = 0usize;
                            for index in 0..card_count {
                                if app.bubble.cards[index].is_suppressed() {
                                    continue;
                                }
                                let svc = app.bubble.cards[index].service;
                                let action = draw_card(
                                    ui,
                                    &mut app.bubble.cards[index],
                                    visible_idx,
                                    &source_word_for_audio,
                                    &p,
                                    card_radius,
                                    &app.settings,
                                );
                                visible_idx += 1;
                                if let Some(text) = action.copy {
                                    copy_request = Some(text);
                                }
                                if let Some(req) = action.speak {
                                    speak_request = Some(req);
                                }
                                if let Some(word) = action.lookup {
                                    lookup_request = Some(word);
                                }
                                if action.retry {
                                    retry_request = Some(svc);
                                }
                                if action.stop {
                                    stop_request = Some(svc);
                                }
                                if action.configure {
                                    configure_request = Some(svc);
                                }
                                if index + 1 < card_count {
                                    ui.add_space(7.0);
                                }
                            }

                            // When no enabled provider card natively emitted a dictionary entry
                            // (e.g. only Bilibili/OpenAI enabled, or CJK->EN word translation),
                            // render the lexical POS & word-form supplement card automatically.
                            if !any_card_has_dict && let Some(lex) = &app.bubble.lexical {
                                ui.add_space(7.0);
                                let lex_frame = Frame::NONE
                                    .fill(p.card)
                                    .corner_radius(card_radius)
                                    .inner_margin(Margin::symmetric(13, 10))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 6.0;
                                            status_dot(ui, service_color(Service::Dictionary), 7.0);
                                            ui.label(
                                                RichText::new("词性与词形")
                                                    .size(sz(ui, 12.5))
                                                    .strong()
                                                    .color(p.fg),
                                            );
                                        });
                                        ui.add_space(6.0);
                                        let dict_act = draw_dictionary_entry(
                                            ui,
                                            lex,
                                            "bubble:lex",
                                            false,
                                            app.settings.dict_sense_limit,
                                            &p,
                                        );
                                        if let Some((id, accent)) = dict_act.speak {
                                            speak_request =
                                                Some((id, source_word_for_audio.clone(), accent));
                                        }
                                        if let Some(word) = dict_act.lookup {
                                            lookup_request = Some(word);
                                        }
                                    });
                                paint_card_edge(ui, lex_frame.response.rect, &p, card_radius);
                            }

                            ui.add_space(2.0);
                        });
                    middle_content_h = scroll_out.content_size.y;

                    if let Some(text) = copy_request {
                        ctx.copy_text(text);
                    }
                    if let Some((target_id, text, accent)) = speak_request {
                        toggle_speak(&target_id, text, accent, &app.settings, ctx);
                    }
                    if let Some(service) = stop_request {
                        app.stop_card(service);
                    }
                    if let Some(service) = retry_request {
                        app.retry_card(service);
                    }
                    if let Some(word) = lookup_request {
                        app.bubble.source = word.clone();
                        let src =
                            if app.bubble.source_lang == "auto" || app.bubble.source_lang == "en" {
                                app.bubble.source_lang.clone()
                            } else {
                                "auto".to_owned()
                            };
                        let tgt = app.bubble.target_lang.clone();
                        app.start_translation(word, src, tgt);
                    }
                }
            });
    }

    paint_window_frame(ctx, screen_rect, &p, radius, reveal, app.dwm_rounded);

    if let Some(service) = configure_request {
        app.open_settings_for_service(ctx, service);
        return;
    }
    if app.mode != Mode::Bubble {
        return;
    }

    let middle_pad = if middle_content_h > 0.5 { 4.0 } else { 0.0 };
    let desired = (top_h + bottom_h + middle_pad + middle_content_h.min(max_cards_h))
        .ceil()
        .clamp(108.0, max_bubble_height);
    let anim_id = egui::Id::new(("bubble-window-height", app.bubble.height_anim_gen));
    let animated = ctx
        .animate_value_with_time(anim_id, desired, 0.14)
        .clamp(108.0, max_bubble_height);
    let prev = app.bubble_height;
    app.bubble_height = animated;
    app.sync_window_size(ctx, Mode::Bubble, Vec2::new(bubble_width, animated));
    if animated > prev + 0.5 || (animated - desired).abs() > 0.5 {
        keep_window_in_work_area(ctx, bubble_width, animated);
    }
}

#[allow(clippy::too_many_arguments)]
fn bubble_top_zone(
    app: &mut GlosynApp,
    ctx: &egui::Context,
    ui: &mut Ui,
    p: &Palette,
    card_radius: u8,
    history_filter_id: egui::Id,
    open_settings: &mut bool,
    collapse_to_minimal: &mut bool,
) {
    // Slim top edge drag zone above the header row.
    let top_drag_rect = Rect::from_min_size(
        Pos2::new(ui.min_rect().left(), ui.min_rect().top() - 12.0),
        Vec2::new(ui.available_width(), 12.0),
    );
    if ui
        .interact(
            top_drag_rect,
            ui.id().with("bubble-top-drag"),
            Sense::drag(),
        )
        .drag_started()
    {
        ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
    }

    let enabled_count = app.settings.services.enabled.len();
    let has_results = app.bubble.cards.iter().any(|c| !c.is_suppressed());

    // Integrated Slim Header: Logo + Inline Language Route Capsule + Non-overlapping Drag Gap + Action Rail
    let mut left_end_x = ui.min_rect().left();
    let mut right_start_x = ui.min_rect().right();
    let header_resp = ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let logo_rect = ui.cursor().min;
        logo(ui, p, 20.0);
        let logo_drag = Rect::from_min_size(logo_rect, Vec2::splat(22.0));
        if ui
            .interact(logo_drag, ui.id().with("bubble-logo-drag"), Sense::drag())
            .drag_started()
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }

        let capsule_right = draw_inline_lang_capsule(app, ui, p);
        left_end_x = capsule_right + 4.0;

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            if icon_button(ui, Icon::Close, p.muted, "隐藏窗口 (Esc)").clicked() {
                app.request_hide(ctx);
            }
            if icon_button(ui, Icon::Gear, p.muted, "偏好设置").clicked() {
                *open_settings = true;
            }
            let pin_tip = tip_with_hk(
                if app.bubble.pinned {
                    "取消固定"
                } else {
                    "固定窗口"
                },
                app.settings.hotkeys.active_combo(config::HK_APP_PIN),
            );
            let pin = icon_button_active(
                ui,
                if app.bubble.pinned {
                    Icon::PinActive
                } else {
                    Icon::Pin
                },
                app.bubble.pinned,
                p,
                &pin_tip,
            );
            if pin.clicked() {
                app.bubble.pinned = !app.bubble.pinned;
            }
            if has_results && icon_button(ui, Icon::Compress, p.muted, "收起为极简浮窗").clicked()
            {
                *collapse_to_minimal = true;
            }
            let hist_tip = tip_with_hk(
                "本地历史与生词本",
                app.settings.hotkeys.active_combo(config::HK_APP_HISTORY),
            );
            if icon_button_active(ui, Icon::Clock, app.bubble.show_history, p, &hist_tip).clicked()
            {
                app.bubble.show_history = !app.bubble.show_history;
                if app.bubble.show_history {
                    app.bubble.show_services = false;
                }
            }

            let pill_resp = services_toggle_pill(ui, enabled_count, app.bubble.show_services, p);
            right_start_x = pill_resp.rect.left() - 4.0;
            if pill_resp.clicked() {
                app.bubble.show_services = !app.bubble.show_services;
                if app.bubble.show_services {
                    app.bubble.show_history = false;
                }
            }
        });
    });

    // Only make the true unoccupied gap between capsule and action buttons draggable.
    if right_start_x > left_end_x + 8.0 {
        let gap_rect = Rect::from_min_max(
            Pos2::new(left_end_x, header_resp.response.rect.top()),
            Pos2::new(right_start_x, header_resp.response.rect.bottom()),
        );
        if ui
            .interact(
                gap_rect,
                ui.id().with("bubble-header-gap-drag"),
                Sense::drag(),
            )
            .drag_started()
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
    }

    if app.mode != Mode::Bubble || *open_settings || *collapse_to_minimal {
        return;
    }

    // Collapsible Local History & Starred Vocabulary Drawer
    if app.bubble.show_history {
        ui.add_space(8.0);
        draw_history_drawer(app, ctx, ui, p, card_radius, history_filter_id);
    }

    // Collapsible Quick Service Drawer: toggling any chip immediately re-runs
    // translation for active input; `Esc` closes the drawer progressively.
    if app.bubble.show_services {
        ui.add_space(8.0);
        Frame::NONE
            .fill(p.composer)
            .corner_radius(card_radius)
            .stroke(Stroke::new(1.0_f32, p.border))
            .inner_margin(Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                    let order = app.settings.services.order.clone();
                    let mut toggled: Option<String> = None;
                    for name in order {
                        let Some(svc) = app.settings.services.resolve(&name) else {
                            continue;
                        };
                        let active = app.settings.service_enabled(&name);
                        if service_chip(ui, svc, svc.label(&app.settings.services), active, p)
                            .clicked()
                        {
                            toggled = Some(name);
                        }
                    }
                    if let Some(name) = toggled {
                        app.toggle_service_enabled(&name);
                        if !app.bubble.source.trim().is_empty() {
                            let text = app.bubble.source.clone();
                            let source = app.bubble.source_lang.clone();
                            let target = app.bubble.target_lang.clone();
                            app.start_translation(text, source, target);
                        } else {
                            app.bubble.cards.clear();
                        }
                    }
                });
            });
    }

    if let Some(notice) = &app.notice {
        ui.add_space(6.0);
        let s_notice = sz(ui, 12.0);
        let (fg, bg) = if notice.error {
            (p.red, p.red.gamma_multiply(0.14))
        } else {
            (p.green, p.green_soft)
        };
        Frame::NONE
            .fill(bg)
            .corner_radius(8)
            .stroke(Stroke::new(1.0_f32, fg.gamma_multiply(0.35)))
            .inner_margin(Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(&notice.text).size(s_notice).color(fg));
            });
    }

    ui.add_space(8.0);

    // Recessed Input Well
    draw_composer(app, ctx, ui, p, card_radius);

    // Compact Translation Style Bar (temporary per-panel override whenever any
    // prompt-capable engine is enabled, including Bilibili Index and LLMs)
    let has_style_engine = app.settings.services.active().any(|service| {
        matches!(
            service,
            Service::IndexTranslate
                | Service::OpenAI
                | Service::Custom(_)
                | Service::SiliconFlow
                | Service::Zhipu
        )
    });
    if has_style_engine {
        ui.add_space(7.0);
        draw_llm_profile_bar(app, ui, p);
    }
}

fn draw_inline_lang_capsule(app: &mut GlosynApp, ui: &mut Ui, p: &Palette) -> f32 {
    let scale = crate::theme::ui_scale(ui.ctx());
    let s_lang = sz(ui, 12.0);
    let has_results = app.bubble.cards.iter().any(|c| !c.is_suppressed());
    let right_reserve = (if has_results { 206.0 } else { 178.0 }) * scale;
    let max_capsule = (ui.available_width() - right_reserve).max(168.0);
    let src_combo_w = ((max_capsule - 34.0) * 0.54)
        .round()
        .clamp(76.0, (112.0 * scale).round());
    let tgt_combo_w = ((max_capsule - 34.0) * 0.44)
        .round()
        .clamp(66.0, (88.0 * scale).round());

    let resp = Frame::NONE
        .fill(p.pill)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            ui.spacing_mut().button_padding = Vec2::new(5.0, 2.0);
            ui.spacing_mut().interact_size.y = (22.0 * scale).round().max(20.0);
            ui.visuals_mut().widgets.inactive.bg_fill = Color32::TRANSPARENT;
            ui.visuals_mut().widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
            ui.visuals_mut().widgets.inactive.bg_stroke = Stroke::NONE;
            ui.visuals_mut().widgets.hovered.bg_stroke = Stroke::NONE;
            ui.visuals_mut().widgets.active.bg_stroke = Stroke::NONE;
            ui.visuals_mut().widgets.open.bg_stroke = Stroke::NONE;

            let source_label = if app.bubble.source_lang == "auto" {
                if !app.bubble.source.trim().is_empty() && !app.bubble.detected.is_empty() {
                    format!("自动（{}）", languages::short_name(&app.bubble.detected))
                } else {
                    "自动检测".to_owned()
                }
            } else {
                languages::short_name(&app.bubble.source_lang).to_owned()
            };

            egui::ComboBox::from_id_salt("source-language")
                .width(src_combo_w)
                .truncate()
                .selected_text(RichText::new(source_label).size(s_lang).color(p.fg))
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_label(app.bubble.source_lang == "auto", "自动检测")
                        .clicked()
                    {
                        app.bubble.source_lang = "auto".into();
                        if !app.bubble.source.trim().is_empty() {
                            let text = app.bubble.source.clone();
                            let target = app.bubble.target_lang.clone();
                            app.start_translation(text, "auto".into(), target);
                        }
                    }
                    for lang in languages::list() {
                        if ui
                            .selectable_label(
                                app.bubble.source_lang == lang,
                                languages::name(&lang),
                            )
                            .clicked()
                        {
                            app.bubble.source_lang = lang.clone();
                            if !app.bubble.source.trim().is_empty() {
                                let text = app.bubble.source.clone();
                                let target = app.bubble.target_lang.clone();
                                app.start_translation(text, lang, target);
                            }
                        }
                    }
                });

            let detected_canon = languages::canonical(&app.bubble.detected);
            let detected_swappable = app.bubble.source_lang == "auto"
                && !detected_canon.is_empty()
                && languages::list().iter().any(|l| l == detected_canon);
            let can_swap = app.bubble.source_lang != "auto" || detected_swappable;
            let swap_side = (22.0 * scale).round().max(20.0);
            let (swap_rect, swap_resp) =
                ui.allocate_exact_size(Vec2::splat(swap_side), Sense::click());
            if can_swap && swap_resp.hovered() {
                ui.painter()
                    .rect_filled(swap_rect, CornerRadius::same(6), p.hover);
            }
            paint_icon(
                ui.painter(),
                swap_rect.center(),
                Icon::Swap,
                if can_swap { p.accent_text } else { p.clear },
            );
            let swap_tip = if can_swap {
                "交换源语言与目标语言"
            } else {
                "识别出源语言或手动指定源语言后可交换"
            };
            let swap_resp = swap_resp
                .on_hover_text(swap_tip)
                .on_hover_cursor(if can_swap {
                    egui::CursorIcon::PointingHand
                } else {
                    egui::CursorIcon::Default
                });
            if can_swap && swap_resp.clicked() {
                let _ = app.swap_languages();
            }

            let target_label = languages::short_name(&app.bubble.target_lang);
            egui::ComboBox::from_id_salt("target-language")
                .width(tgt_combo_w)
                .truncate()
                .selected_text(RichText::new(target_label).size(s_lang).color(p.fg))
                .show_ui(ui, |ui| {
                    for lang in languages::list() {
                        if ui
                            .selectable_label(
                                app.bubble.target_lang == lang,
                                languages::name(&lang),
                            )
                            .clicked()
                        {
                            app.bubble.target_lang = lang.to_owned();
                            app.bubble.target_lang_manual = true;
                            if !app.bubble.source.trim().is_empty() {
                                let text = app.bubble.source.clone();
                                let source = app.bubble.source_lang.clone();
                                app.start_translation(text, source, lang.to_owned());
                            }
                        }
                    }
                });
        });
    resp.response.rect.right()
}

fn services_toggle_pill(ui: &mut Ui, count: usize, active: bool, p: &Palette) -> egui::Response {
    let scale = crate::theme::ui_scale(ui.ctx());
    let count_str = count.to_string();
    let s_num = sz(ui, 11.5);
    let galley =
        ui.painter()
            .layout_no_wrap(count_str, FontId::new(s_num, FontFamily::Monospace), p.fg);
    let height = (25.0 * scale).round().max(galley.size().y + 8.0);
    let width = (galley.size().x + 31.0).max((44.0 * scale).round());
    let desired = Vec2::new(width, height);
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());
    let fill = if active {
        p.accent_soft
    } else if resp.hovered() {
        p.hover
    } else {
        p.pill
    };
    let stroke = if active { p.accent_border } else { p.border };
    let fg = if active {
        p.accent_text
    } else if resp.hovered() {
        p.fg
    } else {
        p.muted
    };
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(7), fill);
    painter.rect_stroke(
        rect,
        CornerRadius::same(7),
        Stroke::new(1.0_f32, stroke),
        StrokeKind::Inside,
    );
    paint_icon(
        painter,
        Pos2::new(rect.left() + 12.5, rect.center().y),
        Icon::Sliders,
        fg,
    );
    painter.galley(
        Pos2::new(
            rect.left() + 22.0 + (rect.width() - 26.0 - galley.size().x).max(0.0) * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        fg,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text("快速启停并发翻译服务")
}

fn service_chip(
    ui: &mut Ui,
    svc: Service,
    label: &str,
    active: bool,
    p: &Palette,
) -> egui::Response {
    let font = FontId::new(sz(ui, 11.5), FontFamily::Proportional);
    let galley = ui.painter().layout(
        label.to_owned(),
        font,
        if active { p.accent_text } else { p.muted },
        (ui.max_rect().width() - 26.0).floor().max(1.0),
    );
    let height = (galley.size().y + 8.0).max(24.0);
    let size = Vec2::new(galley.size().x + 26.0, height);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let fill = if active {
        p.accent_soft
    } else if resp.hovered() {
        p.hover
    } else {
        p.pill
    };
    let border = if active {
        p.accent_border
    } else if resp.hovered() {
        p.border_strong
    } else {
        p.border
    };
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(7), fill);
    painter.rect_stroke(
        rect,
        CornerRadius::same(7),
        Stroke::new(1.0_f32, border),
        StrokeKind::Inside,
    );
    let dot_color = if active { service_color(svc) } else { p.clear };
    painter.circle_filled(
        Pos2::new(rect.left() + 10.0, rect.center().y),
        3.0,
        dot_color,
    );
    let text_color = if active {
        p.accent_text
    } else if resp.hovered() {
        p.fg
    } else {
        p.muted
    };
    painter.galley(
        Pos2::new(rect.left() + 18.0, rect.center().y - galley.size().y * 0.5),
        galley,
        text_color,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn draw_composer(
    app: &mut GlosynApp,
    ctx: &egui::Context,
    ui: &mut Ui,
    p: &Palette,
    card_radius: u8,
) {
    let composer_id = egui::Id::new("bubble-composer");
    let composer_focused = ui.memory(|m| m.has_focus(composer_id));
    let source_copied =
        check_timed_feedback(ctx, app.bubble.source_copied_at, Duration::from_secs(1));
    let source_copied_full = source_copied && app.bubble.source_copied_style.is_none();
    let scale = crate::theme::ui_scale(ctx);

    Frame::NONE
        .fill(p.composer)
        .corner_radius(card_radius)
        .stroke(Stroke::new(
            if composer_focused { 1.3_f32 } else { 1.0_f32 },
            if composer_focused {
                p.accent_border
            } else {
                p.border
            },
        ))
        .inner_margin(Margin {
            left: 12,
            right: 12,
            top: 10,
            bottom: 8,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let prev_spacing_y = ui.spacing().item_spacing.y;
            ui.spacing_mut().item_spacing.y = 0.0;
            let ctrl_enter_only = app.settings.hotkeys.app.submit_with_ctrl_enter;
            let submit = composer_focused
                && !ui.input(|i| {
                    i.events
                        .iter()
                        .any(|event| matches!(event, egui::Event::Ime(_)))
                })
                && ui.input_mut(|i| {
                    let ctrl_enter = i.consume_key(egui::Modifiers::CTRL, egui::Key::Enter);
                    if ctrl_enter_only {
                        ctrl_enter
                    } else {
                        let enter = i.consume_key(egui::Modifiers::NONE, egui::Key::Enter);
                        enter || ctrl_enter
                    }
                });
            let mut changed = false;
            let s_composer = sz(ui, 15.5);
            egui::ScrollArea::vertical()
                .id_salt("bubble-composer-scroll")
                .max_height(136.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    let edit = TextEdit::multiline(&mut app.bubble.source)
                        .id(composer_id)
                        .frame(false)
                        .desired_rows(2)
                        .desired_width(f32::INFINITY)
                        .hint_text(RichText::new("输入或粘贴要翻译的文字…").color(p.clear))
                        .font(FontId::new(s_composer, FontFamily::Proportional));
                    let response = ui.add(edit);
                    if app.bubble.focus_composer {
                        response.request_focus();
                        app.bubble.focus_composer = false;
                    }
                    changed = response.changed();
                });
            if changed {
                app.on_source_edited();
            }

            let mut click_translate = false;
            let mut click_paste = false;
            let mut click_star = false;
            let has_text = !app.bubble.source.trim().is_empty();
            let is_starred = has_text
                && app
                    .history
                    .is_starred(&app.bubble.source, &app.bubble.target_lang);
            let char_count = app.bubble.source.chars().count();

            ui.add_space(6.0);
            paint_hairline(ui, p);
            ui.add_space(6.0);

            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.y = prev_spacing_y;
                ui.spacing_mut().item_spacing.x = 4.0;
                if has_text {
                    if speaker_button(ui, "source", p, "朗读原文").clicked() {
                        toggle_speak(
                            "source",
                            app.bubble.source.clone(),
                            VoiceAccent::Auto,
                            &app.settings,
                            ctx,
                        );
                    }
                    let copy_icon = if source_copied_full {
                        Icon::Check
                    } else {
                        Icon::Copy
                    };
                    let copy_color = if source_copied_full { p.green } else { p.muted };
                    if icon_button(ui, copy_icon, copy_color, "复制原文").clicked() {
                        ctx.copy_text(app.bubble.source.clone());
                        app.bubble.source_copied_at = Some(Instant::now());
                        app.bubble.source_copied_style = None;
                    }
                    let star_icon = if is_starred {
                        Icon::StarFilled
                    } else {
                        Icon::Star
                    };
                    let star_color = if is_starred { p.amber } else { p.muted };
                    let star_tip = if is_starred {
                        "从生词本移除"
                    } else {
                        "收藏至生词本"
                    };
                    if icon_button(ui, star_icon, star_color, star_tip).clicked() {
                        click_star = true;
                    }

                    let over_limit = char_count > translate::MAX_INPUT_RUNES;
                    let badge_text = if char_count > 300 {
                        format!("{char_count}/{}", translate::MAX_INPUT_RUNES)
                    } else {
                        format!("{char_count} 字符")
                    };
                    mono_pill(
                        ui,
                        &badge_text,
                        if over_limit { p.red } else { p.muted },
                        if over_limit {
                            p.red.gamma_multiply(0.16)
                        } else {
                            p.pill
                        },
                    );
                } else if paste_action_chip(ui, p).clicked() {
                    click_paste = true;
                }

                let s_sub_btn = sz(ui, 11.0);
                let s_clr_btn = sz(ui, 11.5);
                let btn_h = (22.0 * scale).round().max(22.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let highlight_submit = has_text && app.bubble.dirty;
                    let submit_btn = egui::Button::new(
                        RichText::new(if app.viewing_saved_translation() {
                            "↵ 重新翻译"
                        } else {
                            "↵ 翻译"
                        })
                        .size(s_sub_btn)
                        .family(FontFamily::Monospace)
                        .color(if highlight_submit {
                            p.accent_text
                        } else if has_text {
                            p.fg
                        } else {
                            p.clear
                        }),
                    )
                    .fill(if highlight_submit {
                        p.accent_soft
                    } else {
                        p.pill
                    })
                    .stroke(Stroke::new(
                        1.0_f32,
                        if highlight_submit {
                            p.accent_border
                        } else {
                            p.border
                        },
                    ))
                    .corner_radius(6)
                    .min_size(Vec2::new((54.0 * scale).round(), btn_h));
                    let submit_tip = if ctrl_enter_only {
                        "立即翻译 (Ctrl+Enter，Enter 换行)"
                    } else {
                        "立即翻译 (Enter / Ctrl+Enter，Shift+Enter 换行)"
                    };
                    if ui
                        .add_enabled(has_text, submit_btn)
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text(submit_tip)
                        .clicked()
                    {
                        click_translate = true;
                    }

                    if !app.bubble.source.is_empty() {
                        let clear_btn =
                            egui::Button::new(RichText::new("清空").size(s_clr_btn).color(p.muted))
                                .fill(Color32::TRANSPARENT)
                                .stroke(Stroke::NONE)
                                .corner_radius(6)
                                .min_size(Vec2::new((38.0 * scale).round(), btn_h));
                        if ui
                            .add(clear_btn)
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text("清空原文与译文结果")
                            .clicked()
                        {
                            app.clear_bubble();
                        }
                    }
                });
            });

            // Direct Developer Identifier Conversion Strip on source text whenever
            // the user enters or selects a compound code identifier / English phrase,
            // so naming conversion works immediately even when translating into Chinese.
            if !app.settings.copy_formats.is_empty()
                && naming::is_convertible_source(&app.bubble.source)
            {
                ui.add_space(6.0);
                paint_hairline(ui, p);
                ui.add_space(6.0);
                if let Some((style, formatted)) = draw_naming_pills(
                    ui,
                    &app.bubble.source,
                    &app.settings.copy_formats,
                    source_copied,
                    app.bubble.source_copied_style.as_deref(),
                    p,
                ) {
                    ctx.copy_text(formatted);
                    app.bubble.source_copied_at = Some(Instant::now());
                    app.bubble.source_copied_style = Some(style);
                }
            }

            if click_star {
                app.toggle_current_star();
            }
            if click_paste {
                app.paste_and_translate(ctx);
            } else if submit || click_translate {
                let text = app.bubble.source.clone();
                let source = app.bubble.source_lang.clone();
                let target = app.bubble.target_lang.clone();
                if !text.trim().is_empty() {
                    app.start_translation(text, source, target);
                }
            }
        });
}

fn paste_action_chip(ui: &mut Ui, p: &Palette) -> egui::Response {
    let label = "粘贴并翻译";
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        FontId::new(sz(ui, 11.5), FontFamily::Proportional),
        p.muted,
    );
    let height = (galley.size().y + 7.0).max(22.0);
    let size = Vec2::new(galley.size().x + 28.0, height);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let fill = if resp.hovered() { p.hover } else { p.pill };
    let border = if resp.hovered() {
        p.border_strong
    } else {
        p.border
    };
    let fg = if resp.hovered() { p.fg } else { p.muted };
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
        Pos2::new(rect.left() + 11.0, rect.center().y),
        Icon::Paste,
        fg,
    );
    painter.galley(
        Pos2::new(rect.left() + 21.0, rect.center().y - galley.size().y * 0.5),
        galley,
        fg,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text("读取剪贴板文本并立即翻译")
}

fn draw_llm_profile_bar(app: &mut GlosynApp, ui: &mut Ui, p: &Palette) {
    let scale = crate::theme::ui_scale(ui.ctx());
    let current = LlmProfile::from_code(app.active_llm_profile());
    let is_temp = app.bubble.llm_profile_override.is_some();
    let mut picked: Option<LlmProfile> = None;
    let mut reset_default = false;
    let s = sz(ui, 11.0);
    let pill_h = (21.0 * scale).round();
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
        ui.label(RichText::new("翻译风格").size(s).color(p.clear));
        for prof in LlmProfile::all() {
            let active = *prof == current;
            let btn =
                egui::Button::new(RichText::new(prof.short_label()).size(s).color(if active {
                    p.accent_text
                } else {
                    p.muted
                }))
                .fill(if active { p.accent_soft } else { p.pill })
                .stroke(Stroke::new(
                    1.0_f32,
                    if active { p.accent_border } else { p.border },
                ))
                .corner_radius(6)
                .min_size(Vec2::new((36.0 * scale).round(), pill_h));
            if ui
                .add(btn)
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(format!(
                    "临时切换为{}：{}（仅当前面板生效，不改设置默认值）",
                    prof.label(),
                    prof.description()
                ))
                .clicked()
                && !active
            {
                picked = Some(*prof);
            }
        }
        if is_temp {
            let default_lbl = LlmProfile::from_code(&app.settings.llm_profile).short_label();
            let reset_btn =
                egui::Button::new(RichText::new("恢复默认").size(sz(ui, 10.5)).color(p.muted))
                    .fill(Color32::TRANSPARENT)
                    .stroke(Stroke::NONE)
                    .corner_radius(5)
                    .min_size(Vec2::new(0.0, pill_h));
            if ui
                .add(reset_btn)
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(format!("恢复设置中的默认风格（{default_lbl}）"))
                .clicked()
            {
                reset_default = true;
            }
        }
    });
    if reset_default {
        app.reset_temp_llm_profile();
        if !app.bubble.source.trim().is_empty() {
            let text = app.bubble.source.clone();
            let source = app.bubble.source_lang.clone();
            let target = app.bubble.target_lang.clone();
            app.start_translation(text, source, target);
        }
    } else if let Some(next) = picked {
        app.set_temp_llm_profile(next.code());
        if !app.bubble.source.trim().is_empty() {
            let text = app.bubble.source.clone();
            let source = app.bubble.source_lang.clone();
            let target = app.bubble.target_lang.clone();
            app.start_translation(text, source, target);
        }
    }
}

fn draw_history_drawer(
    app: &mut GlosynApp,
    ctx: &egui::Context,
    ui: &mut Ui,
    p: &Palette,
    card_radius: u8,
    filter_id: egui::Id,
) {
    let mut load_entry: Option<HistoryEntry> = None;
    let mut toggle_star_key: Option<(String, String)> = None;
    let mut remove_key: Option<(String, String)> = None;
    let mut do_export = false;
    let mut do_clear = false;

    Frame::NONE
        .fill(p.composer)
        .corner_radius(card_radius)
        .stroke(Stroke::new(1.0_f32, p.border))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let prev_spacing_y = ui.spacing().item_spacing.y;
            ui.spacing_mut().item_spacing.y = 0.0;
            let total_count = app.history.entries.len();
            let starred_count = app.history.starred_count();
            let unstarred = app.history.unstarred_count();
            let s_tab = sz(ui, 11.5);
            let s_act = sz(ui, 11.0);

            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for (only_star, label) in [
                    (false, format!("最近记录 ({total_count})")),
                    (true, format!("★ 生词本 ({starred_count})")),
                ] {
                    let active = app.bubble.history_starred_only == only_star;
                    let btn =
                        egui::Button::new(RichText::new(label).size(s_tab).color(if active {
                            p.accent_text
                        } else {
                            p.muted
                        }))
                        .fill(if active { p.accent_soft } else { p.pill })
                        .stroke(Stroke::new(
                            1.0_f32,
                            if active { p.accent_border } else { p.border },
                        ))
                        .corner_radius(6)
                        .min_size(Vec2::new(0.0, 22.0));
                    if ui
                        .add(btn)
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        app.bubble.history_starred_only = only_star;
                    }
                }

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if app.bubble.history_starred_only {
                        let exp_btn = egui::Button::new(
                            RichText::new("导出 Markdown")
                                .size(s_act)
                                .color(if starred_count > 0 { p.fg } else { p.clear }),
                        )
                        .fill(p.pill)
                        .stroke(Stroke::new(1.0_f32, p.border))
                        .corner_radius(6);
                        if ui
                            .add_enabled(starred_count > 0, exp_btn)
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text(
                                "导出为 vocabulary.md 并复制到剪贴板（适配 Obsidian / Anki）",
                            )
                            .clicked()
                        {
                            do_export = true;
                        }
                    } else {
                        let clr_btn = egui::Button::new(
                            RichText::new("清空未收藏")
                                .size(s_act)
                                .color(if unstarred > 0 { p.muted } else { p.clear }),
                        )
                        .fill(p.pill)
                        .stroke(Stroke::new(1.0_f32, p.border))
                        .corner_radius(6);
                        if ui
                            .add_enabled(unstarred > 0, clr_btn)
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            do_clear = true;
                        }
                    }
                });
            });

            // Instant filter search bar (shown whenever entries exist or query is non-empty)
            if total_count > 0 || !app.bubble.history_query.is_empty() {
                ui.add_space(6.0);
                Frame::NONE
                    .fill(p.card)
                    .corner_radius(7)
                    .stroke(Stroke::new(1.0_f32, p.border))
                    .inner_margin(Margin::symmetric(8, 3))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            let (icon_rect, _) =
                                ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                            paint_icon(ui.painter(), icon_rect.center(), Icon::Search, p.clear);
                            let clear_reserve = if app.bubble.history_query.is_empty() {
                                0.0
                            } else {
                                22.0
                            };
                            ui.add(
                                TextEdit::singleline(&mut app.bubble.history_query)
                                    .id(filter_id)
                                    .frame(false)
                                    .desired_width((ui.available_width() - clear_reserve).max(80.0))
                                    .font(FontId::new(sz(ui, 12.0), FontFamily::Proportional))
                                    .hint_text(
                                        RichText::new("搜索原文或译文关键词…").color(p.clear),
                                    ),
                            );
                            if !app.bubble.history_query.is_empty() {
                                let (x_rect, x_resp) =
                                    ui.allocate_exact_size(Vec2::splat(16.0), Sense::click());
                                paint_icon(
                                    ui.painter(),
                                    x_rect.center(),
                                    Icon::Close,
                                    if x_resp.hovered() { p.fg } else { p.clear },
                                );
                                if x_resp
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .on_hover_text("清除搜索词")
                                    .clicked()
                                {
                                    app.bubble.history_query.clear();
                                }
                            }
                        });
                    });
            }

            ui.add_space(6.0);
            paint_hairline(ui, p);
            ui.add_space(6.0);
            ui.spacing_mut().item_spacing.y = prev_spacing_y;

            let needle = app.bubble.history_query.trim().to_lowercase();
            let filtered: Vec<&HistoryEntry> = app
                .history
                .entries
                .iter()
                .filter(|e| !app.bubble.history_starred_only || e.starred)
                .filter(|e| {
                    needle.is_empty()
                        || e.source.to_lowercase().contains(&needle)
                        || e.translation.to_lowercase().contains(&needle)
                })
                .collect();

            if filtered.is_empty() {
                ui.vertical_centered(|ui| {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(if !needle.is_empty() {
                            "没有匹配的词条或记录"
                        } else if app.bubble.history_starred_only {
                            "生词本为空，点击输入框底部的 ☆ 即可收藏词条"
                        } else {
                            "暂无本地翻译记录"
                        })
                        .size(s_tab)
                        .color(p.clear),
                    );
                    ui.add_space(6.0);
                });
            } else {
                let s_row = sz(ui, 12.0);
                let s_time = sz(ui, 10.5);
                egui::ScrollArea::vertical()
                    .id_salt("bubble-history-scroll")
                    .max_height(168.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        for item in filtered.into_iter().take(80) {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                let star_icon = if item.starred {
                                    Icon::StarFilled
                                } else {
                                    Icon::Star
                                };
                                let star_col = if item.starred { p.amber } else { p.clear };
                                let row_star_tip = if item.starred {
                                    "从生词本移除"
                                } else {
                                    "收藏至生词本"
                                };
                                if icon_button(ui, star_icon, star_col, row_star_tip).clicked() {
                                    toggle_star_key =
                                        Some((item.source.clone(), item.target_lang.clone()));
                                }

                                let time_str = history::format_relative_time(item.timestamp);
                                let reserve_right = 56.0;
                                let row_w = (ui.available_width() - reserve_right).max(60.0);
                                let src_one = item.source.lines().next().unwrap_or("").trim();
                                let dst_one = item.translation.lines().next().unwrap_or("").trim();
                                let summary = format!("{src_one}  →  {dst_one}");
                                let row_btn = ui
                                    .add_sized(
                                        [row_w, 24.0],
                                        egui::Button::new(
                                            RichText::new(summary).size(s_row).color(p.fg),
                                        )
                                        .fill(Color32::TRANSPARENT)
                                        .stroke(Stroke::NONE)
                                        .truncate(),
                                    )
                                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                                if row_btn.clicked() {
                                    load_entry = Some(item.clone());
                                }

                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.spacing_mut().item_spacing.x = 2.0;
                                    let (del_rect, del_resp) =
                                        ui.allocate_exact_size(Vec2::splat(20.0), Sense::click());
                                    if del_resp.hovered() {
                                        ui.painter().rect_filled(
                                            del_rect,
                                            CornerRadius::same(5),
                                            p.hover,
                                        );
                                    }
                                    paint_icon(
                                        ui.painter(),
                                        del_rect.center(),
                                        Icon::Close,
                                        if del_resp.hovered() { p.red } else { p.clear },
                                    );
                                    if del_resp
                                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                                        .on_hover_text("删除此条记录")
                                        .clicked()
                                    {
                                        remove_key =
                                            Some((item.source.clone(), item.target_lang.clone()));
                                    }
                                    ui.label(
                                        RichText::new(time_str)
                                            .size(s_time)
                                            .family(FontFamily::Monospace)
                                            .color(p.clear),
                                    );
                                });
                            });
                        }
                    });
            }
        });

    if let Some((src, tgt)) = toggle_star_key {
        app.edit_history(|h| h.toggle_star(&src, &tgt, None));
    }
    if let Some((src, tgt)) = remove_key {
        app.edit_history(|h| h.remove(&src, &tgt));
    }
    if do_clear {
        app.edit_history(|h| h.clear_unstarred());
    }
    if do_export {
        match app.history.export_starred_markdown() {
            Ok((path, md)) => {
                ctx.copy_text(md);
                app.notify(format!("已导出至 {} 并复制到剪贴板", path.display()), false);
            }
            Err(err) => app.notify(err, true),
        }
    }
    if let Some(entry) = load_entry {
        app.load_history_entry(entry);
    }
}

struct CardAction {
    copy: Option<String>,
    speak: Option<(String, String, VoiceAccent)>,
    lookup: Option<String>,
    retry: bool,
    stop: bool,
    configure: bool,
}

fn format_elapsed(elapsed: Duration) -> String {
    let ms = elapsed.as_millis();
    if ms < 100 {
        format!("{ms}ms")
    } else {
        format!("{:.2}s", elapsed.as_secs_f32())
    }
}

fn needs_configuration_hint(error: &str) -> bool {
    error.contains("未配置")
        || error.contains("凭据")
        || error.contains("凭证")
        || error.contains("密钥")
        || error.contains("权限")
}

#[allow(clippy::too_many_arguments)]
fn draw_card(
    ui: &mut Ui,
    card: &mut CardState,
    visible_idx: usize,
    source_word: &str,
    p: &Palette,
    card_radius: u8,
    settings: &config::Settings,
) -> CardAction {
    let copy_formats = &settings.copy_formats;
    let mut action = CardAction {
        copy: None,
        speak: None,
        lookup: None,
        retry: false,
        stop: false,
        configure: false,
    };
    let copied_recently = check_timed_feedback(ui.ctx(), card.copied_at, Duration::from_secs(1));
    let copied_full_text = copied_recently && card.copied_style.is_none();
    let source_already_shows_same_naming = !copy_formats.is_empty()
        && naming::is_convertible_source(source_word)
        && naming::same_words(source_word, &card.text);
    let show_naming_strip = !card.collapsed
        && !card.streaming
        && card.error.is_none()
        && !source_already_shows_same_naming
        && is_identifier_like(&card.text)
        && !copy_formats.is_empty();

    let outer = Frame::NONE
        .fill(p.card)
        .corner_radius(card_radius)
        .inner_margin(Margin::ZERO)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let prev_spacing_y = ui.spacing().item_spacing.y;
            ui.spacing_mut().item_spacing.y = 0.0;
            let mut toggle_collapse = false;
            let svc_dot = service_color(card.service);

            // Unified Card Interior
            Frame::NONE
                .inner_margin(Margin {
                    left: 13,
                    right: 11,
                    top: 9,
                    bottom: if card.collapsed || show_naming_strip {
                        9
                    } else {
                        11
                    },
                })
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = prev_spacing_y;
                    let mut left_end_x = ui.min_rect().left();
                    let mut right_start_x = ui.min_rect().right();
                    let s_title = sz(ui, 12.5);
                    let s_meta = sz(ui, 11.0);

                    // Single-line compact header with inline actions
                    let header_row = ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if card.streaming {
                            pulsing_dot(ui, svc_dot, 7.0);
                        } else {
                            status_dot(ui, svc_dot, 7.0);
                        }
                        let title = ui
                            .add(
                                egui::Button::new(
                                    RichText::new(card.service.label(&settings.services))
                                        .size(s_title)
                                        .strong()
                                        .color(p.fg),
                                )
                                .frame(false)
                                .truncate(),
                            )
                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                        if title.clicked() {
                            toggle_collapse = true;
                        }
                        if card.streaming {
                            ui.label(
                                RichText::new("流式生成中…")
                                    .size(s_meta)
                                    .color(p.accent_text),
                            );
                        } else if let Some(elapsed) = card.elapsed
                            && card.error.is_none()
                        {
                            ui.label(
                                RichText::new(format_elapsed(elapsed))
                                    .size(s_meta)
                                    .family(FontFamily::Monospace)
                                    .color(p.clear),
                            );
                        }
                        left_end_x = ui.cursor().min.x;

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            let chev = if card.collapsed {
                                Icon::ChevronDown
                            } else {
                                Icon::ChevronUp
                            };
                            if icon_button(ui, chev, p.muted, "折叠/展开").clicked() {
                                toggle_collapse = true;
                            }
                            if card.streaming {
                                if icon_button(ui, Icon::Stop, p.muted, "停止生成").clicked() {
                                    action.stop = true;
                                }
                            } else if !card.text.is_empty() {
                                let copy_icon = if copied_full_text {
                                    Icon::Check
                                } else {
                                    Icon::Copy
                                };
                                let copy_color = if copied_full_text { p.green } else { p.muted };
                                if icon_button(ui, copy_icon, copy_color, "复制译文").clicked()
                                {
                                    card.copied_at = Some(Instant::now());
                                    card.copied_style = None;
                                    action.copy = Some(card.text.clone());
                                }
                                let card_audio_id = format!("card:{}", card.service.name());
                                if speaker_button(ui, &card_audio_id, p, "朗读译文").clicked() {
                                    action.speak =
                                        Some((card_audio_id, card.text.clone(), VoiceAccent::Auto));
                                }
                                if let Some(combo) = settings.hotkeys.numbered_copy(visible_idx + 1)
                                {
                                    ui.add_space(2.0);
                                    mono_pill(ui, &combo, p.muted, p.pill);
                                }
                            }
                            right_start_x = ui.min_rect().left();
                        });
                    });

                    // Click only the true unoccupied middle gap of header to toggle collapse
                    let hr = header_row.response.rect;
                    let mid_left = left_end_x + 4.0;
                    let mid_right = right_start_x - 4.0;
                    if mid_right - mid_left > 12.0 {
                        let mid = Rect::from_min_max(
                            Pos2::new(mid_left, hr.top()),
                            Pos2::new(mid_right, hr.bottom()),
                        );
                        if ui
                            .interact(
                                mid,
                                ui.id().with(("card-hdr", card.service)),
                                Sense::click(),
                            )
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            toggle_collapse = true;
                        }
                    }

                    if toggle_collapse {
                        card.collapsed = !card.collapsed;
                    }

                    if card.collapsed {
                        if let Some(error) = &card.error {
                            ui.add_space(3.0);
                            ui.add(
                                Label::new(RichText::new(error).size(sz(ui, 12.0)).color(p.red))
                                    .truncate(),
                            );
                        } else if !card.text.trim().is_empty() {
                            let one_line = card
                                .text
                                .lines()
                                .map(str::trim)
                                .find(|l| !l.is_empty())
                                .unwrap_or("");
                            if !one_line.is_empty() {
                                ui.add_space(3.0);
                                ui.add(
                                    Label::new(
                                        RichText::new(one_line).size(sz(ui, 12.5)).color(p.muted),
                                    )
                                    .truncate(),
                                );
                            }
                        }
                    } else {
                        ui.add_space(6.0);
                        if card.text.is_empty() && card.streaming {
                            skeleton(ui, p, visible_idx as f32 * 0.75);
                        } else if let Some(entry) = &card.dictionary
                            && !card.streaming
                        {
                            let prefix = format!("card:{}", card.service.name());
                            let dict_act = draw_dictionary_entry(
                                ui,
                                entry,
                                &prefix,
                                false,
                                settings.dict_sense_limit,
                                p,
                            );
                            if let Some((id, accent)) = dict_act.speak {
                                action.speak = Some((id, source_word.to_owned(), accent));
                            }
                            if let Some(word) = dict_act.lookup {
                                action.lookup = Some(word);
                            }
                        } else if !card.text.is_empty() {
                            ui.add(
                                Label::new(
                                    RichText::new(&card.text).size(sz(ui, 15.0)).color(p.fg),
                                )
                                .wrap()
                                .selectable(true),
                            );
                        }

                        if let Some(error) = &card.error {
                            let s_err = sz(ui, 12.0);
                            let s_btn = sz(ui, 11.5);
                            if !card.text.is_empty() {
                                ui.add_space(6.0);
                            }
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                                ui.label(RichText::new(error).size(s_err).color(p.red));
                                if needs_configuration_hint(error) {
                                    let cfg_btn = egui::Button::new(
                                        RichText::new("去配置").size(s_btn).color(p.accent_text),
                                    )
                                    .fill(p.accent_soft)
                                    .stroke(Stroke::new(1.0_f32, p.accent_border))
                                    .corner_radius(6);
                                    if ui
                                        .add(cfg_btn)
                                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                                        .on_hover_text("打开翻译服务设置并填写密钥")
                                        .clicked()
                                    {
                                        action.configure = true;
                                    }
                                }
                                let retry_btn = egui::Button::new(
                                    RichText::new("重试").size(s_btn).color(p.fg),
                                )
                                .fill(p.pill)
                                .stroke(Stroke::new(1.0_f32, p.border_strong))
                                .corner_radius(6);
                                if ui
                                    .add(retry_btn)
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .clicked()
                                {
                                    action.retry = true;
                                }
                            });
                        }
                    }
                });

            // Dedicated Developer Naming Conversion Strip
            if show_naming_strip {
                paint_hairline(ui, p);
                Frame::NONE
                    .fill(p.sidebar)
                    .corner_radius(CornerRadius {
                        nw: 0,
                        ne: 0,
                        sw: card_radius,
                        se: card_radius,
                    })
                    .inner_margin(Margin::symmetric(13, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = prev_spacing_y;
                        if let Some((style, formatted)) = draw_naming_pills(
                            ui,
                            &card.text,
                            copy_formats,
                            copied_recently,
                            card.copied_style.as_deref(),
                            p,
                        ) {
                            action.copy = Some(formatted);
                            card.copied_at = Some(Instant::now());
                            card.copied_style = Some(style);
                        }
                    });
            }
        });

    paint_card_edge(ui, outer.response.rect, p, card_radius);
    action
}

fn mini_tag_button(
    ui: &mut Ui,
    text: &str,
    fg: Color32,
    bg: Color32,
    border: Color32,
) -> egui::Response {
    let font_id = egui::FontId::proportional(sz(ui, 11.0));
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font_id, fg);
    let h = (galley.size().y + 6.0).ceil().max(20.0);
    let w = (galley.size().x + 14.0).ceil();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::click());
    let fill = if resp.hovered() {
        bg.gamma_multiply(1.25)
    } else {
        bg
    };
    ui.painter().rect(
        rect,
        CornerRadius::same(5),
        fill,
        Stroke::new(1.0_f32, border),
        StrokeKind::Inside,
    );
    ui.painter().galley(
        Pos2::new(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        fg,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draw_card_naming_strip_is_full_width_and_flush_with_hairline() {
        let ctx = egui::Context::default();
        crate::theme::install_scaled(&ctx, false, 1.0);
        let p = crate::theme::palette(false);
        let settings = config::Settings::default();
        let mut card = CardState::new(Service::IndexTranslate);
        card.text = "Get user config".into();
        card.finished = true;

        let card_width = 452.0;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(
                Pos2::ZERO,
                Vec2::new(card_width, 600.0),
            )),
            ..Default::default()
        };
        let output = ctx.run(input, |ctx| {
            egui::CentralPanel::default()
                .frame(Frame::NONE)
                .show(ctx, |ui| {
                    ui.set_width(card_width);
                    draw_card(ui, &mut card, 0, "获取用户配置", &p, 8, &settings);
                });
        });

        let sidebar_rect = output.shapes.iter().find_map(|cs| match &cs.shape {
            egui::Shape::Rect(r) if r.fill == p.sidebar => Some(r.rect),
            _ => None,
        });
        let strip = sidebar_rect.expect("naming strip footer should be rendered");
        assert!(
            (strip.width() - card_width).abs() <= 1.0,
            "naming strip width {} should match card width {}",
            strip.width(),
            card_width
        );

        let hairline_y = output
            .shapes
            .iter()
            .filter_map(|cs| match &cs.shape {
                egui::Shape::LineSegment { points, stroke }
                    if stroke.color == p.border && (points[0].y - points[1].y).abs() < 0.1 =>
                {
                    Some(points[0].y)
                }
                _ => None,
            })
            .find(|&y| (strip.top() - y).abs() <= 2.0);
        assert!(
            hairline_y.is_some(),
            "hairline should sit flush against naming strip top ({})",
            strip.top()
        );
    }

    #[test]
    fn draw_card_hides_duplicate_naming_strip_when_matching_source() {
        let ctx = egui::Context::default();
        crate::theme::install_scaled(&ctx, false, 1.0);
        let p = crate::theme::palette(false);
        let settings = config::Settings::default();
        let mut card = CardState::new(Service::IndexTranslate);
        card.text = "Glosyn".into();
        card.finished = true;

        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(452.0, 600.0))),
            ..Default::default()
        };
        let output = ctx.run(input, |ctx| {
            egui::CentralPanel::default()
                .frame(Frame::NONE)
                .show(ctx, |ui| {
                    ui.set_width(452.0);
                    draw_card(ui, &mut card, 0, "Glosyn", &p, 8, &settings);
                });
        });

        let has_sidebar_strip = output
            .shapes
            .iter()
            .any(|cs| matches!(&cs.shape, egui::Shape::Rect(r) if r.fill == p.sidebar));
        assert!(
            !has_sidebar_strip,
            "duplicate naming strip should be suppressed when card matches source identifier"
        );
    }
}
