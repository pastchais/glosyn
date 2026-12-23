mod bubble;
mod markdown;
mod settings;
mod snip;
pub(crate) mod style;

pub(crate) use markdown::plain_text;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::{
    app::{GlosynApp, Mode},
    config,
};
use gpui_kit::{
    component::{
        button::*,
        input::{Input, InputEvent, InputState, Textarea, TextareaState},
        menu::{DropdownMenu, PopupMenuItem},
        *,
    },
    prelude::FluentBuilder,
    *,
};

pub struct Panel {
    model: Entity<GlosynApp>,
    mode: Mode,
    mini_drag_from_bar: bool,
    focus: FocusHandle,
    composer: Option<Entity<TextareaState>>,
    replacement_editor: Option<ReplacementEditor>,
    compare_run: Option<u64>,
    fields: HashMap<String, (Entity<InputState>, Subscription, bool)>,
    textareas: HashMap<String, (Entity<TextareaState>, Subscription)>,
    expanded_senses: HashSet<String>,
    expanded_release_notes: bool,
    history_list: bubble::HistoryList,
    result_text: markdown::ResultTextCache,
    screenshot: Option<Arc<RenderImage>>,
    settings_scroll: HashMap<crate::app::SettingsTab, ScrollHandle>,
    _subscriptions: Vec<Subscription>,
}

struct ReplacementEditor {
    key: (u64, crate::translate::Service),
    input: Entity<TextareaState>,
}

enum FieldKind<'a> {
    Text(&'a str),
    Multiline(&'a str),
    Secret(&'a str, bool),
}

fn composing<T: EntityInputHandler + 'static>(
    editor: &Entity<T>,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    editor.update(cx, |input, cx| {
        input.marked_text_range(window, cx).is_some()
    })
}

impl Panel {
    #[cfg(test)]
    pub(crate) fn composer_for_test(&self) -> Entity<TextareaState> {
        self.composer.clone().unwrap()
    }

    #[cfg(test)]
    pub(crate) fn replacement_editor_for_test(&self) -> Option<Entity<TextareaState>> {
        self.replacement_editor
            .as_ref()
            .map(|editor| editor.input.clone())
    }

    pub fn new(model: Entity<GlosynApp>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mode = model.read(cx).mode;
        let focus = cx.focus_handle();
        if mode != Mode::Badge {
            focus.focus(window, cx);
        }
        let panel = cx.weak_entity();
        let owner = window.window_handle();
        let mut subscriptions = vec![
            cx.intercept_keystrokes({
                move |event, win, cx| {
                    if win.window_handle() == owner {
                        let _ = panel.update(cx, |panel, cx| panel.key_down(event, win, cx));
                    }
                }
            }),
            cx.observe_in(&model, window, |this, _, win, cx| {
                let m = this.model.read(cx);
                if m.mode != this.mode {
                    return;
                }
                if this
                    .replacement_editor
                    .as_ref()
                    .is_some_and(|editor| Some(editor.key) != m.replacement_key())
                {
                    this.replacement_editor = None;
                    this.focus.focus(win, cx);
                }
                let m = this.model.read(cx);
                if this.mode == Mode::Settings
                    && m.settings_ui.as_ref().is_some_and(|s| s.confirm_discard)
                {
                    this.confirm_settings_close(win, cx);
                }
                if let Some(editor) = &this.composer {
                    if editor.read(cx).value().as_ref()
                        != this.model.read(cx).bubble.source.as_str()
                        && !composing(editor, win, cx)
                    {
                        let source = this.model.read(cx).bubble.source.clone();
                        editor.update(cx, |input, c| input.set_value(source, win, c));
                    }
                    if this.model.read(cx).bubble.focus_composer {
                        this.model
                            .update(cx, |m, _| m.bubble.focus_composer = false);
                        editor.focus_handle(cx).focus(win, cx);
                    }
                }
                cx.notify();
            }),
            cx.observe_window_activation(window, {
                let model = model.clone();
                move |_, win, cx| {
                    model.update(cx, |m, _| {
                        if m.mode == mode {
                            m.activation_changed(win.is_window_active());
                        }
                    })
                }
            }),
        ];
        let composer = (mode == Mode::Bubble).then(|| {
            let value = model.read(cx).bubble.source.clone();
            let input = cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(2, 5)
                    .placeholder("输入或粘贴要翻译的文字…")
                    .default_value(value)
            });
            // GPUI updates marked text without emitting InputEvent::Change.
            subscriptions.push(cx.observe_in(&input, window, |this, input, window, cx| {
                let marked = composing(&input, window, cx);
                if this.model.read(cx).bubble.composing != marked {
                    this.model.update(cx, |m, _| {
                        m.bubble.composing = marked;
                        if !marked && m.bubble.dirty {
                            m.bubble.last_edit = Some(std::time::Instant::now());
                        }
                        m.wake.send();
                    });
                }
            }));
            subscriptions.push(cx.subscribe_in(
                &input,
                window,
                |this, input, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::Change) {
                        let value = input.read(cx).value().to_string();
                        this.model.update(cx, |m, _| {
                            if value != m.bubble.source {
                                m.on_source_edited(value);
                                m.wake.send();
                            }
                        });
                    }
                },
            ));
            if model.read(cx).bubble.focus_composer {
                model.update(cx, |m, _| m.bubble.focus_composer = false);
                input.focus_handle(cx).focus(window, cx);
            }
            input
        });
        let screenshot = if mode == Mode::Snip {
            model
                .read(cx)
                .snip
                .screenshot
                .as_ref()
                .map(|s| snip::display_image(&s.image))
        } else {
            None
        };
        Self {
            model,
            mode,
            mini_drag_from_bar: false,
            focus,
            composer,
            replacement_editor: None,
            compare_run: None,
            fields: HashMap::new(),
            textareas: HashMap::new(),
            expanded_senses: HashSet::new(),
            expanded_release_notes: false,
            history_list: bubble::HistoryList::default(),
            result_text: markdown::ResultTextCache::default(),
            screenshot,
            settings_scroll: HashMap::new(),
            _subscriptions: subscriptions,
        }
    }

    fn field(
        &mut self,
        key: String,
        value: String,
        kind: FieldKind<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
        set: impl Fn(&mut GlosynApp, String) + 'static,
    ) -> AnyElement {
        let hint = match kind {
            FieldKind::Text(h) | FieldKind::Multiline(h) | FieldKind::Secret(h, _) => h,
        };
        let masked = matches!(kind, FieldKind::Secret(_, true));
        if matches!(kind, FieldKind::Multiline(_)) {
            let (editor, _) = self.textareas.entry(key).or_insert_with(|| {
                let editor = cx.new(|c| {
                    TextareaState::new(window, c)
                        .auto_grow(hint.lines().count().max(2), 6)
                        .soft_wrap(true)
                        .placeholder(hint.to_owned())
                        .default_value(value.clone())
                });
                let sub = cx.subscribe_in(
                    &editor,
                    window,
                    move |this, input, event: &InputEvent, _, cx| {
                        if matches!(event, InputEvent::Change) {
                            let v = input.read(cx).value().to_string();
                            this.model.update(cx, |m, _| {
                                set(m, v);
                                m.wake.send();
                            });
                        }
                    },
                );
                (editor, sub)
            });
            if editor.read(cx).value().as_ref() != value.as_str() && !composing(editor, window, cx)
            {
                editor.update(cx, |s, c| s.set_value(value, window, c));
            }
            return Textarea::new(editor).small().w_full().into_any_element();
        }
        let (editor, _, was_masked) = self.fields.entry(key).or_insert_with(|| {
            let editor = cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(masked)
                    .placeholder(hint.to_owned())
                    .default_value(value.clone())
            });
            let sub = cx.subscribe_in(
                &editor,
                window,
                move |this, input, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::Change) {
                        let value = input.read(cx).value().to_string();
                        this.model.update(cx, |m, _| {
                            set(m, value);
                            m.wake.send();
                        });
                    }
                },
            );
            (editor, sub, masked)
        });
        if editor.read(cx).value().as_ref() != value.as_str() && !composing(editor, window, cx) {
            editor.update(cx, |s, c| s.set_value(value, window, c));
        }
        if *was_masked != masked {
            editor.update(cx, |s, c| s.set_masked(masked, window, c));
            *was_masked = masked;
        }
        Input::new(editor).small().into_any_element()
    }

    fn start_editing_replacement(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let m = self.model.read(cx);
        let (Some(key), Some(value)) = (m.replacement_key(), m.replacement_text()) else {
            return;
        };
        let value = value.to_owned();
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 6)
                .soft_wrap(true)
                .default_value(value)
        });
        input.focus_handle(cx).focus(window, cx);
        self.replacement_editor = Some(ReplacementEditor { key, input });
        cx.notify();
    }

    fn finish_editing_replacement(
        &mut self,
        save: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = &self.replacement_editor else {
            return;
        };
        if save {
            let value = editor.input.read(cx).value().to_string();
            if value.trim().is_empty() {
                self.model.update(cx, |m, _| {
                    m.notify("请输入替换内容".into(), true);
                    m.wake.send();
                });
                return;
            }
            self.model.update(cx, |m, _| {
                m.edit_replacement(editor.key, value);
                m.wake.send();
            });
        }
        self.replacement_editor = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn key_down(&mut self, event: &KeystrokeEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.input_preference == InputPreference::CharacterInput {
            return;
        }
        let key = &event.keystroke;
        if matches!(key.key.as_str(), "enter" | "escape")
            && (self
                .composer
                .iter()
                .chain(self.replacement_editor.iter().map(|editor| &editor.input))
                .chain(self.textareas.values().map(|(e, _)| e))
                .any(|e| e.focus_handle(cx).is_focused(window) && composing(e, window, cx))
                || self.fields.values().any(|(e, _, _)| {
                    e.focus_handle(cx).is_focused(window) && composing(e, window, cx)
                }))
        {
            // The editor's Escape action clears the marked range before raw key listeners run.
            cx.stop_propagation();
            return;
        }
        if window.has_active_dialog(cx) {
            return;
        }
        if self.replacement_editor.is_some() {
            let save = key.key == "enter" && key.modifiers.control;
            if save || key.key == "escape" {
                self.finish_editing_replacement(save, window, cx);
                window.prevent_default();
                cx.stop_propagation();
            }
            return;
        }
        // Let the open menu confirm or dismiss before the panel handles the same keys.
        if matches!(key.key.as_str(), "enter" | "escape")
            && (event
                .context_stack
                .iter()
                .any(|context| context.contains("PopupMenu"))
                || (self.mode == Mode::Minimal
                    && self.model.read(cx).replacing()
                    && !self.focus.is_focused(window)))
        {
            return;
        }
        if key.key == "escape" && cx.stop_active_drag(window) {
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        let combo = combo_text(key);
        let focused_composer = self
            .composer
            .as_ref()
            .is_some_and(|i| i.focus_handle(cx).is_focused(window));
        let handled = self.model.update(cx, |m, _| {
            if let Some(s) = &mut m.settings_ui
                && let Some(id) = s.recording.clone()
                && m.mode == Mode::Settings
            {
                if key.key == "escape" {
                    s.recording = None;
                } else if key.key == "backspace" || key.key == "delete" {
                    if let Some(v) = s.draft.hotkeys.raw_combo_mut(&id) {
                        v.clear();
                    }
                    s.recording = None;
                } else if let Some(combo) = combo {
                    if let Some(v) = s.draft.hotkeys.raw_combo_mut(&id) {
                        *v = combo;
                    }
                    s.recording = None;
                }
                m.wake.send();
                return true;
            }
            if key.key == "escape" {
                if m.mode == Mode::Bubble && (m.bubble.show_history || m.bubble.show_services) {
                    m.bubble.show_history = false;
                    m.bubble.show_services = false;
                } else {
                    m.close_panel();
                }
            } else if m.mode == Mode::Snip
                && key.key == "tab"
                && key.modifiers == Modifiers::default()
            {
                m.toggle_snip_capture_mode();
            } else if m.mode == Mode::Settings && key.modifiers.control && key.key == "s" {
                if m.settings_ui
                    .as_ref()
                    .is_some_and(|s| s.has_unsaved_changes())
                {
                    m.save_settings();
                }
            } else if !matches!(m.mode, Mode::Bubble | Mode::Minimal) {
                return false;
            } else if m.mode == Mode::Bubble
                && focused_composer
                && key.key == "enter"
                && !key.modifiers.shift
                && !key.modifiers.alt
                && !key.modifiers.platform
                && (key.modifiers.control || !m.settings.hotkeys.app.submit_with_ctrl_enter)
            {
                m.submit();
            } else if key.key == "tab"
                && m.mode == Mode::Minimal
                && m.replacing()
                && key.modifiers == Modifiers::default()
            {
                m.toggle_replacement_target();
            } else if key.key == "enter" && m.mode == Mode::Minimal {
                if m.replacing() {
                    if key.modifiers == Modifiers::default() {
                        m.accept_replacement();
                    }
                } else if m.minimal.ocr_text.is_some() {
                    m.copy_ocr_text();
                } else {
                    m.expand_minimal_to_bubble();
                }
            } else if let Some(combo) = combo {
                let hk = &m.settings.hotkeys;
                let same =
                    |s: Option<&str>| s.is_some_and(|s| crate::app::same_shortcut(s, &combo));
                if same(hk.active_combo(config::HK_APP_PIN)) {
                    if m.mode == Mode::Minimal {
                        m.minimal.pinned = !m.minimal.pinned;
                    } else {
                        m.bubble.pinned = !m.bubble.pinned;
                    }
                } else if same(hk.active_combo(config::HK_APP_HISTORY)) {
                    if m.mode == Mode::Minimal {
                        m.expand_minimal_to_bubble();
                    }
                    m.bubble.show_history = !m.bubble.show_history;
                } else {
                    let mut cards = m.bubble.cards.iter().filter(|c| !c.is_suppressed());
                    let primary = same(hk.active_combo(config::HK_APP_COPY_PRIMARY));
                    if primary && m.mode == Mode::Minimal && m.minimal.ocr_text.is_some() {
                        m.copy_ocr_text();
                        m.wake.send();
                        return true;
                    }
                    let text = if primary {
                        m.primary_text()
                    } else if let Some(n) = (1..=9).find(|n| same(hk.numbered_copy(*n).as_deref()))
                    {
                        cards.nth(n - 1).filter(|c| c.complete()).and_then(|c| {
                            if m.replacing() {
                                m.replacement_candidate_text(c.service)
                            } else {
                                Some(c.text.as_str())
                            }
                        })
                    } else {
                        return false;
                    };
                    if let Some(text) = text {
                        let text = if m.replacing() {
                            text.to_owned()
                        } else {
                            plain_text(text)
                        };
                        m.copy_text(&text, "译文已复制");
                    } else {
                        m.notify(m.unavailable_result().into(), false);
                    }
                }
            } else {
                return false;
            }
            m.wake.send();
            true
        });
        if handled {
            window.prevent_default();
            cx.stop_propagation();
        }
    }
}

fn combo_text(key: &Keystroke) -> Option<String> {
    let mut parts = Vec::new();
    if key.modifiers.control {
        parts.push("Ctrl");
    }
    if key.modifiers.alt {
        parts.push("Alt");
    }
    if key.modifiers.shift {
        parts.push("Shift");
    }
    if key.modifiers.platform {
        parts.push("Win");
    }
    if parts.is_empty() || key.key.is_empty() {
        return None;
    }
    let last = key.key.to_ascii_uppercase();
    parts.push(&last);
    Some(parts.join("+"))
}

fn action(
    model: &Entity<GlosynApp>,
    f: impl Fn(&mut GlosynApp) + 'static,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let model = model.clone();
    move |_, _, cx| {
        model.update(cx, |m, _| {
            f(m);
            m.wake.send();
        })
    }
}

fn tool(id: impl Into<ElementId>, icon: &'static str, label: &'static str) -> Button {
    Button::new(id)
        .ghost()
        .small()
        .icon(Icon::empty().path(format!("icons/{icon}.svg")))
        .tooltip(label)
}

fn command(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    Button::new(id).small().label(label)
}
fn row() -> Div {
    h_flex().gap_1().items_center()
}

fn drag_gap() -> Div {
    div()
        .flex_1()
        .h(px(24.))
        .window_control_area(WindowControlArea::Drag)
}
fn toggle_tool(
    id: impl Into<ElementId>,
    active: bool,
    off: (&'static str, &'static str),
    on: (&'static str, &'static str),
    cx: &App,
) -> Button {
    let (icon, label) = if active { on } else { off };
    tool(id, icon, label)
        .accessibility_label(label)
        .selected(active)
        .toggled(active)
        .when(active, |b| {
            b.bg(cx.theme().accent)
                .text_color(cx.theme().accent_foreground)
        })
}
fn pin(pinned: bool, cx: &App) -> Button {
    toggle_tool(
        "pin",
        pinned,
        ("pin", "固定窗口"),
        ("pin-filled", "取消固定"),
        cx,
    )
}
fn favorite(id: impl Into<ElementId>, starred: bool, cx: &App) -> Button {
    toggle_tool(
        id,
        starred,
        ("star", "收藏至生词本"),
        ("star-filled", "从生词本移除"),
        cx,
    )
}
fn star(model: &Entity<GlosynApp>, m: &GlosynApp, cx: &App) -> Button {
    favorite(
        "star",
        m.history
            .is_starred(&m.bubble.source, &m.bubble.target_lang),
        cx,
    )
    .on_click(action(model, GlosynApp::toggle_current_star))
}
fn title(text: impl Into<SharedString>) -> Div {
    div().font_weight(FontWeight::SEMIBOLD).child(text.into())
}
fn copy_button(
    model: &Entity<GlosynApp>,
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
) -> Button {
    let text = text.into();
    tool(id, "copy", "复制")
        .disabled(text.is_empty())
        .on_click(action(model, move |m| m.copy_text(&text, "已复制")))
}

fn notice(n: &crate::app::Notice, cx: &App) -> AnyElement {
    let color = if n.error {
        cx.theme().danger
    } else {
        cx.theme().success
    };
    let item = row()
        .min_w_0()
        .gap_2()
        .text_sm()
        .text_color(color)
        .child(style::dot(color))
        .child(div().min_w_0().child(n.text.clone()));
    if cx.reduce_motion() {
        return item.into_any_element();
    }
    item.with_animation(
        "notice-appear",
        Animation::new(cx.theme().motion.duration_fast),
        |d, progress| d.opacity(progress),
    )
    .into_any_element()
}
fn speak_button(
    id: String,
    text: impl Into<SharedString>,
    accent: crate::audio::VoiceAccent,
    m: &GlosynApp,
) -> Button {
    let text = text.into();
    let wake = m.wake.clone();
    let online = m.settings.online_pronunciation;
    tool(
        id.clone(),
        if crate::audio::is_playing(&id) {
            "square"
        } else {
            "volume-2"
        },
        "朗读或停止",
    )
    .disabled(text.is_empty())
    .on_click(move |_, _, _| {
        crate::audio::toggle_speak(&id, text.to_string(), accent, online, wake.clone())
    })
}

fn choice(
    trigger: Button,
    values: Vec<(String, String)>,
    selected: String,
    model: &Entity<GlosynApp>,
    set: impl Fn(&mut GlosynApp, &str) + 'static,
) -> impl IntoElement {
    let set = std::rc::Rc::new(set);
    let model = model.clone();
    trigger
        .ghost()
        .dropdown_caret(true)
        .dropdown_menu(move |mut menu, _, _| {
            for (key, label) in &values {
                let setter = set.clone();
                let value = key.clone();
                menu = menu.item(
                    PopupMenuItem::new(label.clone())
                        .checked(key == &selected)
                        .on_click(action(&model, move |m| setter(m, &value))),
                );
            }
            menu.scrollable(true)
        })
}

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mode = self.mode;
        let scale = self.model.read(cx).active_ui_scale();
        let inner = match mode {
            Mode::Badge => div()
                .id("badge")
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .child(style::logo(self.model.read(cx).dark, 22.))
                .on_click(action(&self.model, GlosynApp::activate_selection_badge))
                .into_any_element(),
            Mode::Settings => self.settings(window, cx).into_any_element(),
            Mode::Bubble | Mode::Minimal => self.translation(window, cx).into_any_element(),
            Mode::Snip => self.snip(window, cx).into_any_element(),
            Mode::Hidden => div().into_any_element(),
        };
        v_flex()
            .size_full()
            .overflow_hidden()
            .track_focus(&self.focus)
            .font(Font {
                fallbacks: Some(FontFallbacks::from_fonts(vec!["Microsoft YaHei".into()])),
                ..font(cx.theme().font_family.clone())
            })
            .text_size(px(13.5 * scale))
            .line_height(relative(1.4))
            .text_color(cx.theme().foreground)
            .bg(cx.theme().background)
            .when(mode == Mode::Badge, |d| d.items_center().justify_center())
            .child(inner)
    }
}
