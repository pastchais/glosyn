//! Unified Preferences & About window ("Quiet Precision" design language).
//!
//! Design & behavioral notes (kept in source comments rather than cluttering UI):
//! - Appearance (`dark_mode`, `ui_scale`): previews live immediately; follows Windows
//!   theme when `None`, or pins Obsidian Ink (dark) / Warm Paper (light).
//! - Default target language (`target_language`): auto-detected inputs translate into
//!   this language, automatically flipping between Simplified Chinese and English when
//!   source matches target.
//! - Minimal floating window (`minimal_translation`, `ocr_minimal`): shows a compact
//!   single-card translation overlay; press `Enter` to expand to Bubble.
//! - Auto-hide (`bubble.auto_hide`): hides unpinned overlays on focus loss (`Ctrl+P` pins).
//! - Fullscreen DND (`fullscreen_dnd`): mutes non-OCR hotkeys and passive triggers while
//!   fullscreen games, presentations, or borderless videos occupy the foreground.
//! - Autostart (`open_at_login`): registers `--hidden` in HKCU Run so Glosyn starts silently
//!   in the system tray on login.
//! - Local storage & dictionary (`StoragePaths`): `data_dir` stores `settings.json`,
//!   `history.json` (ring buffer of 200 unstarred lookups + unlimited starred vocabulary),
//!   and `vocabulary.md`; `dictionary_dir` optionally overrides where external `ecdict.csv(.gz)`
//!   and `custom_dict.csv` / `custom_dict.tsv` / `dictionary.csv` are loaded from.
//!   API secrets remain encrypted in Windows Credential Manager (`keyring`), never in JSON.
//! - Glossary (`glossary`): injected into LLM prompts on demand only when a rule's source
//!   term matches the input text (`source = target` or bare `term` to keep untranslated).
//! - Global hotkeys:
//!   * Panel (`Ctrl+Alt+A`): summons or hides the main Bubble panel while keeping the last
//!     input text intact for continued editing.
//!   * Selection (`Ctrl+Alt+D`): reads current selection via Windows UI Automation first
//!     without touching the clipboard, falling back to Ctrl+C + full clipboard restore.
//!   * OCR (`Ctrl+Alt+S`): freezes the active monitor with a 3.5x pixel magnifier loupe and
//!     recognizes text locally via Windows Media OCR.
//!   * Minimal (`Ctrl+Alt+F`): toggles default minimal floating mode and converts active
//!     Bubble <-> Minimal windows in place.
//! - Lightweight selection triggers:
//!   * Double-Ctrl (`double_ctrl`): state machine filters out long holds, mouse clicks, and
//!     chords like `Ctrl+C`.
//!   * Selection micro-badge (`selection_badge`): non-activating floating icon queried purely
//!     through UI Automation (never touches clipboard).

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use egui::{
    Align, Align2, Color32, CornerRadius, FontFamily, FontId, Frame, Label, Layout, Margin, Pos2,
    Rect, RichText, Sense, Stroke, StrokeKind, TextEdit, Ui, Vec2,
};

use crate::app::{GlosynApp, HotkeyAction, SettingsTab, SettingsUi};
use crate::config;
use crate::languages;
use crate::naming;
use crate::platform;
use crate::theme::{Palette, service_color};
use crate::translate::{LlmProfile, Service};

use super::{
    Icon, check_timed_feedback, icon_button, logo, paint_card_edge, paint_hairline, paint_icon,
    paint_window_frame, paint_window_shell, pulsing_dot, status_badge, status_dot, sz,
    toggle_switch,
};

const ROW_MARGIN_Y: i8 = 10;
const BTN_RADIUS: u8 = 7;

pub fn draw_settings(app: &mut GlosynApp, ctx: &egui::Context) {
    let is_recording = app
        .settings_ui
        .as_ref()
        .is_some_and(|ui| ui.recording.is_some());

    let mut save_clicked = false;
    let mut save_and_close = false;
    let mut request_close = false;
    let mut force_close = false;
    let mut test_request: Option<Service> = None;
    let mut preview_appearance_change: Option<(Option<bool>, f32)> = None;
    let mut clear_history_clicked = false;
    let mut check_update_clicked = false;
    let mut download_update_req: Option<crate::updater::ReleaseInfo> = None;
    let mut apply_update_clicked = false;
    let mut skip_update_tag: Option<String> = None;
    let update_snapshot = app.update_state.clone();
    let has_new_version = update_snapshot.available_info().is_some();
    let history_count = app.history.entries.len();
    let starred_count = app.history.starred_count();
    let unstarred_count = app.history.unstarred_count();

    if !is_recording && !egui::Popup::is_any_open(ctx) {
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::S)) {
            save_clicked = true;
        } else if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            request_close = true;
        }
    }

    let reveal = app.reveal_opacity(ctx);
    let scale = crate::theme::ui_scale(ctx);
    let p = app.palette();
    let radius = app.panel_corner_radius(16);
    let card_radius = app.card_corner_radius(12);
    let screen_rect = ctx.screen_rect();
    paint_window_shell(
        &ctx.layer_painter(egui::LayerId::background()),
        screen_rect,
        &p,
        radius,
        reveal,
    );

    let sidebar_w = (192.0 * scale)
        .round()
        .clamp(176.0, (screen_rect.width() * 0.30).max(180.0));

    // Recessed Navigation Sidebar
    let side_resp = egui::SidePanel::left("settings-sidebar")
        .frame(
            Frame::NONE
                .fill(super::fade(p.sidebar, reveal))
                .corner_radius(CornerRadius {
                    nw: radius,
                    sw: radius,
                    ne: 0,
                    se: 0,
                })
                .inner_margin(Margin::symmetric(14, 16)),
        )
        .exact_width(sidebar_w)
        .show_separator_line(false)
        .show(ctx, |ui| {
            ui.set_opacity(reveal);

            let logo_sz = (26.0 * scale).round().max(24.0);
            let brand_resp = ui.horizontal(|ui| {
                logo(ui, &p, logo_sz);
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.add(
                        Label::new(
                            RichText::new("Glosyn")
                                .size(sz(ui, 14.5))
                                .strong()
                                .color(p.fg),
                        )
                        .truncate(),
                    );
                    ui.add(
                        Label::new(RichText::new("偏好设置").size(sz(ui, 11.0)).color(p.clear))
                            .truncate(),
                    );
                });
            });
            if ui
                .interact(
                    brand_resp.response.rect,
                    ui.id().with("settings-brand-drag"),
                    Sense::drag(),
                )
                .drag_started()
            {
                ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }

            ui.add_space(12.0);

            let Some(state) = app.settings_ui.as_mut() else {
                return;
            };
            let enabled_svc = state.draft.services.enabled.len();
            let total_svc = state.draft.services.order.len();
            let badge = format!("{enabled_svc}/{total_svc}");

            let about_badge = has_new_version.then_some("NEW");
            ui.scope(|ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                for (tab, label, icon, trailing) in [
                    (SettingsTab::General, "通用", Icon::Sliders, None),
                    (
                        SettingsTab::Services,
                        "翻译服务",
                        Icon::Grid,
                        Some(badge.as_str()),
                    ),
                    (SettingsTab::Hotkeys, "快捷键", Icon::Keyboard, None),
                    (SettingsTab::About, "关于", Icon::Info, about_badge),
                ] {
                    let selected = state.tab == tab;
                    if sidebar_nav_item(ui, icon, label, trailing, selected, &p).clicked() {
                        if state.tab != tab {
                            state.recording = None;
                        }
                        state.tab = tab;
                    }
                }
            });

            ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                let s_ver = sz(ui, 11.0);
                ui.horizontal(|ui| {
                    let max_ver_w = (ui.available_width() - 36.0).max(60.0);
                    ui.scope(|ui| {
                        ui.set_max_width(max_ver_w);
                        ui.add(
                            Label::new(
                                RichText::new(format!(
                                    "v{} ({})",
                                    env!("CARGO_PKG_VERSION"),
                                    env!("GLOSYN_GIT_HASH")
                                ))
                                .size(s_ver)
                                .family(FontFamily::Monospace)
                                .color(p.clear),
                            )
                            .truncate(),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new("MIT")
                                .size(s_ver)
                                .family(FontFamily::Monospace)
                                .color(p.clear),
                        );
                    });
                });
                ui.add_space(2.0);
                paint_hairline(ui, &p);
            });
        });

    let divider_inset = if app.dwm_rounded { 0.0 } else { 1.0 };
    let divider_x = side_resp.response.rect.right() - 0.5;
    ctx.layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::new("glosyn-settings-divider"),
    ))
    .line_segment(
        [
            Pos2::new(divider_x, screen_rect.top() + divider_inset),
            Pos2::new(divider_x, screen_rect.bottom() - divider_inset),
        ],
        Stroke::new(1.0_f32, super::fade(p.border, reveal)),
    );

    egui::CentralPanel::default()
        .frame(Frame::NONE.inner_margin(Margin::ZERO))
        .show(ctx, |ui| {
            ui.set_opacity(reveal);
            let prev_spacing_y = ui.spacing().item_spacing.y;
            ui.spacing_mut().item_spacing.y = 0.0;

            Frame::NONE
                .inner_margin(Margin::symmetric(24, 13))
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = prev_spacing_y;
                    let mut close_left = ui.max_rect().right();
                    let row = ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let (title, subtitle) = match app.settings_ui.as_ref().map(|s| s.tab) {
                            Some(SettingsTab::General) => {
                                ("通用", "外观缩放、浮窗行为、离线词库与文本预处理")
                            }
                            Some(SettingsTab::Services) => {
                                ("翻译服务", "勾选并发引擎并拖动排序，靠前者优先用于极简浮窗")
                            }
                            Some(SettingsTab::Hotkeys) => {
                                ("快捷键", "点击键位框录制新组合键，停用时保留已录键位")
                            }
                            Some(SettingsTab::About) => {
                                ("关于", "版本更新、运行环境与开源项目信息")
                            }
                            None => ("设置", ""),
                        };
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.label(RichText::new(title).size(sz(ui, 16.5)).strong().color(p.fg));
                            if !subtitle.is_empty() {
                                ui.add(
                                    Label::new(
                                        RichText::new(subtitle).size(sz(ui, 11.5)).color(p.muted),
                                    )
                                    .truncate(),
                                );
                            }
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let close_resp =
                                icon_button(ui, Icon::Close, p.muted, "关闭设置 (Esc)");
                            close_left = close_resp.rect.left() - 6.0;
                            if close_resp.clicked() {
                                request_close = true;
                            }
                        });
                    });
                    let rr = row.response.rect;
                    let drag_left = rr.left();
                    if close_left > drag_left + 40.0 {
                        let drag_rect = Rect::from_min_max(
                            Pos2::new(drag_left, rr.min.y),
                            Pos2::new(close_left, rr.max.y),
                        );
                        if ui
                            .interact(drag_rect, ui.id().with("settings-drag"), Sense::drag())
                            .drag_started()
                        {
                            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                        }
                    }
                });
            paint_hairline(ui, &p);
            ui.spacing_mut().item_spacing.y = prev_spacing_y;

            let effective = app.effective_hotkeys().cloned().unwrap_or_default();
            let Some(state) = app.settings_ui.as_mut() else {
                return;
            };
            let unsaved = state.has_unsaved_changes();
            if !unsaved {
                state.confirm_discard = false;
            }
            let SettingsUi {
                tab,
                draft,
                storage_draft,
                creds,
                cleared,
                configured,
                expanded,
                scroll_to_service,
                tests,
                error,
                recording,
                saved_at,
                confirm_discard,
                visible_secrets,
                copied_path_at,
                copied_dict_path_at,
                copied_version_at,
                ..
            } = state;

            // Sticky Recessed Footer Bar
            egui::TopBottomPanel::bottom("settings-footer")
                .frame(
                    Frame::NONE
                        .fill(p.sidebar)
                        .corner_radius(CornerRadius {
                            nw: 0,
                            ne: 0,
                            sw: 0,
                            se: radius,
                        })
                        .inner_margin(Margin::ZERO),
                )
                .show_separator_line(false)
                .show_inside(ui, |ui| {
                    let prev_spacing_y = ui.spacing().item_spacing.y;
                    ui.spacing_mut().item_spacing.y = 0.0;
                    paint_hairline(ui, &p);
                    Frame::NONE
                        .inner_margin(Margin::symmetric(24, 11))
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = prev_spacing_y;
                            if let Some(err) = error.as_ref() {
                                ui.add(
                                    Label::new(RichText::new(err).size(sz(ui, 12.0)).color(p.red))
                                        .wrap(),
                                );
                                ui.add_space(6.0);
                            }
                            let btn_h = (29.0 * scale).round().max(28.0);
                            if *confirm_discard && unsaved {
                                let s_prompt = sz(ui, 12.0);
                                let reserve_right = (272.0 * scale).round();
                                ui.horizontal(|ui| {
                                    let left_w = (ui.available_width() - reserve_right).max(100.0);
                                    ui.scope(|ui| {
                                        ui.set_max_width(left_w);
                                        ui.horizontal(|ui| {
                                            status_dot(ui, p.amber, 6.0);
                                            ui.add(
                                                Label::new(
                                                    RichText::new(
                                                        "有未保存的修改，关闭前是否保存？",
                                                    )
                                                    .size(s_prompt)
                                                    .color(p.amber),
                                                )
                                                .truncate(),
                                            );
                                        });
                                    });
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        ui.spacing_mut().item_spacing.x = 8.0;
                                        if primary_button(
                                            ui,
                                            "保存并关闭",
                                            Vec2::new((90.0 * scale).round(), btn_h),
                                            &p,
                                        )
                                        .clicked()
                                        {
                                            save_and_close = true;
                                        }
                                        if danger_button(
                                            ui,
                                            "放弃修改",
                                            Vec2::new((76.0 * scale).round(), btn_h),
                                            &p,
                                        )
                                        .clicked()
                                        {
                                            force_close = true;
                                        }
                                        if secondary_button(
                                            ui,
                                            "继续编辑",
                                            Vec2::new((76.0 * scale).round(), btn_h),
                                            p.fg,
                                            &p,
                                        )
                                        .clicked()
                                        {
                                            *confirm_discard = false;
                                        }
                                    });
                                });
                            } else {
                                let s_stat = sz(ui, 12.0);
                                let reserve_right = (182.0 * scale).round();
                                ui.horizontal(|ui| {
                                    let left_w = (ui.available_width() - reserve_right).max(100.0);
                                    ui.scope(|ui| {
                                        ui.set_max_width(left_w);
                                        ui.horizontal(|ui| {
                                            if check_timed_feedback(
                                                ctx,
                                                *saved_at,
                                                Duration::from_secs(3),
                                            ) {
                                                status_dot(ui, p.green, 6.0);
                                                ui.add(
                                                    Label::new(
                                                        RichText::new("已保存")
                                                            .size(s_stat)
                                                            .color(p.green),
                                                    )
                                                    .truncate(),
                                                );
                                            } else if unsaved {
                                                status_dot(ui, p.amber, 6.0);
                                                ui.add(
                                                    Label::new(
                                                        RichText::new("未保存修改 (Ctrl+S)")
                                                            .size(s_stat)
                                                            .color(p.amber),
                                                    )
                                                    .truncate(),
                                                );
                                            } else if !app.hotkey_errors.is_empty() {
                                                let joined = app.hotkey_errors.join(" / ");
                                                status_dot(ui, p.amber, 6.0);
                                                ui.add(
                                                    Label::new(
                                                        RichText::new(&joined)
                                                            .size(sz(ui, 11.5))
                                                            .color(p.amber),
                                                    )
                                                    .truncate(),
                                                )
                                                .on_hover_text(joined);
                                            } else {
                                                status_dot(ui, p.green, 6.0);
                                                ui.add(
                                                    Label::new(
                                                        RichText::new("已同步")
                                                            .size(s_stat)
                                                            .color(p.muted),
                                                    )
                                                    .truncate(),
                                                );
                                            }
                                        });
                                    });

                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        ui.spacing_mut().item_spacing.x = 8.0;
                                        if primary_button(
                                            ui,
                                            "保存设置",
                                            Vec2::new((88.0 * scale).round(), btn_h),
                                            &p,
                                        )
                                        .on_hover_text("保存所有修改并立即生效 (Ctrl+S)")
                                        .clicked()
                                        {
                                            save_clicked = true;
                                        }

                                        let close_label = if unsaved { "取消" } else { "关闭" };
                                        if secondary_button(
                                            ui,
                                            close_label,
                                            Vec2::new((66.0 * scale).round(), btn_h),
                                            p.fg,
                                            &p,
                                        )
                                        .clicked()
                                        {
                                            request_close = true;
                                        }
                                    });
                                });
                            }
                        });
                });

            // Main Scrollable Tab Body
            egui::CentralPanel::default()
                .frame(Frame::NONE.inner_margin(Margin::symmetric(24, 16)))
                .show_inside(ui, |ui| {
                    let max_body_w = (720.0 * scale).round();
                    egui::ScrollArea::vertical()
                        .id_salt(("settings-scroll", *tab as u8))
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let avail_w = ui.available_width();
                            let side_pad = ((avail_w - max_body_w) * 0.5).max(0.0).floor() as i8;
                            Frame::NONE
                                .inner_margin(Margin::symmetric(side_pad, 0))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    match tab {
                                        SettingsTab::General => {
                                            if general_tab(
                                                ui,
                                                ctx,
                                                draft,
                                                storage_draft,
                                                copied_path_at,
                                                copied_dict_path_at,
                                                history_count,
                                                starred_count,
                                                unstarred_count,
                                                &mut clear_history_clicked,
                                                error,
                                                card_radius,
                                                &p,
                                            ) {
                                                preview_appearance_change =
                                                    Some((draft.dark_mode, draft.ui_scale));
                                            }
                                        }
                                        SettingsTab::Services => services_tab(
                                            ui,
                                            draft,
                                            creds,
                                            cleared,
                                            configured,
                                            expanded,
                                            scroll_to_service,
                                            tests,
                                            visible_secrets,
                                            card_radius,
                                            &p,
                                            &mut test_request,
                                        ),
                                        SettingsTab::Hotkeys => hotkeys_tab(
                                            ui,
                                            draft,
                                            card_radius,
                                            &p,
                                            recording,
                                            &effective,
                                        ),
                                        SettingsTab::About => about_tab(
                                            ui,
                                            ctx,
                                            draft,
                                            &update_snapshot,
                                            &mut check_update_clicked,
                                            &mut download_update_req,
                                            &mut apply_update_clicked,
                                            &mut skip_update_tag,
                                            copied_version_at,
                                            card_radius,
                                            &p,
                                        ),
                                    }
                                });
                        });
                });
        });

    paint_window_frame(ctx, screen_rect, &p, radius, reveal, app.dwm_rounded);

    if check_update_clicked {
        app.check_updates(true);
    }
    if let Some(info) = download_update_req {
        app.start_update_download(info, true);
    }
    if apply_update_clicked {
        app.apply_ready_update(ctx, false);
    }
    if let Some(tag) = skip_update_tag {
        app.skip_update_version(&tag);
    }
    if clear_history_clicked && app.edit_history(|h| h.clear_unstarred()).is_some() {
        app.notify("已清空未收藏的本地翻译记录".into(), false);
    }
    if let Some((dark_opt, ui_scale)) = preview_appearance_change {
        app.preview_appearance(ctx, dark_opt, ui_scale);
    }
    if let Some(service) = test_request {
        app.test_service(service);
    }
    if save_and_close {
        app.save_settings(ctx);
        let had_error = app
            .settings_ui
            .as_ref()
            .is_some_and(|ui| ui.error.is_some());
        if !had_error {
            app.close_settings(ctx);
        }
    } else if save_clicked {
        app.save_settings(ctx);
    } else if force_close {
        app.close_settings(ctx);
    } else if request_close {
        let should_prompt = app
            .settings_ui
            .as_ref()
            .is_some_and(|ui| ui.has_unsaved_changes() && !ui.confirm_discard);
        if should_prompt {
            if let Some(ui) = &mut app.settings_ui {
                ui.confirm_discard = true;
            }
        } else {
            app.close_settings(ctx);
        }
    }
}

fn sidebar_nav_item(
    ui: &mut Ui,
    icon: Icon,
    label: &str,
    badge: Option<&str>,
    selected: bool,
    p: &Palette,
) -> egui::Response {
    let scale = crate::theme::ui_scale(ui.ctx());
    let row_h = (34.0 * scale).round().max(32.0);
    let row_w = ui.available_width().max(120.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(row_w, row_h), Sense::click());
    let fill = if selected {
        p.accent_soft
    } else if resp.hovered() {
        p.pill
    } else {
        Color32::TRANSPARENT
    };
    let fg = if selected {
        p.accent_text
    } else if resp.hovered() {
        p.fg
    } else {
        p.muted
    };
    let painter = ui.painter();
    if fill != Color32::TRANSPARENT {
        painter.rect_filled(rect, CornerRadius::same(9), fill);
    }
    if selected {
        let bar = Rect::from_min_size(
            Pos2::new(rect.left() + 2.0, rect.top() + 8.0),
            Vec2::new(3.0, rect.height() - 16.0),
        );
        painter.rect_filled(bar, CornerRadius::same(2), p.accent);
    }
    paint_icon(
        painter,
        Pos2::new(rect.left() + 18.0, rect.center().y),
        icon,
        fg,
    );
    painter.text(
        Pos2::new(rect.left() + 34.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        FontId::new(sz(ui, 13.5), FontFamily::Proportional),
        fg,
    );
    if let Some(badge) = badge {
        let is_new = badge == "NEW";
        let b_fg = if is_new { p.green } else { p.muted };
        let b_bg = if is_new { p.green_soft } else { p.pill };
        let galley = painter.layout_no_wrap(
            badge.to_owned(),
            FontId::new(sz(ui, 10.5), FontFamily::Monospace),
            b_fg,
        );
        let bsize = galley.size() + Vec2::new(10.0, 4.0);
        let brect = Rect::from_min_size(
            Pos2::new(
                rect.right() - bsize.x - 8.0,
                rect.center().y - bsize.y * 0.5,
            ),
            bsize,
        );
        painter.rect_filled(brect, CornerRadius::same(5), b_bg);
        painter.galley(brect.min + Vec2::new(5.0, 2.0), galley, b_fg);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn section_title(ui: &mut Ui, text: &str, p: &Palette) {
    ui.label(
        RichText::new(text)
            .size(sz(ui, 11.5))
            .strong()
            .color(p.muted),
    );
}

fn setting_group(ui: &mut Ui, card_radius: u8, p: &Palette, add_contents: impl FnOnce(&mut Ui)) {
    let resp = Frame::NONE
        .fill(p.card)
        .corner_radius(card_radius)
        .inner_margin(Margin::symmetric(16, 4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 0.0;
            add_contents(ui);
        });
    paint_card_edge(ui, resp.response.rect, p, card_radius);
}

fn primary_button(ui: &mut Ui, label: &str, min_size: Vec2, p: &Palette) -> egui::Response {
    let btn = egui::Button::new(
        RichText::new(label)
            .size(sz(ui, 12.5))
            .color(Color32::WHITE),
    )
    .fill(p.accent)
    .stroke(Stroke::NONE)
    .corner_radius(BTN_RADIUS)
    .min_size(min_size);
    ui.add(btn).on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn secondary_button(
    ui: &mut Ui,
    label: &str,
    min_size: Vec2,
    fg: Color32,
    p: &Palette,
) -> egui::Response {
    let btn = egui::Button::new(RichText::new(label).size(sz(ui, 12.0)).color(fg))
        .fill(p.pill)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(BTN_RADIUS)
        .min_size(min_size);
    ui.add(btn).on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn compact_action_button(
    ui: &mut Ui,
    label: &str,
    fg: Color32,
    fill: Color32,
    p: &Palette,
) -> egui::Response {
    let scale = crate::theme::ui_scale(ui.ctx());
    let stroke_col = if fill == p.accent_soft {
        p.accent_border
    } else if fill == p.green_soft {
        p.green.gamma_multiply(0.45)
    } else if fg == p.red {
        p.red.gamma_multiply(0.38)
    } else {
        p.border
    };
    let btn = egui::Button::new(RichText::new(label).size(sz(ui, 11.5)).color(fg))
        .fill(fill)
        .stroke(Stroke::new(1.0_f32, stroke_col))
        .corner_radius(BTN_RADIUS)
        .min_size(Vec2::new(0.0, (25.0 * scale).round().max(24.0)));
    ui.add(btn).on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn danger_button(ui: &mut Ui, label: &str, min_size: Vec2, p: &Palette) -> egui::Response {
    let btn = egui::Button::new(RichText::new(label).size(sz(ui, 12.0)).color(p.red))
        .fill(p.red.gamma_multiply(0.14))
        .stroke(Stroke::new(1.0_f32, p.red.gamma_multiply(0.45)))
        .corner_radius(BTN_RADIUS)
        .min_size(min_size);
    ui.add(btn).on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn styled_singleline(
    ui: &mut Ui,
    value: &mut String,
    desired_width: f32,
    hint: &str,
    password: bool,
    p: &Palette,
) -> egui::Response {
    ui.scope(|ui| {
        ui.visuals_mut().widgets.inactive.bg_fill = p.composer;
        ui.visuals_mut().widgets.inactive.weak_bg_fill = p.composer;
        ui.visuals_mut().widgets.inactive.bg_stroke = Stroke::new(1.0_f32, p.border);
        ui.visuals_mut().widgets.hovered.bg_fill = p.composer;
        ui.visuals_mut().widgets.hovered.bg_stroke = Stroke::new(1.0_f32, p.border_strong);
        ui.visuals_mut().widgets.active.bg_fill = p.composer;
        ui.visuals_mut().widgets.active.bg_stroke = Stroke::new(1.2_f32, p.accent_border);
        ui.add(
            TextEdit::singleline(value)
                .password(password)
                .margin(Margin::symmetric(9, 6))
                .desired_width(desired_width)
                .font(FontId::new(sz(ui, 12.0), FontFamily::Monospace))
                .hint_text(RichText::new(hint).color(p.clear)),
        )
    })
    .inner
}

fn styled_multiline(
    ui: &mut Ui,
    value: &mut String,
    rows: usize,
    hint: &str,
    p: &Palette,
) -> egui::Response {
    ui.scope(|ui| {
        ui.visuals_mut().widgets.inactive.bg_fill = p.composer;
        ui.visuals_mut().widgets.inactive.weak_bg_fill = p.composer;
        ui.visuals_mut().widgets.inactive.bg_stroke = Stroke::new(1.0_f32, p.border);
        ui.visuals_mut().widgets.hovered.bg_fill = p.composer;
        ui.visuals_mut().widgets.hovered.bg_stroke = Stroke::new(1.0_f32, p.border_strong);
        ui.visuals_mut().widgets.active.bg_fill = p.composer;
        ui.visuals_mut().widgets.active.bg_stroke = Stroke::new(1.2_f32, p.accent_border);
        ui.add(
            TextEdit::multiline(value)
                .desired_rows(rows)
                .margin(Margin::symmetric(10, 7))
                .desired_width(f32::INFINITY)
                .font(FontId::new(sz(ui, 12.0), FontFamily::Monospace))
                .hint_text(RichText::new(hint).color(p.clear)),
        )
    })
    .inner
}

/// Adaptive two-column setting row: vertically centers the left label against
/// taller right-hand controls while wrapping cleanly on narrow widths.
fn control_row(
    ui: &mut Ui,
    title: &str,
    right_reserve: f32,
    p: &Palette,
    add_right: impl FnOnce(&mut Ui),
) {
    let scale = crate::theme::ui_scale(ui.ctx());
    let s_title = sz(ui, 13.5);
    let min_row_h = (28.0 * scale).round();
    Frame::NONE
        .inner_margin(Margin::symmetric(0, ROW_MARGIN_Y))
        .show(ui, |ui| {
            let avail_w = ui.available_width();
            let left_max = (avail_w - right_reserve - 12.0).max(80.0);
            ui.horizontal(|ui| {
                ui.set_min_height(min_row_h);
                ui.allocate_ui_with_layout(
                    Vec2::new(left_max, min_row_h),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.add(Label::new(RichText::new(title).size(s_title).color(p.fg)).wrap());
                    },
                );
                ui.with_layout(Layout::right_to_left(Align::Center), add_right);
            });
        });
}

fn toggle_row(ui: &mut Ui, title: &str, value: &mut bool, p: &Palette) -> bool {
    let mut changed = false;
    let mut toggle_left = ui.max_rect().right();
    let scale = crate::theme::ui_scale(ui.ctx());
    let s_title = sz(ui, 13.5);
    let min_row_h = (24.0 * scale).round();
    let row = Frame::NONE
        .inner_margin(Margin::symmetric(0, ROW_MARGIN_Y))
        .show(ui, |ui| {
            let left_max = (ui.available_width() - 52.0 * scale).max(80.0);
            ui.horizontal(|ui| {
                ui.set_min_height(min_row_h);
                ui.allocate_ui_with_layout(
                    Vec2::new(left_max, min_row_h),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.add(Label::new(RichText::new(title).size(s_title).color(p.fg)).wrap());
                    },
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let sw = toggle_switch(ui, value, p);
                    toggle_left = sw.rect.left() - 6.0;
                    if sw.changed() {
                        changed = true;
                    }
                });
            });
        });
    let rr = row.response.rect;
    if toggle_left > rr.left() + 20.0 {
        let label_hit = Rect::from_min_max(rr.min, Pos2::new(toggle_left, rr.max.y));
        let hit_resp = ui
            .interact(
                label_hit,
                ui.id().with(("toggle-row", title)),
                Sense::click(),
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        if hit_resp.hovered() {
            ui.painter().rect_filled(
                rr.expand2(Vec2::new(8.0, -2.0)),
                CornerRadius::same(6),
                p.control.gamma_multiply(0.75),
            );
        }
        if hit_resp.clicked() {
            *value = !*value;
            changed = true;
        }
    }
    changed
}

fn segmented_theme_picker(ui: &mut Ui, value: &mut Option<bool>, p: &Palette) -> bool {
    let mut changed = false;
    let scale = crate::theme::ui_scale(ui.ctx());
    let s_lbl = sz(ui, 12.0);
    let item_h = (24.0 * scale).round().max(23.0);
    Frame::NONE
        .fill(p.composer)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(8)
        .inner_margin(Margin::same(3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for (opt, label) in [
                    (None, "跟随系统"),
                    (Some(false), "浅色"),
                    (Some(true), "深色"),
                ] {
                    let active = *value == opt;
                    let btn =
                        egui::Button::new(RichText::new(label).size(s_lbl).color(if active {
                            p.fg
                        } else {
                            p.muted
                        }))
                        .fill(if active { p.card } else { Color32::TRANSPARENT })
                        .stroke(if active {
                            Stroke::new(1.0_f32, p.border_strong)
                        } else {
                            Stroke::NONE
                        })
                        .corner_radius(6)
                        .min_size(Vec2::new((52.0 * scale).round(), item_h));
                    if ui
                        .add(btn)
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                        && *value != opt
                    {
                        *value = opt;
                        changed = true;
                    }
                }
            });
        });
    changed
}

fn segmented_scale_picker(ui: &mut Ui, value: &mut f32, p: &Palette) -> bool {
    let mut changed = false;
    let scale = crate::theme::ui_scale(ui.ctx());
    let s_lbl = sz(ui, 11.5);
    let item_h = (24.0 * scale).round().max(23.0);
    Frame::NONE
        .fill(p.composer)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(8)
        .inner_margin(Margin::same(3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for (target_scale, label) in [
                    (0.92_f32, "90%"),
                    (1.0_f32, "100%"),
                    (1.10_f32, "110%"),
                    (1.22_f32, "125%"),
                ] {
                    let active = (*value - target_scale).abs() < 0.04;
                    let btn = egui::Button::new(
                        RichText::new(label)
                            .size(s_lbl)
                            .family(FontFamily::Monospace)
                            .color(if active { p.fg } else { p.muted }),
                    )
                    .fill(if active { p.card } else { Color32::TRANSPARENT })
                    .stroke(if active {
                        Stroke::new(1.0_f32, p.border_strong)
                    } else {
                        Stroke::NONE
                    })
                    .corner_radius(6)
                    .min_size(Vec2::new((42.0 * scale).round(), item_h));
                    if ui
                        .add(btn)
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                        && !active
                    {
                        *value = target_scale;
                        changed = true;
                    }
                }
            });
        });
    changed
}

fn segmented_sense_limit_picker(ui: &mut Ui, value: &mut usize, p: &Palette) {
    let scale = crate::theme::ui_scale(ui.ctx());
    let s_lbl = sz(ui, 11.5);
    let item_h = (24.0 * scale).round().max(23.0);
    Frame::NONE
        .fill(p.composer)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(8)
        .inner_margin(Margin::same(3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for (limit, label, min_w) in [
                    (1usize, "1", 26.0),
                    (2, "2", 26.0),
                    (3, "3", 26.0),
                    (4, "4", 26.0),
                    (5, "5", 26.0),
                    (0, "全部", 38.0),
                ] {
                    let active = *value == limit;
                    let text = if limit == 0 {
                        RichText::new(label)
                            .size(s_lbl)
                            .color(if active { p.fg } else { p.muted })
                    } else {
                        RichText::new(label)
                            .size(s_lbl)
                            .family(FontFamily::Monospace)
                            .color(if active { p.fg } else { p.muted })
                    };
                    let btn = egui::Button::new(text)
                        .fill(if active { p.card } else { Color32::TRANSPARENT })
                        .stroke(if active {
                            Stroke::new(1.0_f32, p.border_strong)
                        } else {
                            Stroke::NONE
                        })
                        .corner_radius(6)
                        .min_size(Vec2::new((min_w * scale).round(), item_h));
                    if ui
                        .add(btn)
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text(if limit == 0 {
                            "默认展开全部词典释义"
                        } else {
                            "单个词性默认展示的释义条数，超出部分可点击展开全部"
                        })
                        .clicked()
                    {
                        *value = limit;
                    }
                }
            });
        });
}

#[allow(clippy::too_many_arguments)]
fn general_tab(
    ui: &mut Ui,
    ctx: &egui::Context,
    draft: &mut config::Settings,
    storage_draft: &mut config::StoragePaths,
    copied_path_at: &mut Option<Instant>,
    copied_dict_path_at: &mut Option<Instant>,
    history_count: usize,
    starred_count: usize,
    unstarred_count: usize,
    clear_history_clicked: &mut bool,
    error: &mut Option<String>,
    card_radius: u8,
    p: &Palette,
) -> bool {
    let mut appearance_changed = false;
    let scale = crate::theme::ui_scale(ctx);
    let combo_w = (156.0 * scale).round();
    let s_title = sz(ui, 13.5);
    let s_combo = sz(ui, 12.5);

    section_title(ui, "界面外观", p);
    setting_group(ui, card_radius, p, |ui| {
        control_row(ui, "外观主题", (196.0 * scale).round(), p, |ui| {
            if segmented_theme_picker(ui, &mut draft.dark_mode, p) {
                appearance_changed = true;
            }
        });
        paint_hairline(ui, p);
        control_row(ui, "界面字号缩放", (202.0 * scale).round(), p, |ui| {
            if segmented_scale_picker(ui, &mut draft.ui_scale, p) {
                appearance_changed = true;
            }
        });
    });

    ui.add_space(16.0);
    section_title(ui, "翻译与浮窗", p);
    setting_group(ui, card_radius, p, |ui| {
        control_row(ui, "默认目标语言", combo_w + 14.0, p, |ui| {
            egui::ComboBox::from_id_salt("settings-target-language")
                .width(combo_w)
                .truncate()
                .selected_text(
                    RichText::new(languages::name(&draft.target_language))
                        .size(s_combo)
                        .color(p.fg),
                )
                .show_ui(ui, |ui| {
                    for lang in languages::list() {
                        ui.selectable_value(
                            &mut draft.target_language,
                            lang.to_owned(),
                            languages::name(&lang),
                        );
                    }
                });
        });

        paint_hairline(ui, p);
        control_row(
            ui,
            "词典默认显示义项数",
            (206.0 * scale).round(),
            p,
            |ui| {
                segmented_sense_limit_picker(ui, &mut draft.dict_sense_limit, p);
            },
        );
        paint_hairline(ui, p);
        toggle_row(ui, "有道在线发音", &mut draft.online_pronunciation, p);

        paint_hairline(ui, p);
        let mut selection_minimal = draft.minimal_translation;
        if toggle_row(ui, "划词翻译默认使用极简浮窗", &mut selection_minimal, p) {
            draft.minimal_translation = selection_minimal;
        }

        paint_hairline(ui, p);
        let mut screenshot_minimal = draft.screenshot_minimal();
        if toggle_row(ui, "截图翻译默认使用极简浮窗", &mut screenshot_minimal, p) {
            draft.ocr_minimal = Some(screenshot_minimal);
        }

        paint_hairline(ui, p);
        toggle_row(ui, "失焦后自动收起浮窗", &mut draft.bubble.auto_hide, p);

        paint_hairline(ui, p);
        toggle_row(ui, "全屏勿扰模式", &mut draft.fullscreen_dnd, p);

        paint_hairline(ui, p);
        toggle_row(ui, "开机自动启动", &mut draft.open_at_login, p);
    });

    ui.add_space(16.0);
    section_title(ui, "本地存储与词库", p);
    setting_group(ui, card_radius, p, |ui| {
        // Row 1: Local history & starred vocabulary ring buffer
        Frame::NONE
            .inner_margin(Margin::symmetric(0, ROW_MARGIN_Y))
            .show(ui, |ui| {
                let right_w = if history_count > 0 {
                    (138.0 * scale).round()
                } else {
                    (48.0 * scale).round()
                };
                let left_max = (ui.available_width() - right_w - 12.0).max(80.0);
                ui.horizontal(|ui| {
                    ui.scope(|ui| {
                        ui.set_max_width(left_max);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            ui.label(RichText::new("保存本地查询历史").size(s_title).color(p.fg));
                            status_badge(
                                ui,
                                &format!("记录 {history_count} / 生词 {starred_count}"),
                                p.muted,
                                p.pill,
                            );
                        });
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        toggle_switch(ui, &mut draft.history_enabled, p);
                        if history_count > 0 {
                            let resp = compact_action_button(
                                ui,
                                "清空未收藏",
                                if unstarred_count > 0 {
                                    p.muted
                                } else {
                                    p.clear
                                },
                                p.pill,
                                p,
                            );
                            if unstarred_count > 0
                                && resp
                                    .on_hover_text("仅清理未加星标的普通历史记录，生词本不受影响")
                                    .clicked()
                            {
                                *clear_history_clicked = true;
                            }
                        }
                    });
                });
            });

        paint_hairline(ui, p);

        // Row 2: Custom local configuration & data directory (`settings.json`, `history.json`, `vocabulary.md`)
        let norm_storage = storage_draft.normalized();
        let data_customized = !norm_storage.data_dir.is_empty();
        let cur_data_dir = norm_storage.effective_data_dir();
        let data_dir_str = cur_data_dir.display().to_string();
        Frame::NONE
            .inner_margin(Margin::symmetric(0, ROW_MARGIN_Y))
            .show(ui, |ui| {
                let btn_reserve = if data_customized {
                    (236.0 * scale).round()
                } else {
                    (178.0 * scale).round()
                };
                let left_max = (ui.available_width() - btn_reserve - 12.0).max(90.0);
                ui.horizontal(|ui| {
                    ui.scope(|ui| {
                        ui.set_max_width(left_max);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.label(RichText::new("本地配置目录").size(s_title).color(p.fg));
                            ui.add(
                                Label::new(
                                    RichText::new(&data_dir_str)
                                        .size(sz(ui, 11.0))
                                        .family(FontFamily::Monospace)
                                        .color(p.muted),
                                )
                                .truncate(),
                            )
                            .on_hover_text(&data_dir_str);
                        });
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if compact_action_button(ui, "更改…", p.fg, p.pill, p)
                            .on_hover_text("选择自定义配置与历史数据目录")
                            .clicked()
                            && let Some(picked) = platform::pick_folder(
                                platform::main_window(),
                                Some(&cur_data_dir),
                                "选择本地配置与数据目录",
                            )
                        {
                            match config::load_from(&picked.join("settings.json")) {
                                Ok(existing) => {
                                    storage_draft.data_dir = picked.to_string_lossy().to_string();
                                    if let Some(settings) = existing {
                                        *draft = settings;
                                        appearance_changed = true;
                                    }
                                    *error = None;
                                }
                                Err(err) => *error = Some(err),
                            }
                        }
                        if compact_action_button(ui, "打开", p.fg, p.pill, p).clicked() {
                            platform::open_dir(&cur_data_dir);
                        }
                        let copied =
                            check_timed_feedback(ctx, *copied_path_at, Duration::from_millis(1400));
                        if compact_action_button(
                            ui,
                            if copied { "已复制" } else { "复制" },
                            if copied { p.green } else { p.muted },
                            if copied { p.green_soft } else { p.pill },
                            p,
                        )
                        .clicked()
                        {
                            ctx.copy_text(data_dir_str.clone());
                            *copied_path_at = Some(Instant::now());
                        }
                        if data_customized
                            && compact_action_button(ui, "默认", p.muted, p.pill, p)
                                .on_hover_text("恢复至默认 %APPDATA%\\glosyn 目录")
                                .clicked()
                        {
                            storage_draft.data_dir.clear();
                        }
                    });
                });
            });

        paint_hairline(ui, p);

        // Row 3: Custom local dictionary directory (`ecdict.csv.gz` / `ecdict.csv` / `custom_dict.csv`)
        let norm_storage = storage_draft.normalized();
        let dict_customized = !norm_storage.dictionary_dir.is_empty();
        let cur_dict_dir = norm_storage.effective_dictionary_dir();
        let dict_dir_str = cur_dict_dir.display().to_string();
        Frame::NONE
            .inner_margin(Margin::symmetric(0, ROW_MARGIN_Y))
            .show(ui, |ui| {
                let btn_reserve = if dict_customized {
                    (246.0 * scale).round()
                } else {
                    (132.0 * scale).round()
                };
                let left_max = (ui.available_width() - btn_reserve - 12.0).max(90.0);
                ui.horizontal(|ui| {
                    ui.scope(|ui| {
                        ui.set_max_width(left_max);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.label(RichText::new("本地词库目录").size(s_title).color(p.fg));
                            if dict_customized {
                                ui.add(
                                    Label::new(
                                        RichText::new(&dict_dir_str)
                                            .size(sz(ui, 11.0))
                                            .family(FontFamily::Monospace)
                                            .color(p.muted),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(&dict_dir_str);
                            } else {
                                ui.add(
                                    Label::new(
                                        RichText::new("跟随配置目录")
                                            .size(sz(ui, 11.5))
                                            .color(p.muted),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(&dict_dir_str);
                            }
                        });
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if compact_action_button(ui, "更改…", p.fg, p.pill, p)
                            .on_hover_text(
                                "选择存放外置词库 (ecdict.csv.gz / custom_dict.csv) 的目录",
                            )
                            .clicked()
                            && let Some(picked) = platform::pick_folder(
                                platform::main_window(),
                                Some(&cur_dict_dir),
                                "选择本地词库目录",
                            )
                        {
                            storage_draft.dictionary_dir = picked.to_string_lossy().to_string();
                        }
                        if compact_action_button(ui, "打开", p.fg, p.pill, p).clicked() {
                            platform::open_dir(&cur_dict_dir);
                        }
                        if dict_customized {
                            let copied_dict = check_timed_feedback(
                                ctx,
                                *copied_dict_path_at,
                                Duration::from_millis(1400),
                            );
                            if compact_action_button(
                                ui,
                                if copied_dict { "已复制" } else { "复制" },
                                if copied_dict { p.green } else { p.muted },
                                if copied_dict { p.green_soft } else { p.pill },
                                p,
                            )
                            .clicked()
                            {
                                ctx.copy_text(dict_dir_str.clone());
                                *copied_dict_path_at = Some(Instant::now());
                            }
                            if compact_action_button(ui, "跟随配置", p.muted, p.pill, p).clicked()
                            {
                                storage_draft.dictionary_dir.clear();
                            }
                        }
                    });
                });
            });
    });

    ui.add_space(16.0);
    section_title(ui, "文本预处理", p);
    setting_group(ui, card_radius, p, |ui| {
        toggle_row(
            ui,
            "自动拆分代码标识符",
            &mut draft.identifier.auto_split,
            p,
        );
        paint_hairline(ui, p);
        toggle_row(
            ui,
            "清理 Markdown 语法标记",
            &mut draft.identifier.strip_markdown,
            p,
        );
        paint_hairline(ui, p);
        toggle_row(
            ui,
            "剥离代码注释符号",
            &mut draft.identifier.strip_code_comments,
            p,
        );
        paint_hairline(ui, p);
        toggle_row(
            ui,
            "合并多余断行",
            &mut draft.identifier.flatten_newlines,
            p,
        );
    });

    ui.add_space(12.0);
    section_title(ui, "翻译风格与术语表", p);
    setting_group(ui, card_radius, p, |ui| {
        control_row(ui, "默认翻译风格", combo_w + 14.0, p, |ui| {
            let current = LlmProfile::from_code(&draft.llm_profile);
            egui::ComboBox::from_id_salt("settings-llm-profile")
                .width(combo_w)
                .truncate()
                .selected_text(RichText::new(current.label()).size(s_combo).color(p.fg))
                .show_ui(ui, |ui| {
                    for prof in LlmProfile::all() {
                        ui.selectable_value(
                            &mut draft.llm_profile,
                            prof.code().to_owned(),
                            prof.label(),
                        )
                        .on_hover_text(prof.description());
                    }
                });
        });

        paint_hairline(ui, p);

        Frame::NONE
            .inner_margin(Margin::symmetric(0, ROW_MARGIN_Y))
            .show(ui, |ui| {
                ui.label(RichText::new("自定义术语表").size(s_title).color(p.fg));
                ui.add_space(2.0);
                ui.label(
                    RichText::new("每行一条：source = target，或仅填原文保留不译")
                        .size(sz(ui, 11.5))
                        .color(p.clear),
                );
                ui.add_space(7.0);
                styled_multiline(
                    ui,
                    &mut draft.glossary,
                    3,
                    "swapchain = 交换链\nViewport = 视口\nWebGPU",
                    p,
                );
            });
    });

    ui.add_space(12.0);
    section_title(ui, "开发者标识符转换", p);
    setting_group(ui, card_radius, p, |ui| {
        Frame::NONE
            .inner_margin(Margin::symmetric(0, ROW_MARGIN_Y))
            .show(ui, |ui| {
                ui.label(
                    RichText::new("启用后在翻译面板提供一键命名格式转换，悬停可预览结果")
                        .size(sz(ui, 11.5))
                        .color(p.clear),
                );
                ui.add_space(7.0);
                let s_chip = sz(ui, 12.0);
                let chip_h = (26.0 * scale).round().max(24.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                    for style in naming::styles() {
                        let selected = draft.copy_formats.iter().any(|s| s == style);
                        let btn = egui::Button::new(
                            RichText::new(naming::label(style))
                                .size(s_chip)
                                .color(if selected { p.accent_text } else { p.muted }),
                        )
                        .fill(if selected { p.accent_soft } else { p.pill })
                        .stroke(Stroke::new(
                            1.0_f32,
                            if selected { p.accent_border } else { p.border },
                        ))
                        .corner_radius(BTN_RADIUS)
                        .min_size(Vec2::new(0.0, chip_h));
                        if ui
                            .add(btn)
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text(naming::format("get user config", style))
                            .clicked()
                        {
                            if selected {
                                draft.copy_formats.retain(|s| s != style);
                            } else {
                                draft.copy_formats.push(style.to_owned());
                                let canonical = naming::styles();
                                draft.copy_formats.sort_by_key(|s| {
                                    canonical.iter().position(|v| v == s).unwrap_or(usize::MAX)
                                });
                            }
                        }
                    }
                    if draft.copy_formats.is_empty() {
                        ui.label(RichText::new("已停用").size(sz(ui, 11.5)).color(p.clear));
                    }
                });
            });
    });
    ui.add_space(8.0);
    appearance_changed
}

/// Concurrent translation providers ordered from top to bottom (Minimal mode
/// prefers earlier-ranked providers). Credentials are persisted exclusively in
/// Windows Credential Manager; blank inputs keep existing stored keys.
#[allow(clippy::too_many_arguments)]
fn services_tab(
    ui: &mut Ui,
    draft: &mut config::Settings,
    creds: &mut HashMap<String, String>,
    cleared: &mut HashSet<String>,
    configured_keys: &HashSet<String>,
    expanded: &mut Option<Service>,
    scroll_to_service: &mut Option<Service>,
    tests: &mut HashMap<Service, crate::app::TestState>,
    visible_secrets: &mut HashSet<String>,
    card_radius: u8,
    p: &Palette,
    test_request: &mut Option<Service>,
) {
    let scale = crate::theme::ui_scale(ui.ctx());
    let s_title = sz(ui, 13.5);
    let s_lbl = sz(ui, 11.5);

    ui.horizontal(|ui| {
        ui.label(
            RichText::new("并发引擎与优先级")
                .size(s_lbl)
                .strong()
                .color(p.muted),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if compact_action_button(ui, "添加自定义服务", p.accent_text, p.accent_soft, p)
                .on_hover_text("添加 OpenAI 兼容的翻译服务")
                .clicked()
            {
                let service = draft.services.add_custom();
                *expanded = Some(service);
                *scroll_to_service = Some(service);
            }
        });
    });
    let mut move_to = None;
    let mut remove = None;
    for (position, name) in draft.services.order.clone().into_iter().enumerate() {
        let Some(service) = draft.services.resolve(&name) else {
            continue;
        };
        let mut enabled = draft.services.enabled.iter().any(|s| s == &name);
        let is_expanded = *expanded == Some(service);
        let order_len = draft.services.order.len();

        let needs = service.required_keys();
        let configured = needs.iter().all(|key| {
            (!cleared.contains(*key) && configured_keys.contains(*key))
                || creds
                    .get(*key)
                    .is_some_and(|value| !value.trim().is_empty())
        });
        let (badge_text, badge_fg, badge_bg) = if let Service::Custom(id) = service {
            let ready = draft
                .services
                .custom
                .iter()
                .find(|s| s.id == id)
                .is_some_and(|s| !s.name.trim().is_empty() && s.api.endpoint().is_ok());
            if ready {
                ("OpenAI 兼容", p.muted, p.pill)
            } else {
                ("待配置", p.amber, p.pill)
            }
        } else if needs.is_empty() {
            let txt = if service == Service::Dictionary {
                "本地离线"
            } else {
                "免密钥"
            };
            (txt, p.green, p.green_soft)
        } else if configured {
            ("已配置", p.green, p.green_soft)
        } else {
            ("需配置", p.muted, p.pill)
        };

        let outer = ui
            .push_id(service, |ui| {
                Frame::NONE
                    .fill(p.card)
                    .corner_radius(card_radius)
                    .inner_margin(Margin::ZERO)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let prev_spacing_y = ui.spacing().item_spacing.y;
                        ui.spacing_mut().item_spacing.y = 0.0;
                        let mut changed = false;
                        let mut toggle_expand = false;
                        Frame::NONE
                            .inner_margin(Margin::symmetric(16, ROW_MARGIN_Y))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.spacing_mut().item_spacing.y = prev_spacing_y;
                                let mut left_info_min = Pos2::ZERO;
                                let mut right_btns_left = ui.max_rect().right();
                                let right_reserve = (92.0 * scale).round();
                                let row = ui.horizontal(|ui| {
                                    let (_, grip) =
                                        ui.allocate_space(Vec2::new(18.0, 24.0) * scale);
                                    let drag = ui.interact(
                                        grip,
                                        egui::Id::new(("service-grip", service)),
                                        Sense::drag(),
                                    );
                                    for x in [-2.0, 2.0] {
                                        for y in [-4.0, 0.0, 4.0] {
                                            ui.painter().circle_filled(
                                                grip.center() + Vec2::new(x, y) * scale,
                                                1.2 * scale,
                                                p.muted,
                                            );
                                        }
                                    }
                                    drag.dnd_set_drag_payload(service);
                                    drag.on_hover_text("拖动调整优先级");
                                    let sw = toggle_switch(ui, &mut enabled, p);
                                    if sw.changed() {
                                        changed = true;
                                    }
                                    ui.add_space(4.0);
                                    left_info_min = ui.cursor().min;
                                    let left_max = (ui.available_width() - right_reserve).max(90.0);
                                    ui.scope(|ui| {
                                        ui.set_max_width(left_max);
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 6.0;
                                            let dot_col = if enabled {
                                                service_color(service)
                                            } else {
                                                service_color(service).gamma_multiply(0.45)
                                            };
                                            status_dot(ui, dot_col, 7.5);
                                            let label =
                                                ui
                                                    .add(
                                                        egui::Button::new(
                                                            RichText::new(
                                                                service.label(&draft.services),
                                                            )
                                                            .size(s_title)
                                                            .color(if enabled {
                                                                p.fg
                                                            } else {
                                                                p.muted
                                                            }),
                                                        )
                                                        .frame(false)
                                                        .truncate(),
                                                    )
                                                    .on_hover_cursor(
                                                        egui::CursorIcon::PointingHand,
                                                    );
                                            if label.clicked() {
                                                toggle_expand = true;
                                            }
                                            status_badge(ui, badge_text, badge_fg, badge_bg);
                                        });
                                    });

                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        ui.spacing_mut().item_spacing.x = 2.0;
                                        let chev = if is_expanded {
                                            Icon::ChevronUp
                                        } else {
                                            Icon::ChevronDown
                                        };
                                        let chev_resp =
                                            icon_button(ui, chev, p.muted, "展开/收起配置");
                                        right_btns_left = chev_resp.rect.left();
                                        if chev_resp.clicked() {
                                            toggle_expand = true;
                                        }
                                        let down_enabled = position + 1 < order_len;
                                        ui.add_enabled_ui(down_enabled, |ui| {
                                            let r = icon_button(
                                                ui,
                                                Icon::ArrowDown,
                                                if down_enabled { p.muted } else { p.clear },
                                                "下移优先级",
                                            );
                                            right_btns_left = r.rect.left();
                                            if r.clicked() {
                                                move_to = Some((service, position + 2));
                                            }
                                        });
                                        let up_enabled = position > 0;
                                        ui.add_enabled_ui(up_enabled, |ui| {
                                            let r = icon_button(
                                                ui,
                                                Icon::ArrowUp,
                                                if up_enabled { p.muted } else { p.clear },
                                                "上移优先级",
                                            );
                                            right_btns_left = r.rect.left();
                                            if r.clicked() {
                                                move_to = Some((service, position - 1));
                                            }
                                        });
                                    });
                                });

                                let rr = row.response.rect;
                                if right_btns_left - 6.0 > left_info_min.x + 20.0 {
                                    let hit = Rect::from_min_max(
                                        Pos2::new(left_info_min.x, rr.top()),
                                        Pos2::new(right_btns_left - 6.0, rr.bottom()),
                                    );
                                    if ui
                                        .interact(
                                            hit,
                                            ui.id().with(("svc-row-expand", service)),
                                            Sense::click(),
                                        )
                                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                                        .clicked()
                                    {
                                        toggle_expand = true;
                                    }
                                }
                            });

                        if toggle_expand {
                            *expanded = if is_expanded { None } else { Some(service) };
                        }

                        if changed {
                            if enabled {
                                if !draft.services.enabled.iter().any(|s| s == &name) {
                                    draft.services.enabled.push(name.clone());
                                }
                                if !needs.is_empty() && !configured {
                                    *expanded = Some(service);
                                }
                            } else {
                                draft.services.enabled.retain(|s| s != &name);
                            }
                        }

                        let is_expanded = *expanded == Some(service);

                        if is_expanded {
                            paint_hairline(ui, p);
                            Frame::NONE
                                .fill(p.sidebar)
                                .corner_radius(CornerRadius {
                                    nw: 0,
                                    ne: 0,
                                    sw: card_radius,
                                    se: card_radius,
                                })
                                .inner_margin(Margin::symmetric(16, 12))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.spacing_mut().item_spacing.y = 0.0;
                                    if service_model_fields(ui, service, &mut draft.services, p) {
                                        tests.remove(&service);
                                    }
                                    let mut keys: Vec<&str> = service.required_keys().to_vec();
                                    if service == Service::Azure {
                                        keys.push(crate::keys::AZURE_REGION);
                                    } else if service == Service::YoudaoWeb {
                                        keys.push(crate::keys::YOUDAO_WEB_KEY);
                                        keys.push(crate::keys::YOUDAO_WEB_DICT_KEY);
                                    } else if matches!(service, Service::Custom(_)) {
                                        keys.push(&name);
                                    }
                                    for key in keys {
                                        let label = if matches!(service, Service::Custom(_)) {
                                            "API Key（可选）"
                                        } else {
                                            key_label(key)
                                        };
                                        ui.label(RichText::new(label).size(s_lbl).color(p.muted));
                                        ui.add_space(4.0);
                                        let stored =
                                            configured_keys.contains(key) && !cleared.contains(key);
                                        let is_secret = key != crate::keys::AZURE_REGION;
                                        let revealed = visible_secrets.contains(key);
                                        let value = creds.entry(key.to_string()).or_default();
                                        let show_eye = is_secret && !value.is_empty();
                                        let show_clr = !value.is_empty() || stored;
                                        let trailing_w =
                                            (if show_eye { 32.0 * scale } else { 0.0 })
                                                + (if show_clr { 54.0 * scale } else { 0.0 });
                                        let input_w =
                                            (ui.available_width() - trailing_w).max(120.0);

                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 6.0;
                                            let hint = if stored {
                                                "已保存于系统凭据管理器，留空保持不变"
                                            } else if key == crate::keys::AZURE_REGION {
                                                "例如 eastasia（全局资源留空）"
                                            } else if matches!(
                                                key,
                                                crate::keys::YOUDAO_WEB_KEY
                                                    | crate::keys::YOUDAO_WEB_DICT_KEY
                                            ) {
                                                "留空使用内置默认协议参数（免密钥）"
                                            } else {
                                                "输入 API 密钥…"
                                            };
                                            let response = styled_singleline(
                                                ui,
                                                value,
                                                input_w,
                                                hint,
                                                is_secret && !revealed,
                                                p,
                                            );
                                            if response.changed() {
                                                cleared.remove(key);
                                                tests.remove(&service);
                                            }
                                            if is_secret && !value.is_empty() {
                                                let eye_icon =
                                                    if revealed { Icon::EyeOff } else { Icon::Eye };
                                                let eye_tip = if revealed {
                                                    "隐藏密钥"
                                                } else {
                                                    "显示密钥"
                                                };
                                                if icon_button(ui, eye_icon, p.muted, eye_tip)
                                                    .clicked()
                                                {
                                                    if revealed {
                                                        visible_secrets.remove(key);
                                                    } else {
                                                        visible_secrets.insert(key.to_string());
                                                    }
                                                }
                                            }
                                            if show_clr
                                                && compact_action_button(
                                                    ui, "清除", p.muted, p.pill, p,
                                                )
                                                .on_hover_text("保存后删除此密钥")
                                                .clicked()
                                            {
                                                value.clear();
                                                if configured_keys.contains(key) {
                                                    cleared.insert(key.to_string());
                                                } else {
                                                    cleared.remove(key);
                                                }
                                                tests.remove(&service);
                                            }
                                        });
                                        ui.add_space(10.0);
                                    }

                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing = Vec2::new(8.0, 4.0);
                                        let is_testing =
                                            tests.get(&service).is_some_and(|s| s.running);
                                        let test_resp = compact_action_button(
                                            ui,
                                            if is_testing {
                                                "测试中…"
                                            } else {
                                                "测试连接"
                                            },
                                            if is_testing { p.muted } else { p.fg },
                                            p.pill,
                                            p,
                                        );
                                        if !is_testing && test_resp.clicked() {
                                            *test_request = Some(service);
                                        }
                                        if let Service::Custom(id) = service
                                            && compact_action_button(
                                                ui,
                                                "移除服务",
                                                p.red,
                                                p.pill,
                                                p,
                                            )
                                            .on_hover_text("保存设置后移除此服务及其密钥")
                                            .clicked()
                                        {
                                            remove = Some(id);
                                        }
                                        if let Some(state) = tests.get(&service) {
                                            if state.running {
                                                pulsing_dot(ui, p.accent, 6.5);
                                            }
                                            let color = if state.running {
                                                p.accent_text
                                            } else if state.ok {
                                                p.green
                                            } else {
                                                p.red
                                            };
                                            ui.add(
                                                Label::new(
                                                    RichText::new(&state.message)
                                                        .size(sz(ui, 12.0))
                                                        .color(color),
                                                )
                                                .wrap(),
                                            );
                                        }
                                    });
                                });
                        }
                    })
            })
            .inner;

        let rect = outer.response.rect;
        paint_card_edge(ui, rect, p, card_radius);
        if *scroll_to_service == Some(service) {
            outer.response.scroll_to_me(Some(Align::Min));
            *scroll_to_service = None;
        }
        if let Some(held) = egui::DragAndDrop::payload::<Service>(ui.ctx())
            && let Some(pos) = ui.input(|i| i.pointer.interact_pos())
            && ui.clip_rect().contains(pos)
            && rect.expand2(Vec2::new(0.0, 6.0)).contains(pos)
        {
            let after = pos.y > rect.center().y;
            let y = if after { rect.bottom() } else { rect.top() };
            ui.painter()
                .hline(rect.x_range(), y, Stroke::new(2.0_f32, p.accent));
            if ui.input(|i| i.pointer.any_released()) {
                move_to = Some((*held, position + usize::from(after)));
                egui::DragAndDrop::clear_payload(ui.ctx());
            }
        }
    }
    if egui::DragAndDrop::has_payload_of_type::<Service>(ui.ctx())
        && let Some(pos) = ui.input(|i| i.pointer.hover_pos())
    {
        let viewport = ui.clip_rect();
        if viewport.contains(pos) {
            let delta = (28.0 - (pos.y - viewport.top())).max(0.0)
                - (28.0 - (viewport.bottom() - pos.y)).max(0.0);
            if delta != 0.0 {
                ui.scroll_with_delta(Vec2::new(0.0, delta * 0.4));
                ui.ctx().request_repaint();
            }
        }
    }
    if let Some((service, insertion)) = move_to {
        draft.services.move_service(&service.name(), insertion);
    }
    if let Some(id) = remove {
        let service = Service::Custom(id);
        let key = service.name();
        draft.services.remove_custom(id);
        creds.remove(&key);
        visible_secrets.remove(&key);
        if configured_keys.contains(&key) {
            cleared.insert(key);
        }
        tests.remove(&service);
        *expanded = None;
    }
}

fn service_field(ui: &mut Ui, label: &str, value: &mut String, hint: &str, p: &Palette) -> bool {
    ui.label(RichText::new(label).size(sz(ui, 11.5)).color(p.muted));
    ui.add_space(4.0);
    let changed = styled_singleline(ui, value, ui.available_width(), hint, false, p).changed();
    ui.add_space(10.0);
    changed
}

fn service_model_fields(
    ui: &mut Ui,
    service: Service,
    settings: &mut config::ServiceSettings,
    p: &Palette,
) -> bool {
    let mut name_changed = false;
    let api = match service {
        Service::Custom(id) => {
            let Some(custom) = settings.custom.iter_mut().find(|s| s.id == id) else {
                return false;
            };
            name_changed = service_field(ui, "服务名称", &mut custom.name, "服务名称", p);
            &mut custom.api
        }
        Service::OpenAI => &mut settings.openai,
        Service::SiliconFlow => {
            return service_field(
                ui,
                "模型名称",
                &mut settings.siliconflow.model,
                "tencent/Hunyuan-MT-7B",
                p,
            );
        }
        Service::Zhipu => {
            return service_field(
                ui,
                "模型名称",
                &mut settings.zhipu.model,
                "glm-4.7-flash",
                p,
            );
        }
        _ => return false,
    };
    let url_changed = service_field(
        ui,
        "接口地址",
        &mut api.base_url,
        "https://api.example.com/v1",
        p,
    );
    let model_changed = service_field(ui, "模型名称", &mut api.model, "服务商提供的模型 ID", p);
    name_changed || url_changed || model_changed
}

fn hotkeys_tab(
    ui: &mut Ui,
    draft: &mut config::Settings,
    card_radius: u8,
    p: &Palette,
    recording: &mut Option<String>,
    effective: &HashMap<HotkeyAction, String>,
) {
    let s_title = sz(ui, 13.5);
    let defaults = config::HotkeySettings::default();
    let is_default = config::KNOWN_HOTKEY_IDS
        .iter()
        .all(|id| draft.hotkeys.active_combo(id) == defaults.active_combo(id));

    ui.horizontal(|ui| {
        ui.label(
            RichText::new("全局快捷键")
                .size(sz(ui, 11.5))
                .strong()
                .color(p.muted),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let resp = compact_action_button(
                ui,
                "恢复默认",
                if is_default { p.clear } else { p.muted },
                p.pill,
                p,
            );
            if !is_default
                && resp
                    .on_hover_text("恢复全部快捷键的默认键位与开关")
                    .clicked()
            {
                for id in config::KNOWN_HOTKEY_IDS {
                    if let Some(slot) = draft.hotkeys.raw_combo_mut(id) {
                        *slot = defaults.raw_combo(id).to_owned();
                    }
                    draft.hotkeys.set_enabled(id, defaults.is_enabled(id));
                }
                *recording = None;
            }
        });
    });

    setting_group(ui, card_radius, p, |ui| {
        for (row_idx, &(id, label, action)) in crate::app::GLOBAL_SHORTCUTS.iter().enumerate() {
            if row_idx > 0 {
                paint_hairline(ui, p);
            }
            hotkey_binding_row(ui, draft, id, label, Some(action), p, recording, effective);
        }
    });

    ui.add_space(12.0);
    section_title(ui, "浮窗快捷键", p);
    setting_group(ui, card_radius, p, |ui| {
        for (idx, &(id, label)) in config::PANEL_SHORTCUTS.iter().enumerate() {
            if idx > 0 {
                paint_hairline(ui, p);
            }
            hotkey_binding_row(ui, draft, id, label, None, p, recording, effective);
        }
    });
    ui.add_space(12.0);
    section_title(ui, "输入与划词", p);
    setting_group(ui, card_radius, p, |ui| {
        toggle_row(
            ui,
            "使用 Ctrl+Enter 提交翻译",
            &mut draft.hotkeys.app.submit_with_ctrl_enter,
            p,
        );
        paint_hairline(ui, p);
        toggle_row(ui, "双击 Ctrl 划词翻译", &mut draft.hotkeys.double_ctrl, p);
        paint_hairline(ui, p);
        toggle_row(ui, "划词悬浮微图标", &mut draft.hotkeys.selection_badge, p);
        paint_hairline(ui, p);
        Frame::NONE
            .inner_margin(Margin::symmetric(0, ROW_MARGIN_Y))
            .show(ui, |ui| {
                ui.label(
                    RichText::new("划词免打扰应用名单")
                        .size(s_title)
                        .color(p.fg),
                );
                ui.add_space(7.0);
                let w = ui.available_width();
                styled_singleline(
                    ui,
                    &mut draft.hotkeys.excluded_apps,
                    w,
                    "Code.exe, WindowsTerminal.exe, devenv.exe",
                    false,
                    p,
                );
            });
    });
}

#[allow(clippy::too_many_arguments)]
fn hotkey_binding_row(
    ui: &mut Ui,
    draft: &mut config::Settings,
    id: &str,
    label: &str,
    global_action: Option<HotkeyAction>,
    p: &Palette,
    recording: &mut Option<String>,
    effective: &HashMap<HotkeyAction, String>,
) {
    let scale = crate::theme::ui_scale(ui.ctx());
    let s_title = sz(ui, 13.5);
    let box_w = (168.0 * scale)
        .round()
        .min((ui.available_width() * 0.42).max(132.0));
    let box_h = (31.0 * scale).round().max(29.0);

    let mut enabled = draft.hotkeys.is_enabled(id);
    let combo_snapshot = draft.hotkeys.raw_combo(id).to_owned();
    let is_recording = recording.as_deref() == Some(id);
    let numbered = id == config::HK_APP_COPY_NUMBERED;
    let right_reserve = box_w + (54.0 * scale).round();

    let mut toggle_changed = false;
    let mut new_combo: Option<String> = None;

    Frame::NONE
        .inner_margin(Margin::symmetric(0, ROW_MARGIN_Y))
        .show(ui, |ui| {
            let left_max = (ui.available_width() - right_reserve - 10.0).max(76.0);
            ui.horizontal(|ui| {
                ui.set_min_height(box_h);
                ui.allocate_ui_with_layout(
                    Vec2::new(left_max, box_h),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.add(
                                Label::new(RichText::new(label).size(s_title).color(if enabled {
                                    p.fg
                                } else {
                                    p.muted
                                }))
                                .wrap(),
                            );
                            if enabled
                                && let Some(act) = global_action
                                && let Some(actual) = effective.get(&act)
                                && !combo_snapshot.is_empty()
                                && actual.as_str() != combo_snapshot.as_str()
                            {
                                ui.add(
                                    Label::new(
                                        RichText::new(format!("当前生效：{actual}"))
                                            .size(sz(ui, 11.0))
                                            .color(p.accent_text),
                                    )
                                    .truncate(),
                                );
                            }
                        });
                    },
                );

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let sw = toggle_switch(ui, &mut enabled, p).on_hover_text(if enabled {
                        "点击停用此快捷键（保留已设键位）"
                    } else {
                        "点击启用此快捷键"
                    });
                    if sw.changed() {
                        toggle_changed = true;
                    }

                    let (rect, response) =
                        ui.allocate_exact_size(Vec2::new(box_w, box_h), Sense::click());
                    let fill = if is_recording {
                        p.accent_soft
                    } else {
                        p.composer
                    };
                    let stroke = if is_recording {
                        p.accent
                    } else if response.hovered() {
                        p.border_strong
                    } else {
                        p.border
                    };
                    let painter = ui.painter();
                    painter.rect_filled(rect, CornerRadius::same(BTN_RADIUS), fill);
                    painter.rect_stroke(
                        rect,
                        CornerRadius::same(BTN_RADIUS),
                        Stroke::new(1.0_f32, stroke),
                        StrokeKind::Inside,
                    );

                    if is_recording {
                        painter.text(
                            rect.center(),
                            Align2::CENTER_CENTER,
                            if numbered {
                                "按修饰键和数字 1"
                            } else {
                                "按下新的组合键"
                            },
                            FontId::new(sz(ui, 11.5), FontFamily::Proportional),
                            p.accent_text,
                        );
                    } else if combo_snapshot.is_empty() {
                        painter.text(
                            rect.center(),
                            Align2::CENTER_CENTER,
                            "未设置",
                            FontId::new(sz(ui, 12.0), FontFamily::Proportional),
                            p.clear,
                        );
                    } else {
                        let content_opacity = if enabled { 1.0 } else { 0.42 };
                        let display = if numbered {
                            format!("{combo_snapshot}–9")
                        } else {
                            combo_snapshot.clone()
                        };
                        paint_keycap_combo(
                            &painter.with_clip_rect(rect.shrink(2.0)),
                            rect,
                            &display,
                            content_opacity,
                            p,
                        );
                    }

                    if response.clicked() {
                        *recording = if is_recording {
                            None
                        } else {
                            Some(id.to_owned())
                        };
                    }
                    response
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text(if numbered {
                            "按修饰键和 1 录制，第 1 至 9 张卡片共用这组修饰键。Esc 取消"
                        } else {
                            "点击录制新组合键，Esc 取消"
                        });

                    if is_recording && recording.as_deref() == Some(id) {
                        match capture_recorded_hotkey(ui.ctx()) {
                            Some(RecordedInput::Combo(captured))
                                if !numbered || captured.ends_with("+1") =>
                            {
                                new_combo = Some(captured);
                                *recording = None;
                            }
                            Some(RecordedInput::Cancel) => {
                                *recording = None;
                            }
                            _ => {}
                        }
                    }
                });
            });
        });

    if toggle_changed {
        draft.hotkeys.set_enabled(id, enabled);
        *recording = None;
    }
    if let Some(combo) = new_combo
        && let Some(slot) = draft.hotkeys.raw_combo_mut(id)
    {
        *slot = combo;
    }
}

/// Paints tactile keycap chips (`Ctrl` + `Alt` + `A`) centered inside `rect`,
/// automatically compacting metrics when a 4-part combination is wide.
fn paint_keycap_combo(painter: &egui::Painter, rect: Rect, combo: &str, alpha: f32, p: &Palette) {
    let parts: Vec<&str> = combo.split('+').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return;
    }
    let ctx = painter.ctx();
    let scale = crate::theme::ui_scale(ctx);
    let max_inner_w = (rect.width() - 10.0).max(40.0);

    let mut font_sz = crate::theme::sz(ctx, 11.5);
    let mut pad_x = (6.0 * scale).round();
    let mut plus_w = (11.0 * scale).round();
    let cap_h = (rect.height() - 10.0).clamp(18.0, 26.0);
    let fg_col = super::fade(p.fg, alpha);
    let bg_col = super::fade(p.kbd_bg, alpha);
    let border_col = super::fade(p.border_strong, alpha);
    let plus_col = super::fade(p.clear, alpha);

    let layout_combo = |f_sz: f32, px: f32, pw: f32| -> (Vec<Arc<egui::Galley>>, f32) {
        let font = FontId::new(f_sz, FontFamily::Monospace);
        let mut gs = Vec::with_capacity(parts.len());
        let mut tw = 0.0_f32;
        for (i, part) in parts.iter().enumerate() {
            let g = painter.layout_no_wrap((*part).to_owned(), font.clone(), fg_col);
            tw += g.size().x + px * 2.0;
            if i + 1 < parts.len() {
                tw += pw;
            }
            gs.push(g);
        }
        (gs, tw)
    };

    use std::sync::Arc;
    let (mut galleys, mut total_w) = layout_combo(font_sz, pad_x, plus_w);
    if total_w > max_inner_w {
        font_sz = (font_sz * (max_inner_w / total_w)).max(9.5);
        pad_x = 4.0;
        plus_w = 8.0;
        (galleys, total_w) = layout_combo(font_sz, pad_x, plus_w);
    }

    let plus_font = FontId::new((font_sz - 1.0).max(9.0), FontFamily::Proportional);
    let mut x = (rect.center().x - total_w * 0.5).max(rect.left() + 4.0);
    let cy = rect.center().y;
    for (i, g) in galleys.into_iter().enumerate() {
        let w = g.size().x + pad_x * 2.0;
        let cap_rect = Rect::from_min_size(Pos2::new(x, cy - cap_h * 0.5), Vec2::new(w, cap_h));
        painter.rect_filled(cap_rect, CornerRadius::same(5), bg_col);
        painter.rect_stroke(
            cap_rect,
            CornerRadius::same(5),
            Stroke::new(1.0_f32, border_col),
            StrokeKind::Inside,
        );
        painter.galley(
            Pos2::new(cap_rect.left() + pad_x, cy - g.size().y * 0.5),
            g,
            fg_col,
        );
        x += w;
        if i + 1 < parts.len() {
            painter.text(
                Pos2::new(x + plus_w * 0.5, cy),
                Align2::CENTER_CENTER,
                "+",
                plus_font.clone(),
                plus_col,
            );
            x += plus_w;
        }
    }
}

enum RecordedInput {
    Combo(String),
    Cancel,
}

fn capture_recorded_hotkey(ctx: &egui::Context) -> Option<RecordedInput> {
    let win_down = platform::is_win_key_down();
    ctx.input(|input| {
        for event in &input.events {
            let Some((key, modifiers)) = super::shortcut_key(event, input.modifiers) else {
                continue;
            };
            if key == egui::Key::Escape {
                return Some(RecordedInput::Cancel);
            }
            let has_mod = modifiers.ctrl || modifiers.alt || modifiers.shift || win_down;
            let Some(name) = hotkey_name(key) else {
                continue;
            };
            if !has_mod {
                continue;
            }
            let mut parts = Vec::with_capacity(5);
            if modifiers.ctrl {
                parts.push("Ctrl");
            }
            if modifiers.alt {
                parts.push("Alt");
            }
            if modifiers.shift {
                parts.push("Shift");
            }
            if win_down {
                parts.push("Win");
            }
            parts.push(&name);
            return Some(RecordedInput::Combo(parts.join("+")));
        }
        None
    })
}

fn hotkey_name(key: egui::Key) -> Option<String> {
    match key {
        egui::Key::Space => return Some("Space".to_owned()),
        egui::Key::Enter => return Some("Enter".to_owned()),
        egui::Key::Tab => return Some("Tab".to_owned()),
        egui::Key::Minus => return Some("-".to_owned()),
        egui::Key::Equals => return Some("=".to_owned()),
        egui::Key::Comma => return Some(",".to_owned()),
        egui::Key::Period => return Some(".".to_owned()),
        egui::Key::Slash => return Some("/".to_owned()),
        egui::Key::Semicolon => return Some(";".to_owned()),
        egui::Key::Quote => return Some("'".to_owned()),
        egui::Key::OpenBracket => return Some("[".to_owned()),
        egui::Key::CloseBracket => return Some("]".to_owned()),
        egui::Key::Backslash => return Some("\\".to_owned()),
        egui::Key::Backtick => return Some("`".to_owned()),
        _ => {}
    }
    let name = format!("{key:?}");
    if name.len() == 1 && name.as_bytes()[0].is_ascii_uppercase() {
        return Some(name);
    }
    if let Some(digit) = name.strip_prefix("Num")
        && digit.len() == 1
        && digit.as_bytes()[0].is_ascii_digit()
    {
        return Some(digit.to_owned());
    }
    if let Some(number) = name.strip_prefix('F')
        && number.parse::<u8>().is_ok_and(|n| (1..=12).contains(&n))
    {
        return Some(name);
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn about_tab(
    ui: &mut Ui,
    ctx: &egui::Context,
    draft: &mut config::Settings,
    update_state: &crate::updater::UpdateState,
    check_update_clicked: &mut bool,
    download_update_req: &mut Option<crate::updater::ReleaseInfo>,
    apply_update_clicked: &mut bool,
    skip_update_tag: &mut Option<String>,
    copied_version_at: &mut Option<Instant>,
    card_radius: u8,
    p: &Palette,
) {
    let scale = crate::theme::ui_scale(ctx);
    let version = env!("CARGO_PKG_VERSION");
    let git_hash = env!("GLOSYN_GIT_HASH");
    let arch = std::env::consts::ARCH;

    ui.add_space(6.0);
    ui.vertical_centered(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        logo(ui, p, (50.0 * scale).round().max(46.0));
        ui.add_space(8.0);
        ui.label(
            RichText::new("Glosyn")
                .size(sz(ui, 20.5))
                .strong()
                .color(p.fg),
        );
        ui.add_space(4.0);
        ui.label(
            RichText::new("轻量、隐私优先的 Windows 原生桌面翻译与词典")
                .size(sz(ui, 12.0))
                .color(p.muted),
        );
        ui.add_space(2.0);
        ui.label(
            RichText::new("Lightweight, privacy-first native translator & dictionary for Windows")
                .size(sz(ui, 11.0))
                .color(p.clear),
        );
        ui.add_space(9.0);
        let copied_ver = check_timed_feedback(ctx, *copied_version_at, Duration::from_millis(1500));
        let badge_text = if copied_ver {
            format!("已复制  v{version} ({git_hash})")
        } else {
            format!("v{version} ({git_hash})  /  Windows {arch}  /  MIT License")
        };
        let pill_resp = compact_action_button(
            ui,
            &badge_text,
            if copied_ver { p.green } else { p.muted },
            if copied_ver { p.green_soft } else { p.pill },
            p,
        )
        .on_hover_text("点击复制版本号");
        if pill_resp.clicked() {
            ctx.copy_text(format!("Glosyn v{version} ({git_hash}) / Windows {arch}"));
            *copied_version_at = Some(Instant::now());
        }
    });

    ui.add_space(16.0);
    section_title(ui, "版本更新", p);
    setting_group(ui, card_radius, p, |ui| {
        Frame::NONE
            .inner_margin(Margin::symmetric(0, ROW_MARGIN_Y))
            .show(ui, |ui| {
                draw_update_status_block(
                    ui,
                    ctx,
                    version,
                    update_state,
                    check_update_clicked,
                    download_update_req,
                    apply_update_clicked,
                    skip_update_tag,
                    p,
                );
            });

        paint_hairline(ui, p);
        toggle_row(
            ui,
            "启动及后台自动检测新版本",
            &mut draft.update.auto_check,
            p,
        );
        if !draft.update.auto_check {
            draft.update.auto_update = false;
        }
        paint_hairline(ui, p);
        if toggle_row(
            ui,
            "发现新版本后自动静默下载并更新",
            &mut draft.update.auto_update,
            p,
        ) && draft.update.auto_update
        {
            draft.update.auto_check = true;
        }
        paint_hairline(ui, p);
        toggle_row(
            ui,
            "接收预览版更新 (Pre-release)",
            &mut draft.update.include_prerelease,
            p,
        );
        paint_hairline(ui, p);
        let mirror_combo_w = (200.0 * scale).round();
        let s_combo = sz(ui, 12.5);
        let matched_preset = config::UPDATE_MIRROR_PRESETS
            .iter()
            .find(|(val, _)| draft.update.mirror.eq_ignore_ascii_case(val));
        let is_custom_mirror = matched_preset.is_none();
        let selected_mirror_label = matched_preset
            .map(|(_, label)| *label)
            .unwrap_or("自定义镜像地址");
        control_row(ui, "下载加速镜像", mirror_combo_w + 14.0, p, |ui| {
            egui::ComboBox::from_id_salt("settings-update-mirror")
                .width(mirror_combo_w)
                .truncate()
                .selected_text(
                    RichText::new(selected_mirror_label)
                        .size(s_combo)
                        .color(p.fg),
                )
                .show_ui(ui, |ui| {
                    for &(val, label) in config::UPDATE_MIRROR_PRESETS {
                        if ui
                            .selectable_label(draft.update.mirror.eq_ignore_ascii_case(val), label)
                            .clicked()
                        {
                            draft.update.mirror = val.to_owned();
                        }
                    }
                    if ui
                        .selectable_label(is_custom_mirror, "自定义镜像地址…")
                        .clicked()
                        && !is_custom_mirror
                    {
                        draft.update.mirror = "https://".to_owned();
                    }
                });
        });
        if is_custom_mirror {
            Frame::NONE
                .inner_margin(Margin {
                    left: 0,
                    right: 0,
                    top: 0,
                    bottom: ROW_MARGIN_Y,
                })
                .show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        ui.add_sized(
                            Vec2::new(ui.available_width(), (29.0 * scale).round().max(28.0)),
                            egui::TextEdit::singleline(&mut draft.update.mirror)
                                .hint_text("https://your-mirror.example.com/")
                                .font(egui::FontId::monospace(sz(ui, 12.0)))
                                .margin(Margin::symmetric(9, 5)),
                        );
                        ui.add(
                            Label::new(
                                RichText::new(
                                    "将在 GitHub 下载链接前自动拼接该地址（也支持 {url} 占位符），下载后仍会强制校验 SHA-256。",
                                )
                                .size(sz(ui, 11.0))
                                .color(p.clear),
                            )
                            .wrap(),
                        );
                    });
                });
        }
    });

    ui.add_space(14.0);
    let s_link = sz(ui, 11.5);
    let link_items = [
        (
            "github.com/pastchais/glosyn",
            env!("CARGO_PKG_REPOSITORY"),
            p.accent_text,
        ),
        (
            "Releases 版本发布页",
            crate::updater::RELEASES_PAGE_URL,
            p.muted,
        ),
        (
            "Upstream: doyuli/sotto",
            "https://github.com/doyuli/sotto",
            p.clear,
        ),
    ];
    let font_id = egui::FontId::proportional(s_link);
    let sep_w = ui.fonts(|f| {
        f.layout_no_wrap("/".into(), font_id.clone(), p.clear)
            .size()
            .x
    });
    let total_link_w: f32 = link_items
        .iter()
        .map(|(text, _, color)| {
            ui.fonts(|f| {
                f.layout_no_wrap((*text).into(), font_id.clone(), *color)
                    .size()
                    .x
            })
        })
        .sum::<f32>()
        + sep_w * 2.0
        + 8.0 * 4.0;
    let lead = ((ui.available_width() - total_link_w) * 0.5).max(0.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(8.0, 4.0);
        if lead > 1.0 {
            ui.add_space(lead - 8.0_f32.min(lead));
        }
        for (idx, (label, url, color)) in link_items.iter().enumerate() {
            if idx > 0 {
                ui.label(RichText::new("/").size(s_link).color(p.clear));
            }
            ui.hyperlink_to(RichText::new(*label).size(s_link).color(*color), *url);
        }
    });
    ui.add_space(6.0);
}

#[allow(clippy::too_many_arguments)]
fn draw_update_status_block(
    ui: &mut Ui,
    ctx: &egui::Context,
    current_version: &str,
    update_state: &crate::updater::UpdateState,
    check_update_clicked: &mut bool,
    download_update_req: &mut Option<crate::updater::ReleaseInfo>,
    apply_update_clicked: &mut bool,
    skip_update_tag: &mut Option<String>,
    p: &Palette,
) {
    use crate::updater::UpdateState;
    let scale = crate::theme::ui_scale(ctx);
    let s_title = sz(ui, 13.5);
    let s_sub = sz(ui, 11.5);
    let btn_h = (27.0 * scale).round().max(26.0);

    match update_state {
        UpdateState::Idle => {
            let right_reserve = (92.0 * scale).round();
            let left_max = (ui.available_width() - right_reserve - 12.0).max(100.0);
            ui.horizontal(|ui| {
                ui.scope(|ui| {
                    ui.set_max_width(left_max);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.label(
                            RichText::new(format!("当前版本 v{current_version}"))
                                .size(s_title)
                                .color(p.fg),
                        );
                    });
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if compact_action_button(ui, "检查更新", p.fg, p.pill, p).clicked() {
                        *check_update_clicked = true;
                    }
                });
            });
        }
        UpdateState::Checking => {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 7.0;
                pulsing_dot(ui, p.accent, 7.0);
                ui.label(
                    RichText::new("正在连接 GitHub 检查新版本…")
                        .size(s_title)
                        .color(p.accent_text),
                );
            });
        }
        UpdateState::UpToDate { checked_at } => {
            let right_reserve = (92.0 * scale).round();
            let left_max = (ui.available_width() - right_reserve - 12.0).max(100.0);
            let secs = checked_at.elapsed().as_secs();
            let age = if secs < 60 {
                "刚刚检查".to_owned()
            } else {
                format!("{} 分钟前检查", secs / 60)
            };
            ui.horizontal(|ui| {
                ui.scope(|ui| {
                    ui.set_max_width(left_max);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 7.0;
                        status_dot(ui, p.green, 7.0);
                        ui.add(
                            Label::new(
                                RichText::new(format!(
                                    "当前已是最新版本 (v{current_version}，{age})"
                                ))
                                .size(s_title)
                                .color(p.fg),
                            )
                            .wrap(),
                        );
                    });
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if compact_action_button(ui, "重新检查", p.fg, p.pill, p).clicked() {
                        *check_update_clicked = true;
                    }
                });
            });
        }
        UpdateState::Available(info) => {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(7.0, 4.0);
                status_badge(ui, "发现新版本", p.green, p.green_soft);
                ui.label(
                    RichText::new(&info.tag)
                        .size(sz(ui, 14.0))
                        .strong()
                        .family(FontFamily::Monospace)
                        .color(p.fg),
                );
                if info.prerelease {
                    status_badge(ui, "Pre-release", p.amber, p.amber.gamma_multiply(0.16));
                }
                if !info.published_at.is_empty() {
                    ui.label(
                        RichText::new(&info.published_at)
                            .size(sz(ui, 11.0))
                            .family(FontFamily::Monospace)
                            .color(p.clear),
                    );
                }
            });

            if !info.notes.is_empty() {
                ui.add_space(7.0);
                Frame::NONE
                    .fill(p.composer)
                    .corner_radius(7)
                    .stroke(Stroke::new(1.0_f32, p.border))
                    .inner_margin(Margin::symmetric(10, 7))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        egui::ScrollArea::vertical()
                            .id_salt("update-release-notes")
                            .max_height(104.0)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                ui.add(
                                    Label::new(
                                        RichText::new(&info.notes)
                                            .size(sz(ui, 12.0))
                                            .color(p.muted),
                                    )
                                    .wrap()
                                    .selectable(true),
                                );
                            });
                    });
            }

            ui.add_space(9.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
                if info.asset_url.is_some() {
                    if primary_button(
                        ui,
                        "立即下载并更新",
                        Vec2::new((116.0 * scale).round(), btn_h),
                        p,
                    )
                    .clicked()
                    {
                        *download_update_req = Some(info.clone());
                    }
                } else if secondary_button(
                    ui,
                    "前往下载页",
                    Vec2::new((86.0 * scale).round(), btn_h),
                    p.fg,
                    p,
                )
                .clicked()
                {
                    ctx.open_url(egui::OpenUrl::new_tab(&info.html_url));
                }
                if secondary_button(
                    ui,
                    "跳过此版本",
                    Vec2::new((86.0 * scale).round(), btn_h),
                    p.muted,
                    p,
                )
                .clicked()
                {
                    *skip_update_tag = Some(info.tag.clone());
                }
            });
        }
        UpdateState::Downloading {
            info,
            downloaded,
            total,
            source,
        } => {
            let dl_mb = *downloaded as f64 / (1024.0 * 1024.0);
            let size_txt = if let Some(tot) = total
                && *tot > 0
            {
                let tot_mb = *tot as f64 / (1024.0 * 1024.0);
                let pct = (*downloaded as f64 / *tot as f64 * 100.0).clamp(0.0, 100.0);
                format!("{dl_mb:.2} / {tot_mb:.2} MB ({pct:.0}%)")
            } else {
                format!("{dl_mb:.2} MB")
            };
            let progress_txt = if source.is_empty() {
                size_txt
            } else {
                format!("{source}  /  {size_txt}")
            };
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 7.0;
                pulsing_dot(ui, p.accent, 7.0);
                ui.label(
                    RichText::new(format!("正在下载并校验 {}…", info.tag))
                        .size(s_title)
                        .color(p.accent_text),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(progress_txt)
                            .size(sz(ui, 11.5))
                            .family(FontFamily::Monospace)
                            .color(p.muted),
                    );
                });
            });
            ui.add_space(7.0);
            let bar_w = ui.available_width().max(80.0);
            let bar_h = (6.0 * scale).round().max(6.0);
            let (track, _) = ui.allocate_exact_size(Vec2::new(bar_w, bar_h), Sense::hover());
            ui.painter()
                .rect_filled(track, CornerRadius::same(3), p.pill);
            let ratio = total
                .filter(|t| *t > 0)
                .map(|t| (*downloaded as f32 / t as f32).clamp(0.03, 1.0))
                .unwrap_or(0.35);
            let fill_rect =
                Rect::from_min_size(track.min, Vec2::new((bar_w * ratio).max(8.0), bar_h));
            ui.painter()
                .rect_filled(fill_rect, CornerRadius::same(3), p.accent);
        }
        UpdateState::ReadyToRestart { info, staged } => {
            let right_reserve = (128.0 * scale).round();
            let left_max = (ui.available_width() - right_reserve - 12.0).max(100.0);
            ui.horizontal(|ui| {
                ui.scope(|ui| {
                    ui.set_max_width(left_max);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            status_dot(ui, p.green, 7.0);
                            ui.add(
                                Label::new(
                                    RichText::new(format!("新版本 {} 已校验就绪", info.tag))
                                        .size(s_title)
                                        .color(p.fg),
                                )
                                .wrap(),
                            );
                        });
                        let hint = if staged.needs_elevation {
                            "安装目录需要管理员权限，点击重启后将弹出 UAC 授权完成替换"
                        } else {
                            "更新程序已通过 SHA-256 校验"
                        };
                        ui.add(Label::new(RichText::new(hint).size(s_sub).color(p.muted)).wrap());
                    });
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if primary_button(
                        ui,
                        "立即重启更新",
                        Vec2::new((114.0 * scale).round(), btn_h),
                        p,
                    )
                    .clicked()
                    {
                        *apply_update_clicked = true;
                    }
                });
            });
        }
        UpdateState::Installing => {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 3.0;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 7.0;
                    pulsing_dot(ui, p.accent, 7.0);
                    ui.label(
                        RichText::new("正在替换程序并重启新版本…")
                            .size(s_title)
                            .color(p.accent_text),
                    );
                });
                ui.label(
                    RichText::new("请稍候，替换完成后将自动重新启动 Glosyn")
                        .size(s_sub)
                        .color(p.muted),
                );
            });
        }
        UpdateState::Failed { message, info } => {
            ui.add(Label::new(RichText::new(message).size(sz(ui, 12.0)).color(p.red)).wrap());
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
                let has_asset = info.as_ref().is_some_and(|rel| rel.asset_url.is_some());
                if let Some(rel) = info
                    && rel.asset_url.is_some()
                    && compact_action_button(ui, "重试下载", p.accent_text, p.accent_soft, p)
                        .clicked()
                {
                    *download_update_req = Some(rel.clone());
                }
                if compact_action_button(
                    ui,
                    "重试检查",
                    if has_asset { p.fg } else { p.accent_text },
                    if has_asset { p.pill } else { p.accent_soft },
                    p,
                )
                .clicked()
                {
                    *check_update_clicked = true;
                }
                if compact_action_button(ui, "查看发布页", p.muted, p.pill, p).clicked() {
                    let url = info
                        .as_ref()
                        .map(|r| r.html_url.as_str())
                        .unwrap_or(crate::updater::RELEASES_PAGE_URL);
                    ctx.open_url(egui::OpenUrl::new_tab(url));
                }
            });
        }
    }
}

fn key_label(name: &str) -> &'static str {
    match name {
        crate::keys::DEEPL_KEY => "DeepL API Key",
        crate::keys::OPENAI_KEY => "API Key",
        crate::keys::SILICONFLOW_KEY => "硅基流动 API Key",
        crate::keys::ZHIPU_KEY => "智谱 API Key",
        crate::keys::BAIDU_APPID => "百度翻译 APP ID",
        crate::keys::BAIDU_KEY => "百度平台密钥",
        crate::keys::TENCENT_SECRET_ID => "腾讯云 SecretId",
        crate::keys::TENCENT_SECRET_KEY => "腾讯云 SecretKey",
        crate::keys::YOUDAO_APP_KEY => "有道智云应用 ID",
        crate::keys::YOUDAO_SECRET => "有道智云应用密钥",
        crate::keys::YOUDAO_WEB_KEY => "网页翻译签名密钥（可选）",
        crate::keys::YOUDAO_WEB_DICT_KEY => "网页词典签名密钥（可选）",
        crate::keys::AZURE_KEY => "Azure 订阅密钥",
        crate::keys::AZURE_REGION => "资源区域代码（可选）",
        crate::keys::VOLCENGINE_ACCESS_KEY => "火山引擎 Access Key",
        crate::keys::VOLCENGINE_SECRET_KEY => "火山引擎 Secret Key",
        _ => "API 密钥",
    }
}
