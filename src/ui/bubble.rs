use super::*;
use crate::{
    audio::VoiceAccent,
    history, languages, naming,
    translate::{DictionaryEntry, LlmProfile},
};
use gpui_kit::base::SelectableText;
use std::{rc::Rc, sync::Weak};

#[derive(Default)]
pub(super) struct HistoryList {
    snapshot: Weak<history::HistoryStore>,
    query: String,
    starred_only: bool,
    starred_count: usize,
    indices: Rc<[usize]>,
    scroll: UniformListScrollHandle,
}

impl HistoryList {
    fn filter(&mut self, store: &Arc<history::HistoryStore>, query: &str, starred_only: bool) {
        let filter_changed = self.query != query || self.starred_only != starred_only;
        let snapshot = Arc::downgrade(store);
        if !filter_changed && self.snapshot.ptr_eq(&snapshot) {
            return;
        }
        if filter_changed {
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        self.snapshot = snapshot;
        self.query = query.to_owned();
        self.starred_only = starred_only;
        self.starred_count = store.starred_count();
        let q = query.to_lowercase();
        self.indices = store
            .entries
            .iter()
            .enumerate()
            .filter_map(|(i, entry)| {
                let matches = (!starred_only || entry.starred)
                    && (q.is_empty()
                        || entry.source.to_lowercase().contains(&q)
                        || entry.translation.to_lowercase().contains(&q));
                matches.then_some(i)
            })
            .collect();
    }
}

fn history_row(
    model: &Entity<GlosynApp>,
    store: &Arc<history::HistoryStore>,
    index: usize,
    height: f32,
    cx: &App,
) -> Div {
    let entry = &store.entries[index];
    // Resolve actions against the row the user saw even if a newer snapshot reorders the list.
    let on_entry = |f: fn(&mut GlosynApp, &history::HistoryEntry)| {
        let store = Arc::clone(store);
        action(model, move |m| f(m, &store.entries[index]))
    };
    let preview = |s: &str| {
        s.chars()
            .take(160)
            .take_while(|c| !matches!(c, '\r' | '\n'))
            .collect::<String>()
    };
    row()
        .h(px(height))
        .w_full()
        .child(
            v_flex()
                .id(("entry", index))
                .flex_1()
                .min_w_0()
                .cursor_pointer()
                .on_click(on_entry(|m, e| m.load_history_entry(e.clone())))
                .child(title(preview(&entry.source)).truncate())
                .child(
                    div()
                        .truncate()
                        .text_color(cx.theme().muted_foreground)
                        .child(markdown::preview_text(&entry.translation)),
                ),
        )
        .child(
            div()
                .text_xs()
                .child(history::format_relative_time(entry.timestamp)),
        )
        .child(
            favorite(("star", index), entry.starred, cx).on_click(on_entry(|m, e| {
                let e = e.clone();
                m.edit_history(move |h| h.toggle_star(&e.source, &e.target_lang, None));
            })),
        )
        .child(
            tool(("remove", index), "trash", "删除记录").on_click(on_entry(|m, e| {
                let e = e.clone();
                m.edit_history(move |h| h.remove(&e.source, &e.target_lang));
            })),
        )
}

fn text(id: impl Into<ElementId>, value: String) -> SelectableText {
    SelectableText::new(id, value)
}

fn result_copy_button(
    model: &Entity<GlosynApp>,
    id: impl Into<ElementId>,
    value: markdown::ResultText,
    anchor: Anchor,
) -> AnyElement {
    if !value.is_markdown() {
        return copy_button(model, id, value.raw).into_any_element();
    }
    let plain = value.plain;
    let raw = value.raw;
    let model = model.clone();
    tool(id, "copy", "复制（可选纯文本或 Markdown）")
        .w_auto()
        .px_1p5()
        .dropdown_caret(true)
        .dropdown_menu_with_anchor(anchor, move |menu, _, _| {
            let plain = plain.clone();
            let raw = raw.clone();
            menu.item(
                PopupMenuItem::new("复制为纯文本")
                    .on_click(action(&model, move |m| m.copy_text(&plain, "已复制纯文本"))),
            )
            .item(
                PopupMenuItem::new("复制为 Markdown").on_click(action(&model, move |m| {
                    m.copy_text(&raw, "已复制 Markdown")
                })),
            )
        })
        .into_any_element()
}

fn pos_badge(pos: &str, cx: &App) -> Div {
    let color = if pos.starts_with('v') || pos == "aux." {
        cx.theme().success
    } else if pos.starts_with('n') || pos == "pl." {
        cx.theme().accent_foreground
    } else if pos.starts_with('a') {
        rgb(0xc98719).into()
    } else {
        cx.theme().muted_foreground
    };
    div()
        .flex_shrink_0()
        .px_1()
        .rounded(px(4.))
        .text_xs()
        .text_color(color)
        .bg(color.opacity(0.12))
        .child(pos.to_owned())
}

impl Panel {
    pub(super) fn translation(&mut self, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let model = self.model.clone();
        let m = model.read(cx);
        let mode = self.mode;
        let compact = mode == Mode::Minimal;
        self.result_text.sync(
            m.bubble
                .cards
                .iter()
                .filter(|card| {
                    !card.is_suppressed() && (!compact || Some(card.service) == m.minimal.service)
                })
                .map(|card| (card.service, card.text.as_str())),
        );
        let mut top = v_flex().flex_shrink_0();
        let mut content = v_flex();
        let mut bottom = v_flex().flex_shrink_0();
        let limit = if compact {
            m.max_minimal_height()
        } else {
            m.max_bubble_height()
        };
        let revision = m.window_revision;
        if compact {
            let result = m.minimal_text();
            let derived = m
                .minimal
                .service
                .and_then(|service| self.result_text.get(service))
                .cloned()
                .unwrap_or_default();
            let drag_height = px(16.);
            let cursor = w.mouse_position();
            let highlighted = if crate::platform::window_is_moving(crate::platform::main_window()) {
                self.mini_drag_from_bar
            } else {
                w.is_window_hovered() && cursor.y >= px(0.) && cursor.y < drag_height
            };
            top = top.child(
                div()
                    .id("mini-drag")
                    .h(drag_height)
                    .cursor(CursorStyle::OpenHand)
                    .flex()
                    .justify_center()
                    .items_center()
                    .window_control_area(WindowControlArea::Drag)
                    .on_hover(|_, w, _| w.refresh())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, _| this.mini_drag_from_bar = true),
                    )
                    .child(
                        div()
                            .w(px(32.))
                            .h(px(3.))
                            .rounded_full()
                            .bg(cx.theme().muted_foreground.opacity(0.42))
                            .when(highlighted, |bar| {
                                bar.w(px(48.)).h(px(4.)).bg(cx.theme().accent_foreground)
                            }),
                    ),
            );
            content = content
                .px(px(16.))
                .pt(px(2.))
                .pb(px(12.))
                .gap_2()
                .text_size(rems(15. / 14.));
            if m.replacing() {
                let source = if m.bubble.source_mixed {
                    "混合文本"
                } else if m.bubble.detected.is_empty() {
                    "待确认"
                } else {
                    languages::short_name(&m.bubble.detected)
                };
                let alt_target = m.alternate_replacement_target();
                let route = row()
                    .px_3()
                    .pb_2()
                    .text_sm()
                    .child(source)
                    .child("→")
                    .child(choice(
                        command(
                            "replace-language",
                            languages::short_name(&m.bubble.target_lang),
                        )
                        .disabled(m.replacement_writing()),
                        languages::list()
                            .into_iter()
                            .map(|l| (l.clone(), languages::name(&l).into()))
                            .collect(),
                        m.bubble.target_lang.clone(),
                        &model,
                        GlosynApp::set_target_language,
                    ))
                    .child(div().flex_1())
                    .when_some(alt_target, |r, alt| {
                        r.child(
                            command(
                                "replace-toggle-target",
                                format!("⇄ {}  Tab", languages::short_name(&alt)),
                            )
                            .ghost()
                            .disabled(m.replacement_writing())
                            .on_click(action(&model, GlosynApp::toggle_replacement_target)),
                        )
                    });
                top = top.child(route);
                if let Some(pair) = m.suggested_pair() {
                    top = top.child(
                        row()
                            .px_3()
                            .pb_2()
                            .text_xs()
                            .child(format!(
                                "母语 {}  ·  常用外语 {}",
                                languages::short_name(&pair.native),
                                languages::short_name(&pair.foreign)
                            ))
                            .child(div().flex_1())
                            .child(
                                command("replace-preferences", "采用此设置")
                                    .disabled(m.replacement_writing())
                                    .on_click(action(&model, GlosynApp::accept_suggested_pair)),
                            ),
                    );
                }
                content = content.child(
                    div()
                        .text_xs()
                        .truncate()
                        .text_color(cx.theme().muted_foreground)
                        .child(m.bubble.source.clone()),
                );
            }
            if let Some(err) = &m.minimal.error {
                content = content.child(div().text_color(cx.theme().danger).child(err.clone()));
                if m.can_retry_minimal() {
                    content = content.child(
                        command("retry", "重试").on_click(action(&model, GlosynApp::retry_minimal)),
                    );
                }
            } else if m.minimal.loading || m.minimal.recognizing {
                content = content.child(if m.minimal.recognizing {
                    "正在识别截图文字…"
                } else {
                    "正在翻译…"
                });
            } else if !result.is_empty()
                && (m.minimal.service != Some(crate::translate::Service::Dictionary)
                    || m.minimal.dictionary.is_none())
            {
                content = content.child(markdown::render_result("minimal-result", &derived, cx));
            }
            if let Some(d) = &m.minimal.dictionary
                && (!m.replacing()
                    || m.minimal.service == Some(crate::translate::Service::Dictionary))
            {
                content = content.child(self.dictionary("minimal", d, cx));
            }
            let candidate = if naming::is_identifier_like(result) {
                result
            } else {
                &m.bubble.source
            };
            if !m.replacing()
                && naming::is_convertible_source(candidate)
                && !m.settings.copy_formats.is_empty()
            {
                content = content.child(
                    div()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .pt(px(8.))
                        .text_color(cx.theme().muted_foreground)
                        .child(naming_buttons(
                            &model,
                            "minimal",
                            candidate,
                            &m.settings.copy_formats,
                        )),
                );
            }
            let mut dock = row()
                .px(px(13.))
                .h(px(42.))
                .bg(cx.theme().sidebar)
                .border_t_1()
                .border_color(cx.theme().border);
            if m.replacing() {
                if let Some(issue) = m.replacement_issue() {
                    bottom = bottom.child(
                        div()
                            .px_3()
                            .pb_2()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(issue),
                    );
                }
                if let Some(n) = &m.notice {
                    bottom = bottom.child(div().px_3().pb_1().child(notice(n, cx)));
                }
                bottom = bottom.child(
                    dock.when(m.primary_card().is_some(), |r| {
                        r.child(result_copy_button(
                            &model,
                            "replace-copy",
                            derived,
                            Anchor::BottomRight,
                        ))
                    })
                    .child(div().flex_1())
                    .child(
                        command("cancel-replace", "取消  Esc")
                            .ghost()
                            .on_click(action(&model, GlosynApp::request_hide)),
                    )
                    .child(
                        command("confirm-replace", "替换  Enter")
                            .primary()
                            .disabled(!m.can_replace())
                            .on_click(action(&model, GlosynApp::confirm_replacement)),
                    ),
                );
            } else {
                if let Some(n) = &m.notice {
                    dock = dock.child(notice(n, cx));
                } else if let Some(svc) = m.minimal.service {
                    dock = dock.child(style::dot(style::service_color(svc))).child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(svc.label(&m.settings.services).to_owned()),
                    );
                }
                if let Some(elapsed) = m.minimal.elapsed.filter(|_| m.notice.is_none()) {
                    dock = dock.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("{}ms", elapsed.as_millis())),
                    );
                }
                bottom = bottom.child(
                    dock.child(drag_gap().on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, _| this.mini_drag_from_bar = false),
                    ))
                    .child(speak_button(
                        "minimal".into(),
                        derived.plain.clone(),
                        VoiceAccent::Auto,
                        m,
                    ))
                    .child(star(&model, m, cx))
                    .when(m.primary_card().is_some(), |r| {
                        r.child(result_copy_button(
                            &model,
                            "minimal-copy",
                            derived,
                            Anchor::BottomRight,
                        ))
                    })
                    .child(
                        tool("expand", "maximize-2", "展开完整面板")
                            .on_click(action(&model, GlosynApp::expand_minimal_to_bubble)),
                    )
                    .child(
                        pin(m.minimal.pinned, cx)
                            .on_click(action(&model, |m| m.minimal.pinned = !m.minimal.pinned)),
                    )
                    .child(
                        tool("close", "x", "关闭")
                            .on_click(action(&model, GlosynApp::request_hide)),
                    ),
                );
            }
        } else {
            top = top
                .px(px(14.))
                .pt(px(12.))
                .pb(px(12.))
                .gap(px(16.))
                .child(self.bubble_header(cx));
            if m.bubble.show_services {
                let mut services = row().p_2().rounded(px(8.)).bg(cx.theme().muted).flex_wrap();
                for name in &m.settings.services.order {
                    if let Some(s) = m.settings.services.resolve(name) {
                        let name = name.clone();
                        services = services.child(
                            command(
                                format!("svc-{name}"),
                                s.label(&m.settings.services).to_owned(),
                            )
                            .selected(m.settings.service_enabled(&name))
                            .on_click(action(&model, move |m| {
                                if m.toggle_service_enabled(&name)
                                    && !m.bubble.source.trim().is_empty()
                                {
                                    m.submit();
                                }
                            })),
                        );
                    }
                }
                top = top.child(services);
            }
            if m.bubble.show_history {
                top = top.child(
                    div()
                        .bg(cx.theme().muted)
                        .rounded(px(8.))
                        .p_2()
                        .child(self.history(w, cx)),
                );
            }
            let m = model.read(cx);
            let has_text = !m.bubble.source.is_empty();
            let mut actions = row().pt_1().border_t_1().border_color(cx.theme().border);
            if has_text {
                actions = actions
                    .child(speak_button(
                        "source".into(),
                        m.bubble.source.clone(),
                        VoiceAccent::Auto,
                        m,
                    ))
                    .child(copy_button(&model, "source-copy", m.bubble.source.clone()))
                    .child(star(&model, m, cx))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(m.bubble.source.chars().count().to_string()),
                    );
            } else {
                actions = actions.child(
                    command("paste", "粘贴并翻译")
                        .icon(Icon::empty().path("icons/clipboard.svg"))
                        .on_click(action(&model, GlosynApp::paste_and_translate)),
                );
            }
            actions = actions
                .child(div().flex_1())
                .when(has_text, |r| {
                    r.child(
                        command("clear", "清空")
                            .ghost()
                            .on_click(action(&model, GlosynApp::clear_bubble)),
                    )
                })
                .child(
                    command(
                        "submit",
                        if m.viewing_saved_translation() {
                            "↵ 重新翻译"
                        } else {
                            "↵ 翻译"
                        },
                    )
                    .selected(has_text && m.bubble.dirty)
                    .disabled(!has_text)
                    .on_click(action(&model, GlosynApp::submit)),
                );
            if let Some(input) = &self.composer {
                let mut well = v_flex()
                    .gap_1()
                    .px(px(12.))
                    .py(px(7.))
                    .rounded(px(12.))
                    .bg(cx.theme().muted)
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(
                        Textarea::new(input)
                            .text_size(rems(15. / 14.))
                            .appearance(false)
                            .bordered(false),
                    )
                    .child(actions);
                if naming::is_convertible_source(&m.bubble.source) {
                    well = well.child(naming_buttons(
                        &model,
                        "source",
                        &m.bubble.source,
                        &m.settings.copy_formats,
                    ));
                }
                top = top.child(well);
            }
            if m.settings.services.active().any(|s| {
                matches!(
                    s,
                    crate::translate::Service::IndexTranslate
                        | crate::translate::Service::OpenAI
                        | crate::translate::Service::Custom(_)
                        | crate::translate::Service::SiliconFlow
                        | crate::translate::Service::Zhipu
                )
            }) {
                let mut profiles = row().flex_wrap().child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("翻译风格"),
                );
                for p in LlmProfile::all() {
                    profiles = profiles.child(
                        command(p.code(), p.short_label())
                            .h(px(28.))
                            .selected(m.active_llm_profile() == p.code())
                            .tooltip(p.description())
                            .on_click(action(&model, move |m| m.set_temp_llm_profile(p.code()))),
                    );
                }
                if m.bubble.llm_profile_override.is_some() {
                    profiles = profiles.child(
                        command("default", "恢复默认")
                            .ghost()
                            .on_click(action(&model, GlosynApp::reset_temp_llm_profile)),
                    );
                }
                top = top.child(profiles);
            }
            let visible = m.bubble.cards.iter().filter(|c| !c.is_suppressed());
            let count = visible.clone().count();
            let completed = visible.clone().filter(|c| c.complete()).count();
            let failed = visible.filter(|c| c.error.is_some()).count();
            let pending = count - completed - failed;
            if m.bubble.recognizing {
                content = content.child(style::surface(cx).p_3().child("正在识别截图文字…"));
            }
            if count > 0 || m.bubble.lexical.is_some() {
                content = content
                    .px(px(14.))
                    .py_1()
                    .gap_2()
                    .child(self.result_cards(cx));
                if let Some(d) = &m.bubble.lexical
                    && !m.bubble.cards.iter().any(|c| c.dictionary.is_some())
                {
                    content = content.child(
                        style::surface(cx)
                            .p_3()
                            .child(self.dictionary("lexical", d, cx)),
                    );
                }
            } else if !m.bubble.cards.is_empty() {
                content = content.child(div().px_3().py_2().child(crate::app::NO_TRANSLATION));
            }
            if count > 0 || m.notice.is_some() {
                let hk = m
                    .settings
                    .hotkeys
                    .active_combo(crate::config::HK_APP_COPY_PRIMARY)
                    .map(str::to_owned);
                let mut status = row()
                    .px(px(14.))
                    .py_1()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .border_t_1()
                    .border_color(cx.theme().border);
                if let Some(n) = &m.notice {
                    status = status.child(notice(n, cx));
                } else if let Some(hk) = hk {
                    status = status
                        .child(
                            div()
                                .bg(cx.theme().secondary)
                                .rounded(px(4.))
                                .px_1()
                                .font_family("Consolas")
                                .child(hk),
                        )
                        .child("复制首选");
                }
                bottom = bottom.child(status.when(count > 0, |r| {
                    r.child(div().flex_1())
                        .child(format!("完成 {completed}/{count}"))
                        .when(pending > 0, |r| r.child(format!("处理中 {pending}")))
                        .when(failed > 0, |r| r.child(format!("失败 {failed}")))
                }));
            }
            bottom = bottom.child(self.update_status(cx));
        }
        if let Some(controls) = self.clipboard_recovery_controls(cx) {
            bottom = bottom.child(controls);
        }
        // Measure intrinsic content independently of the viewport. Only the result region scrolls.
        let sizes = std::rc::Rc::new(std::cell::Cell::new([0.; 3]));
        let measure = |part: usize| {
            let sizes = sizes.clone();
            move |b: Vec<Bounds<Pixels>>, _: &mut Window, _: &mut App| {
                let mut s = sizes.get();
                s[part] = b.first().map_or(0., |b| f32::from(b.size.height));
                sizes.set(s);
            }
        };
        v_flex()
            .size_full()
            .child(
                div()
                    .flex_shrink_0()
                    .child(top)
                    .on_children_prepainted(measure(0)),
            )
            .child(
                div()
                    .on_children_prepainted(measure(1))
                    .id("translation-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(content.flex_shrink_0()),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .child(bottom)
                    .on_children_prepainted(measure(2)),
            )
            .on_children_prepainted(move |_, w, cx| {
                let wanted = sizes
                    .get()
                    .iter()
                    .sum::<f32>()
                    .ceil()
                    .clamp(if compact { 92. } else { 108. }, limit);
                if model.read(cx).mode == mode
                    && (f32::from(w.viewport_size().height) - wanted).abs() > 1.
                {
                    let model = model.clone();
                    w.defer(cx, move |w, cx| {
                        crate::desktop::fit_translation_height(&model, revision, wanted, w, cx)
                    });
                }
            })
    }

    pub(super) fn clipboard_recovery_controls(&self, cx: &App) -> Option<Div> {
        if !crate::selection::has_backup() {
            return None;
        }
        let model = &self.model;
        let restoring = model.read(cx).clipboard_restoring;
        Some(
            row()
                .flex_wrap()
                .child(
                    command("restore-clipboard", "恢复划词前的剪贴板")
                        .disabled(restoring)
                        .on_click(action(model, GlosynApp::recover_clipboard)),
                )
                .child(
                    command("keep-clipboard", "保留当前内容")
                        .disabled(restoring)
                        .on_click(action(model, GlosynApp::discard_clipboard_backup)),
                ),
        )
    }

    fn bubble_header(&self, cx: &Context<Self>) -> Div {
        let model = &self.model;
        let m = model.read(cx);
        let opts = |auto: bool| {
            auto.then_some("auto".to_owned())
                .into_iter()
                .chain(languages::list())
                .map(|l| (l.clone(), languages::name(&l).to_owned()))
                .collect()
        };
        let source = if m.bubble.source_lang == "auto" {
            if m.bubble.source_mixed {
                "自动（混合）".to_owned()
            } else if m.bubble.detected.is_empty() {
                "自动检测".to_owned()
            } else {
                format!("自动（{}）", languages::short_name(&m.bubble.detected))
            }
        } else {
            languages::short_name(&m.bubble.source_lang).to_owned()
        };
        let route = row()
            .gap_0()
            .h(rems(2.1))
            .flex_shrink_0()
            .items_center()
            .px_1()
            .rounded(px(8.))
            .bg(cx.theme().secondary)
            .border_1()
            .border_color(cx.theme().border)
            .child(choice(
                command("source-language", source).min_w(rems(5.7)).px_2(),
                opts(true),
                m.bubble.source_lang.clone(),
                model,
                GlosynApp::set_source_language,
            ))
            .child(
                tool("swap", "arrow-left-right", "交换语言").on_click(action(model, |m| {
                    m.swap_languages();
                })),
            )
            .child(choice(
                command(
                    "target-language",
                    languages::short_name(&m.bubble.target_lang),
                )
                .min_w(rems(5.4))
                .px_2(),
                opts(false),
                m.bubble.target_lang.clone(),
                model,
                GlosynApp::set_target_language,
            ));
        let toolbar = row()
            .flex_shrink_0()
            .gap(px(3.))
            .ml_auto()
            .child(
                command("services", m.settings.services.enabled.len().to_string())
                    .icon(Icon::empty().path("icons/sliders-horizontal.svg"))
                    .selected(m.bubble.show_services)
                    .on_click(action(model, |m| {
                        m.bubble.show_services = !m.bubble.show_services;
                        m.bubble.show_history = false;
                    })),
            )
            .child(
                toggle_tool(
                    "history",
                    m.bubble.show_history,
                    ("clock", "本地历史与生词本"),
                    ("book-open", "收起历史与生词本"),
                    cx,
                )
                .on_click(action(model, |m| {
                    m.bubble.show_history = !m.bubble.show_history;
                    m.bubble.show_services = false;
                })),
            )
            .when(m.bubble.cards.iter().any(|c| !c.is_suppressed()), |r| {
                r.child(
                    tool("minimal", "minimize-2", "收起为极简浮窗")
                        .on_click(action(model, GlosynApp::collapse_bubble_to_minimal)),
                )
            })
            .child(
                pin(m.bubble.pinned, cx)
                    .on_click(action(model, |m| m.bubble.pinned = !m.bubble.pinned)),
            )
            .child(
                tool("settings", "settings", "偏好设置")
                    .on_click(action(model, GlosynApp::open_settings)),
            )
            .child(tool("close", "x", "隐藏窗口").on_click(action(model, GlosynApp::request_hide)));
        row()
            .flex_wrap()
            .gap_1()
            .child(
                row()
                    .flex_shrink_0()
                    .gap_2()
                    .child(
                        div()
                            .child(style::logo(m.dark, 20.))
                            .window_control_area(WindowControlArea::Drag),
                    )
                    .child(route),
            )
            .child(drag_gap().min_w(px(8.)))
            .child(toolbar)
    }

    fn update_status(&self, cx: &Context<Self>) -> Div {
        use crate::updater::UpdateState;
        let m = self.model.read(cx);
        let bar = row().px_3().py_1().text_xs();
        match &m.update_state {
            UpdateState::Available(info)
                if m.dismissed_update_tag.as_deref() != Some(&info.tag)
                    && info.asset_url.is_some() =>
            {
                let tag = info.tag.clone();
                let info = info.clone();
                bar.child(style::dot(cx.theme().success))
                    .child(format!("发现新版本 {}", info.tag))
                    .child(div().flex_1())
                    .child(
                        command("release-notes", "更新日志")
                            .ghost()
                            .on_click(action(&self.model, GlosynApp::open_settings_about)),
                    )
                    .child(
                        command("install", "立即更新").on_click(action(&self.model, move |m| {
                            m.start_update_download(info.clone(), true)
                        })),
                    )
                    .child(
                        tool("dismiss", "x", "本次暂不提示")
                            .on_click(action(&self.model, move |m| {
                                m.dismissed_update_tag = Some(tag.clone())
                            })),
                    )
            }
            UpdateState::Failed {
                info: Some(info),
                staged: Some(_),
                ..
            } => bar
                .child(style::dot(cx.theme().danger))
                .child(format!("{} 安装未完成", info.tag))
                .child(div().flex_1())
                .child(
                    command("retry-install-bar", "重试安装")
                        .on_click(action(&self.model, GlosynApp::retry_install_update)),
                ),
            UpdateState::Downloading { progress, .. } => bar
                .child(crate::updater::format_download_status(progress, true))
                .child(div().flex_1())
                .child(
                    command("cancel-dl", "取消")
                        .on_click(action(&self.model, |m| m.cancel_update_download())),
                ),
            UpdateState::ReadyToRestart { info, staged } => {
                let label = if staged.needs_elevation {
                    format!("新版本 {} 已就绪（需管理员确认）", info.tag)
                } else {
                    format!("新版本 {} 已就绪", info.tag)
                };
                bar.child(style::dot(cx.theme().success))
                    .child(label)
                    .child(div().flex_1())
                    .child(
                        command("restart", "重启更新")
                            .on_click(action(&self.model, |m| m.apply_ready_update(false))),
                    )
            }
            UpdateState::SavingHistory { .. } => bar.child("正在保存历史…"),
            UpdateState::Installing => bar.child("正在安装更新…"),
            UpdateState::Restarting => bar.child("正在重启…"),
            _ => div(),
        }
    }

    fn result_cards(&self, cx: &Context<Self>) -> Div {
        let model = self.model.clone();
        let m = model.read(cx);
        let mut content = v_flex().gap_2();
        let primary = m.primary_card().map(|c| c.service);
        let multiple = m
            .bubble
            .cards
            .iter()
            .filter(|c| !c.is_suppressed() && c.service != crate::translate::Service::Dictionary)
            .count()
            > 1;
        for card in m.bubble.cards.iter().filter(|c| !c.is_suppressed()) {
            let svc = card.service;
            let derived = self.result_text.get(svc).expect("current card text");
            let id = svc.name();
            let mut head = row()
                .child(style::dot(style::service_color(svc)))
                .child(
                    tool(
                        format!("fold-{id}"),
                        if card.collapsed {
                            "chevron-right"
                        } else {
                            "chevron-down"
                        },
                        "展开或折叠",
                    )
                    .on_click(action(&model, move |m| {
                        if let Some(c) = m.bubble.cards.iter_mut().find(|c| c.service == svc) {
                            c.collapsed = !c.collapsed;
                        }
                    })),
                )
                .child(title(svc.label(&m.settings.services).to_owned()))
                .when(
                    multiple && card.complete() && svc != crate::translate::Service::Dictionary,
                    |r| {
                        let selected = primary == Some(svc);
                        r.child(
                            command(
                                format!("primary-{id}"),
                                if selected { "首选" } else { "设为首选" },
                            )
                            .selected(selected)
                            .on_click(action(&model, move |m| m.choose_primary(svc))),
                        )
                    },
                )
                .child(div().flex_1())
                .when_some(card.elapsed, |r, t| {
                    r.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("{} ms", t.as_millis())),
                    )
                })
                .child(speak_button(
                    format!("speak-{id}"),
                    derived.plain.clone(),
                    VoiceAccent::Auto,
                    m,
                ))
                .when(card.complete(), |r| {
                    r.child(result_copy_button(
                        &model,
                        format!("copy-{id}"),
                        derived.clone(),
                        Anchor::TopRight,
                    ))
                });
            if card.streaming || !card.finished {
                head = head.child(
                    tool(format!("stop-{id}"), "square", "停止")
                        .on_click(action(&model, move |m| m.stop_card(svc))),
                );
            } else if svc != crate::translate::Service::SavedResult {
                head = head.child(
                    tool(format!("retry-{id}"), "rotate-cw", "重新翻译")
                        .on_click(action(&model, move |m| m.retry_card(svc))),
                );
            }
            let mut body = style::surface(cx)
                .flex()
                .flex_col()
                .px(px(13.))
                .gap_1()
                .py_2()
                .child(head);
            if !card.collapsed {
                if let Some(err) = &card.error {
                    body = body.child(div().text_color(cx.theme().danger).child(err.clone()));
                    if err.starts_with("未配置") || err.contains("凭据") {
                        body =
                            body.child(command(format!("configure-{id}"), "去配置").on_click(
                                action(&model, move |m| m.open_settings_for_service(svc)),
                            ));
                    } else if err != "已停止生成" {
                        body = body.child(
                            command(format!("retry-error-{id}"), "重试")
                                .on_click(action(&model, move |m| m.retry_card(svc))),
                        );
                    }
                }
                if !card.text.is_empty()
                    && (svc != crate::translate::Service::Dictionary || card.dictionary.is_none())
                {
                    body = body.child(div().w_full().min_w_0().text_size(rems(15. / 14.)).child(
                        markdown::render_result(&format!("result-{id}"), derived, cx),
                    ));
                }
                if let Some(d) = &card.dictionary {
                    body = body.child(self.dictionary(&id, d, cx));
                } else if card.text.is_empty() && !card.finished {
                    body = body.child(
                        div()
                            .text_color(cx.theme().muted_foreground)
                            .child("正在翻译…"),
                    );
                }
            }
            if !card.collapsed
                && !card.streaming
                && naming::is_identifier_like(&card.text)
                && !naming::same_words(&m.bubble.source, &card.text)
            {
                body = body.child(
                    div()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .bg(cx.theme().sidebar)
                        .child(naming_buttons(
                            &model,
                            &id,
                            &card.text,
                            &m.settings.copy_formats,
                        )),
                );
            }
            content = content.child(body);
        }
        content
    }

    fn dictionary(&self, prefix: &str, d: &DictionaryEntry, cx: &Context<Self>) -> Div {
        let m = self.model.read(cx);
        let mut out = v_flex().gap_1();
        let mut head = row().flex_wrap().child(title(d.headword.clone()));
        for (key, label, phonetic, accent) in [
            ("us", "美", &d.us_phonetic, VoiceAccent::Us),
            ("uk", "英", &d.uk_phonetic, VoiceAccent::Uk),
        ] {
            if !phonetic.is_empty() {
                head = head.child(
                    speak_button(format!("{prefix}-{key}"), d.headword.clone(), accent, m)
                        .label(format!("{label} /{phonetic}/"))
                        .secondary(),
                );
            }
        }
        if d.uk_phonetic.is_empty() && d.us_phonetic.is_empty() && !d.phonetic.is_empty() {
            head = head.child(
                speak_button(
                    format!("{prefix}-ipa"),
                    d.headword.clone(),
                    VoiceAccent::Auto,
                    m,
                )
                .label(format!("/{}/", d.phonetic))
                .secondary(),
            );
        }
        if let Some(lemma) = &d.base_lemma {
            head = head.child(
                div()
                    .px_1()
                    .rounded(px(4.))
                    .text_xs()
                    .bg(cx.theme().accent)
                    .text_color(cx.theme().accent_foreground)
                    .child(format!("原型 {lemma}")),
            );
        }
        out = out.child(head);
        let compact = self.mode == Mode::Minimal;
        for (i, p) in d
            .resolved_pos_items()
            .iter()
            .take(if compact { 5 } else { usize::MAX })
            .enumerate()
        {
            let id = format!("{prefix}-{}-{i}", d.headword);
            let entries = p.resolved_senses();
            let expanded = self.expanded_senses.contains(&id);
            let label = crate::translate::pos_chinese_label(&p.pos);
            if entries.len() > 1 && !p.pos.is_empty() {
                out = out.child(
                    row().child(pos_badge(&p.pos, cx)).child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(label),
                    ),
                );
            }
            for (j, sense) in entries
                .iter()
                .take(if expanded || m.settings.dict_sense_limit == 0 {
                    usize::MAX
                } else {
                    m.settings.dict_sense_limit
                })
                .enumerate()
            {
                let mut line = row().items_start();
                if entries.len() > 1 {
                    line = line.child(
                        div()
                            .px_1()
                            .text_xs()
                            .rounded(px(4.))
                            .bg(cx.theme().secondary)
                            .child((j + 1).to_string()),
                    );
                } else if !p.pos.is_empty() {
                    line = line.child(pos_badge(&p.pos, cx));
                }
                if !sense.detail_pos.is_empty() {
                    line = line.child(pos_badge(&sense.detail_pos, cx));
                }
                line = line.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(text(format!("{id}-{j}"), sense.meaning.clone())),
                );
                if !compact && (!sense.example_en.is_empty() || !sense.example_zh.is_empty()) {
                    let tag = format!("{id}-ex-{j}");
                    let show = self.expanded_senses.contains(&tag);
                    line = line.child(
                        command(tag.clone(), if show { "收起例句" } else { "例句" })
                            .ghost()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !this.expanded_senses.remove(&tag) {
                                    this.expanded_senses.insert(tag.clone());
                                }
                                cx.notify();
                            })),
                    );
                    out = out.child(line);
                    if show {
                        out =
                            out.child(div().pl_3().text_color(cx.theme().muted_foreground).child(
                                format!(
                                    "{}\n{}",
                                    sense.example_en.replace("<b>", "").replace("</b>", ""),
                                    sense.example_zh
                                ),
                            ));
                    }
                } else {
                    out = out.child(line);
                }
            }
            if m.settings.dict_sense_limit > 0 && entries.len() > m.settings.dict_sense_limit {
                out = out.child(
                    command(
                        id.clone(),
                        if expanded {
                            "收起释义".into()
                        } else {
                            format!(
                                "更多释义（{}）",
                                entries.len() - m.settings.dict_sense_limit
                            )
                        },
                    )
                    .ghost()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.expanded_senses.remove(&id) {
                            this.expanded_senses.insert(id.clone());
                        }
                        cx.notify();
                    })),
                );
            }
        }
        let mut forms = row().flex_wrap().child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child("词形"),
        );
        for (i, (label, val)) in d.word_forms.iter().enumerate() {
            let val = val.clone();
            forms = forms.child(
                command(format!("{prefix}-form-{i}"), format!("{label} · {val}"))
                    .tooltip("复制词形")
                    .on_click(action(&self.model, move |m| {
                        m.copy_text(&val, "词形已复制")
                    })),
            );
        }
        if !d.word_forms.is_empty() {
            out = out.child(forms.border_t_1().border_color(cx.theme().border).pt_1());
        }
        if !d.derivatives.is_empty() {
            out = out.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("同根词"),
            );
        }
        for (i, (pos, desc)) in d.derivatives.iter().enumerate() {
            let (word, gloss) = desc.split_once(char::is_whitespace).unwrap_or((desc, ""));
            let word = word.to_owned();
            out = out.child(
                row()
                    .flex_wrap()
                    .when(!pos.is_empty(), |r| r.child(pos_badge(pos, cx)))
                    .child(
                        command(format!("{prefix}-word-{i}"), word.clone())
                            .on_click(action(&self.model, move |m| {
                                m.open_with_text(word.clone(), m.mode == Mode::Minimal)
                            })),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(gloss.trim().to_owned()),
                    ),
            );
        }
        out
    }

    fn history(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let model = self.model.clone();
        let m = model.read(cx);
        let starred = m.bubble.history_starred_only;
        let query = m.bubble.history_query.clone();
        let store = Arc::clone(&m.history);
        let row_height = 44. * m.active_ui_scale();
        self.history_list.filter(&store, &query, starred);
        let search = self.field(
            "history-filter".into(),
            query,
            FieldKind::Text("搜索原文或译文"),
            window,
            cx,
            |m, v| m.bubble.history_query = v,
        );
        let out = v_flex()
            .gap_1()
            .child(
                row()
                    .child(
                        command("recent", format!("历史 {}", store.entries.len()))
                            .selected(!starred)
                            .on_click(action(&model, |m| m.bubble.history_starred_only = false)),
                    )
                    .child(
                        command(
                            "stars",
                            format!("生词本 {}", self.history_list.starred_count),
                        )
                        .icon(Icon::empty().path(if starred {
                            "icons/star-filled.svg"
                        } else {
                            "icons/star.svg"
                        }))
                        .selected(starred)
                        .on_click(action(&model, |m| m.bubble.history_starred_only = true)),
                    )
                    .child(div().flex_1())
                    .child(
                        tool("export", "download", "导出生词本")
                            .on_click(action(&model, GlosynApp::export_vocabulary)),
                    )
                    .child(
                        tool("clear-history", "list-x", "清空未收藏历史").on_click(action(
                            &model,
                            |m| {
                                m.clear_unstarred_history();
                            },
                        )),
                    ),
            )
            .child(search);
        let indices = Rc::clone(&self.history_list.indices);
        let count = indices.len();
        if count == 0 {
            return out.child(
                div()
                    .py_2()
                    .text_color(cx.theme().muted_foreground)
                    .child("暂无记录"),
            );
        }
        out.child(
            uniform_list("history-rows", count, move |range, _, cx| {
                range
                    .map(|i| history_row(&model, &store, indices[i], row_height, cx))
                    .collect()
            })
            .track_scroll(&self.history_list.scroll)
            .h(px(row_height * count.min(3) as f32))
            .w_full(),
        )
    }

    #[cfg(test)]
    pub(crate) fn history_scroll(&self) -> ScrollHandle {
        self.history_list.scroll.0.borrow().base_handle.clone()
    }
}

fn naming_buttons(model: &Entity<GlosynApp>, prefix: &str, source: &str, styles: &[String]) -> Div {
    let candidates = naming::format_candidates(source, styles);
    if candidates.is_empty() {
        return div();
    }
    let mut items = row().flex_wrap().child(div().text_xs().child("命名转换"));
    for (style, value) in candidates {
        let preview = value.clone();
        items = items.child(
            div()
                .id(format!("{prefix}-preview-{style}"))
                .tooltip(move |w, cx| {
                    let width = (w.viewport_size().width - px(24.)).clamp(px(1.), px(320.));
                    gpui_kit::component::tooltip::Tooltip::new(preview.clone())
                        .max_w(width)
                        .whitespace_normal()
                        .build(w, cx)
                })
                .child(
                    command(format!("{prefix}-name-{style}"), naming::label(&style)).on_click(
                        action(model, move |m| m.copy_text(&value, "已复制转换结果")),
                    ),
                ),
        );
    }
    items
}
