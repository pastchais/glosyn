pub(super) mod actions;
mod bubble;
mod markdown;
mod onboarding;
pub(crate) mod pin_image;
mod settings;
mod snip;
pub(crate) mod style;
pub(crate) mod whats_new;

pub(crate) use markdown::plain_text;

fn naming_input(app: &GlosynApp) -> &str {
    if app.mode == Mode::Minimal
        && let Some(text) = app.minimal.ocr_text.as_deref()
    {
        return text;
    }
    &app.bubble.source
}

pub(crate) fn settings_proxy_status() -> String {
    settings::proxy_status_label()
}

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::{
    app::{GlosynApp, Mode},
    config, history, platform, screen,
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
    cheatsheet: Option<ShortcutSheet>,
    style_bar_expanded: bool,
    control_focus: std::cell::RefCell<HashMap<String, FocusHandle>>,
    snip_edit: snip::SnipEdit,
    focus: FocusHandle,
    composer: Option<Entity<TextareaState>>,
    replacement_editor: Option<ReplacementEditor>,
    term_editor: Option<bubble::TermEditor>,
    compare_run: Option<u64>,
    expanded_dock: Option<(u64, crate::translate::Service, bubble::DockPage)>,
    #[cfg(test)]
    pub(crate) dock_copy_bounds: std::rc::Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
    #[cfg(test)]
    pub(crate) naming_bounds: std::rc::Rc<std::cell::RefCell<Vec<Bounds<Pixels>>>>,
    fields: HashMap<String, (Entity<InputState>, Subscription, bool)>,
    textareas: HashMap<String, (Entity<TextareaState>, Subscription)>,
    expanded_senses: HashSet<String>,
    expanded_refine: Option<(crate::translate::Service, u64)>,
    expanded_release_notes: bool,
    update_advanced: bool,
    diagnostics_advanced: bool,
    expanded_custom_style: Option<uuid::Uuid>,
    expanded_scene_rule: Option<uuid::Uuid>,
    selected_card: Option<crate::translate::Service>,
    slash_index: usize,
    pending_cycle: Option<EngineCycle>,
    history_list: bubble::HistoryList,
    bilingual: bubble::BilingualView,
    resize_drag: Option<ResizeDrag>,
    result_text: markdown::ResultTextCache,
    merged_dictionary: std::cell::RefCell<actions::CardViewMemo<crate::translate::DictionaryEntry>>,
    screenshot: Option<Arc<RenderImage>>,
    magnifier: snip::MagnifierCache,
    settings_scenario: settings::Scenario,
    settings_scroll: HashMap<settings::ScrollSlot, ScrollHandle>,
    translation_scroll: ScrollHandle,
    whats_new_scroll: ScrollHandle,
    pending_compare_scroll: bool,
    suggestion_cache: Option<SuggestionCache>,
    dictionary_ready: bool,
    flashcard: Option<bubble::FlashcardSession>,
    flashcard_run: u64,
    _subscriptions: Vec<Subscription>,
}

struct ShortcutSheet {
    return_to: FocusHandle,
    close: FocusHandle,
    scroll: ScrollHandle,
}

struct SuggestionCache {
    key: String,
    dictionary_loaded: bool,
    completions: Vec<(String, String)>,
    suggestions: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ResizeSide {
    Left,
    Right,
}

#[derive(Clone, Copy)]
struct ResizeDrag {
    side: ResizeSide,
    /// Physical pixels per base (ui_scale = 1) width unit.
    unit: f32,
    mon_scale: f32,
    start_cursor_x: f32,
    start_left: f32,
    start_right: f32,
    start_top: f32,
    height: f32,
    start_width: f32,
    work_left: f32,
    work_right: f32,
    last_width: f32,
}

struct ReplacementEditor {
    key: (u64, crate::translate::Service),
    input: Entity<TextareaState>,
    _changes: Subscription,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FinishEdit {
    Discard,
    Save,
    Replace,
    Copy,
}

fn edit_shortcut(key: &Keystroke) -> Option<FinishEdit> {
    match key.key.as_str() {
        "escape" => Some(FinishEdit::Discard),
        "enter" if key.modifiers.control => Some(FinishEdit::Save),
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct EngineCycle {
    service: crate::translate::Service,
    run_id: u64,
    forward: bool,
}

impl EngineCycle {
    fn start(model: &GlosynApp, forward: bool) -> Option<Self> {
        if model.mode != Mode::Minimal
            || model.replacing()
            || model.minimal.ocr_text.is_some()
            || model.minimal.loading
            || model.minimal.recognizing
            || model.minimal.streaming
            || model.bubble.dirty
        {
            return None;
        }
        let card = model.primary_card()?;
        Some(Self {
            service: card.service,
            run_id: card.run_id,
            forward,
        })
    }

    fn target(&self, cards: &[crate::app::CardState]) -> Option<crate::translate::Service> {
        use crate::translate::Service;

        let current = cards
            .iter()
            .position(|card| card.service == self.service && card.run_id == self.run_id)?;
        (1..cards.len()).find_map(|step| {
            let offset = if self.forward {
                step
            } else {
                cards.len() - step
            };
            let card = &cards[(current + offset) % cards.len()];
            (card.complete() && !matches!(card.service, Service::Dictionary | Service::SavedResult))
                .then_some(card.service)
        })
    }
}

fn slash_suggestions(model: &GlosynApp) -> Vec<crate::slash::SlashSuggestion> {
    if !model.bubble.dirty || model.bubble.composing || model.bubble.local_ocr {
        return Vec::new();
    }
    crate::slash::suggestions(&model.bubble.source, &model.settings, 5)
}

fn move_slash_selection(index: usize, forward: bool, count: usize) -> usize {
    if count == 0 {
        return 0;
    }
    let index = index.min(count - 1);
    (index + if forward { 1 } else { count - 1 }) % count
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
    pub(crate) fn settings_search_for_test(&self) -> Entity<InputState> {
        self.fields["settings-search"].0.clone()
    }

    #[cfg(test)]
    pub(crate) fn settings_field_for_test(&self, key: &str) -> Entity<InputState> {
        self.fields[key].0.clone()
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
                    this.expanded_dock = None;
                    if let Some(photo) = this.screenshot.take() {
                        let _ = win.drop_image(photo);
                    }
                    if let Some((_, lens)) = this.magnifier.take() {
                        let _ = win.drop_image(lens);
                    }
                    return;
                }
                if m.snip_overlay_image().is_some() {
                    if !this.focus.is_focused(win) {
                        this.focus.focus(win, cx);
                    }
                    cx.notify();
                    return;
                }
                if this.pending_cycle.is_some() {
                    this.finish_cycle(cx);
                }
                let m = this.model.read(cx);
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
                } else if this.mode == Mode::Settings
                    && m.whats_new.as_ref().is_some_and(|w| w.show_dialog)
                {
                    this.open_whats_new_dialog(win, cx);
                }
                if let Some(editor) = &this.composer {
                    if editor.read(cx).value().as_ref()
                        != this.model.read(cx).bubble.source.as_str()
                        && !composing(editor, win, cx)
                    {
                        let source = this.model.read(cx).bubble.source.clone();
                        this.style_bar_expanded = false;
                        this.expanded_refine = None;
                        this.selected_card = None;
                        this.slash_index = 0;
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
                move |this, win, cx| {
                    let active = win.is_window_active();
                    if !active && this.resize_drag.is_some() {
                        this.finish_resize(cx);
                    }
                    this.model.update(cx, |m, _| {
                        if m.mode == mode {
                            m.activation_changed(active);
                        }
                    });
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
                        m.request_ui_refresh();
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
                                this.style_bar_expanded = false;
                                this.expanded_refine = None;
                                this.selected_card = None;
                                this.slash_index = 0;
                                let first_input = m.bubble.source.trim().is_empty();
                                m.on_source_edited(value);
                                let source = m.bubble.source.trim_start();
                                if first_input
                                    && !source.is_empty()
                                    && !source.starts_with('/')
                                    && m.settings.auto_translate_ms > 0
                                    && !m.bubble.local_ocr
                                {
                                    m.prewarm_engines();
                                }
                                m.request_ui_refresh();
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
            model.update(cx, |m, _| {
                m.snip
                    .screenshot
                    .as_mut()
                    .map(|s| snip::take_display_image(&mut s.image))
            })
        } else {
            None
        };
        let panel = Self {
            model,
            mode,
            mini_drag_from_bar: false,
            cheatsheet: None,
            style_bar_expanded: false,
            control_focus: Default::default(),
            snip_edit: snip::SnipEdit::default(),
            focus,
            composer,
            replacement_editor: None,
            term_editor: None,
            compare_run: None,
            expanded_dock: None,
            #[cfg(test)]
            dock_copy_bounds: Default::default(),
            #[cfg(test)]
            naming_bounds: Default::default(),
            fields: HashMap::new(),
            textareas: HashMap::new(),
            expanded_senses: HashSet::new(),
            expanded_refine: None,
            expanded_release_notes: false,
            update_advanced: false,
            diagnostics_advanced: false,
            expanded_custom_style: None,
            expanded_scene_rule: None,
            selected_card: None,
            slash_index: 0,
            pending_cycle: None,
            history_list: bubble::HistoryList::default(),
            bilingual: bubble::BilingualView::default(),
            resize_drag: None,
            result_text: markdown::ResultTextCache::default(),
            merged_dictionary: Default::default(),
            screenshot,
            magnifier: None,
            settings_scenario: settings::Scenario::Appearance,
            settings_scroll: HashMap::new(),
            translation_scroll: ScrollHandle::new(),
            whats_new_scroll: ScrollHandle::new(),
            pending_compare_scroll: false,
            suggestion_cache: None,
            dictionary_ready: false,
            flashcard: None,
            flashcard_run: 0,
            _subscriptions: subscriptions,
        };
        if mode == Mode::Settings
            && panel
                .model
                .read(cx)
                .whats_new
                .as_ref()
                .is_some_and(|w| w.show_dialog)
        {
            // Panel::new runs inside gpui_kit::open_window and Window::replace_root
            // before the new gpui_base::Root (and gpui_component::WindowState)
            // is installed on the window. Defer dialog creation until the root is mounted.
            let weak = cx.weak_entity();
            window.defer(cx, move |window, cx| {
                let _ = weak.update(cx, |panel, cx| {
                    let m = panel.model.read(cx);
                    if panel.mode == Mode::Settings
                        && !m.settings_ui.as_ref().is_some_and(|s| s.confirm_discard)
                        && m.whats_new.as_ref().is_some_and(|w| w.show_dialog)
                    {
                        panel.open_whats_new_dialog(window, cx);
                    }
                });
            });
        }
        panel
    }

    fn cached_suggestions(
        &mut self,
        m: &GlosynApp,
        source: &str,
    ) -> (Vec<(String, String)>, Vec<String>) {
        if m.local_only() {
            self.suggestion_cache = None;
            return (Vec::new(), Vec::new());
        }
        let trimmed = source.trim();
        let loaded = self.dictionary_ready
            || m.minimal.dictionary.is_some()
            || m.bubble.cards.iter().any(|card| card.dictionary.is_some());
        if loaded {
            self.dictionary_ready = true;
        }
        let key = trimmed.to_lowercase();
        if let Some(cached) = &self.suggestion_cache
            && cached.key == key
            && cached.dictionary_loaded == loaded
        {
            return (cached.completions.clone(), cached.suggestions.clone());
        }
        let completions: Vec<(String, String)> =
            crate::translate::dictionary::prefix_completions(trimmed, 8)
                .into_iter()
                .filter(|(word, _)| !word.eq_ignore_ascii_case(trimmed))
                .collect();
        let cleaned = crate::translate::dictionary::clean_lookup_word(trimmed);
        let suggestions = if crate::translate::dictionary::is_english_word_query(cleaned) {
            crate::translate::dictionary::suggest_corrections(cleaned, 4)
        } else {
            Vec::new()
        };
        let loaded_now = loaded || !completions.is_empty() || !suggestions.is_empty();
        self.dictionary_ready = loaded_now;
        self.suggestion_cache = Some(SuggestionCache {
            key,
            dictionary_loaded: loaded_now,
            completions: completions.clone(),
            suggestions: suggestions.clone(),
        });
        (completions, suggestions)
    }

    fn start_flashcard(
        &mut self,
        deck: Vec<history::HistoryEntry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = Instant::now();
        self.flashcard = Some(bubble::FlashcardSession::start(deck, now));
        self.history_list.clear_selection();
        self.spawn_flashcard_timer(window, cx);
        cx.notify();
    }

    fn restart_flashcard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let fresh_deck = self.model.read(cx).flashcard_deck(10);
        if !fresh_deck.is_empty() {
            self.start_flashcard(fresh_deck, window, cx);
            return;
        }
        let Some(session) = self.flashcard.as_mut() else {
            return;
        };
        session.restart(Instant::now());
        self.history_list.clear_selection();
        self.spawn_flashcard_timer(window, cx);
        cx.notify();
    }

    fn rate_flashcard(&mut self, grade: history::ReviewGrade, cx: &mut Context<Self>) {
        let rating = self.flashcard.as_mut().and_then(|session| {
            session
                .rate_grade(grade, Instant::now())
                .then(|| session.last_ratings.last().cloned())
                .flatten()
        });
        if let Some(rating) = rating {
            self.model.update(cx, |m, _| {
                m.record_flashcard_review_grade(&rating.source, &rating.target_lang, rating.grade);
                m.request_ui_refresh();
            });
        }
        cx.notify();
    }

    fn spawn_flashcard_timer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.flashcard_run = self.flashcard_run.wrapping_add(1);
        let run = self.flashcard_run;
        let panel = cx.weak_entity();
        cx.spawn_in(window, async move |_, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let keep = panel
                    .update(cx, |panel, cx| {
                        if panel.flashcard_run != run {
                            return false;
                        }
                        let now = Instant::now();
                        let Some(session) = panel.flashcard.as_mut() else {
                            return false;
                        };
                        session.refresh_timeout(now);
                        cx.notify();
                        !session.finished
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
    }

    fn close_flashcard(&mut self, cx: &mut Context<Self>) {
        if self.flashcard.take().is_some() {
            self.flashcard_run = self.flashcard_run.wrapping_add(1);
            cx.notify();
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
                                m.request_ui_refresh();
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
                            m.request_ui_refresh();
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
        let changes = cx.subscribe_in(&input, window, |_, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        self.expanded_dock = None;
        self.replacement_editor = Some(ReplacementEditor {
            key,
            input,
            _changes: changes,
        });
        cx.notify();
    }

    fn finish_editing_replacement(
        &mut self,
        finish: FinishEdit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = &self.replacement_editor else {
            return;
        };
        if finish != FinishEdit::Discard {
            if composing(&editor.input, window, cx) {
                return;
            }
            let value = editor.input.read(cx).value().to_string();
            let finished = self.model.update(cx, |model, _| {
                model.request_ui_refresh();
                if value.trim().is_empty() || value.contains('\0') {
                    return false;
                }
                if finish == FinishEdit::Copy {
                    return model.copy_replacement_edit(editor.key, value);
                }
                if finish == FinishEdit::Replace
                    && (model.replacement_read_only()
                        || model.replacement_edit_issue(editor.key, &value).is_some())
                {
                    return false;
                }
                if !model.edit_replacement(editor.key, value) {
                    return false;
                }
                if finish == FinishEdit::Replace {
                    model.confirm_replacement();
                }
                true
            });
            if !finished {
                return;
            }
        }
        self.replacement_editor = None;
        self.model
            .update(cx, |model, _| model.finish_translation_tools());
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn begin_resize(&mut self, side: ResizeSide, cx: &mut Context<Self>) {
        let hwnd = platform::main_window();
        let Some((left, top, right, bottom)) = platform::window_rect(hwnd) else {
            return;
        };
        let Some(mon) = screen::monitor_at_point((left + right) / 2, top) else {
            return;
        };
        let Some((cursor_x, _)) = screen::cursor_position() else {
            return;
        };
        let ui_scale = self.model.read(cx).active_ui_scale();
        let unit = (mon.scale * ui_scale).max(0.1);
        let start_width = ((right - left) as f32 / unit)
            .clamp(config::MIN_BUBBLE_WIDTH, config::MAX_BUBBLE_WIDTH);
        self.resize_drag = Some(ResizeDrag {
            side,
            unit,
            mon_scale: mon.scale.max(0.1),
            start_cursor_x: cursor_x as f32,
            start_left: left as f32,
            start_right: right as f32,
            start_top: top as f32,
            height: (bottom - top).max(1) as f32,
            start_width,
            work_left: mon.work_x as f32,
            work_right: (mon.work_x + mon.work_width as i32) as f32,
            last_width: start_width,
        });
        self.model.update(cx, |m, _| m.bubble_resizing = true);
        cx.stop_propagation();
        cx.notify();
    }

    fn resize_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(drag) = self.resize_drag else {
            return;
        };
        if !event.dragging() {
            self.finish_resize(cx);
            return;
        }
        let Some((cursor_x, _)) = screen::cursor_position() else {
            return;
        };
        let delta = cursor_x as f32 - drag.start_cursor_x;
        let (new_left, width) = match drag.side {
            ResizeSide::Right => {
                let max_width = ((drag.work_right - drag.start_left) / drag.unit)
                    .clamp(config::MIN_BUBBLE_WIDTH, config::MAX_BUBBLE_WIDTH);
                let width = (drag.start_width + delta / drag.unit)
                    .clamp(config::MIN_BUBBLE_WIDTH, max_width);
                (drag.start_left, width)
            }
            ResizeSide::Left => {
                let max_width = ((drag.start_right - drag.work_left) / drag.unit)
                    .clamp(config::MIN_BUBBLE_WIDTH, config::MAX_BUBBLE_WIDTH);
                let width = (drag.start_width - delta / drag.unit)
                    .clamp(config::MIN_BUBBLE_WIDTH, max_width);
                let left = (drag.start_right - width * drag.unit).max(drag.work_left);
                (left, width)
            }
        };
        let x = new_left.round() as i32;
        let y = drag.start_top.round() as i32;
        let w = (width * drag.unit).round().max(1.) as i32;
        let h = drag.height.round().max(1.) as i32;
        let revision = self.model.read(cx).window_revision;
        // SetWindowPos re-enters WM_SIZE. Defer it until GPUI releases Window/App.
        crate::desktop::resize_bubble_window(&self.model, revision, x, y, w, h, cx);
        if let Some(d) = &mut self.resize_drag {
            d.last_width = width;
        }
        self.model.update(cx, |m, _| {
            m.set_bubble_width(width, false);
            m.window_position = Some((x, y));
        });
        cx.notify();
    }

    fn finish_resize(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.resize_drag.take() else {
            return;
        };
        let hwnd = platform::main_window();
        let persist = (drag.last_width - drag.start_width).abs() > 0.5;
        if let Some((left, top, _, bottom)) = platform::window_rect(hwnd) {
            self.model.update(cx, |m, _| {
                m.window_position = Some((left, top));
                m.bubble_height = ((bottom - top) as f32 / drag.mon_scale).max(1.);
                m.bubble_resizing = false;
                if persist {
                    m.set_bubble_width(drag.last_width, true);
                }
            });
        } else {
            self.model.update(cx, |m, _| {
                m.bubble_resizing = false;
                if persist {
                    m.set_bubble_width(drag.last_width, true);
                }
            });
        }
        cx.notify();
    }

    fn toggle_cheatsheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(sheet) = self.cheatsheet.take() {
            sheet.return_to.focus(window, cx);
        } else {
            let sheet = ShortcutSheet {
                return_to: window.focused(cx).unwrap_or_else(|| self.focus.clone()),
                close: cx.focus_handle(),
                scroll: ScrollHandle::new(),
            };
            sheet.close.focus(window, cx);
            self.cheatsheet = Some(sheet);
        }
        cx.notify();
    }

    fn cheatsheet_button(&self, cx: &Context<Self>) -> Button {
        command("shortcut-cheatsheet", "?")
            .ghost()
            .size_6()
            .px_0()
            .accessibility_label("快捷键速查")
            .tooltip("快捷键速查  Shift + /")
            .aria_expanded(self.cheatsheet.is_some())
            .on_click(cx.listener(|panel, _, window, cx| panel.toggle_cheatsheet(window, cx)))
    }

    fn history_purge_button(&self, button: Button, cx: &App) -> Button {
        let Some(scope) = self.model.read(cx).history_purge_scope() else {
            return button.disabled(true);
        };
        self.cleanup_button(
            button,
            "清除未收藏历史及翻译缓存？",
            scope.confirmation(),
            format!("清除 {} 条及缓存", scope.remove),
            move |app| app.clear_unstarred_history(scope),
        )
    }

    fn cleanup_button(
        &self,
        button: Button,
        title: &'static str,
        description: String,
        label: String,
        cleanup: impl Fn(&mut GlosynApp) + Copy + 'static,
    ) -> Button {
        let model = self.model.clone();
        button.on_click(move |_, window, cx| {
            if window.has_active_dialog(cx) {
                return;
            }
            let model = model.clone();
            let description = description.clone();
            let label = label.clone();
            window.open_dialog(cx, move |dialog, _, _| {
                let model = model.clone();
                let description = description.clone();
                let confirm = move |cx: &mut App| {
                    model.update(cx, |app, _| {
                        cleanup(app);
                        app.request_ui_refresh();
                    });
                };
                let click = confirm.clone();
                let buttons = row()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(
                        command("purge-cancel", "取消")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(command("purge-confirm", label.clone()).danger().on_click(
                        move |_, window, cx| {
                            click(cx);
                            window.close_dialog(cx);
                        },
                    ));
                dialog
                    .centered()
                    .w(px(356.))
                    .close_button(false)
                    .title(title)
                    .content(move |content, _, _| content.text_sm().child(description.clone()))
                    .footer(buttons)
                    .on_ok(move |_, _, cx| {
                        confirm(cx);
                        true
                    })
            });
        })
    }

    fn history_purge_status(&self, cx: &App) -> Option<Div> {
        use crate::app::HistoryPurge;
        let model = self.model.read(cx);
        if model.local_only() {
            return None;
        }
        let status = div().w_full().py_1().text_sm();
        Some(match model.history_purge.as_ref()? {
            HistoryPurge::Running { .. } => status.child("正在清除未收藏历史和翻译缓存…"),
            HistoryPurge::Finished(message) => status
                .text_color(if message.error {
                    cx.theme().danger
                } else {
                    cx.theme().success
                })
                .child(message.text.clone()),
        })
    }

    fn copy_feedback_button(
        &self,
        id: &str,
        label: &'static str,
        button: Button,
        copy: impl Fn(&mut GlosynApp, &str) -> bool + 'static,
        cx: &App,
    ) -> Button {
        let model = self.model.read(cx);
        button
            .accessibility_label(label)
            .when(model.copy_feedback_active(id), |button| {
                button
                    .icon(copy_check(cx))
                    .accessibility_label(format!("已复制 · {label}"))
            })
            .when(model.copy_failed(id), |button| {
                button.accessibility_label(format!("{label}失败，重试"))
            })
            .on_click(copy_action(&self.model, id.to_owned(), copy))
    }

    fn copy_label_button(
        &self,
        id: String,
        label: impl Into<SharedString>,
        copy: impl Fn(&mut GlosynApp, &str) -> bool + 'static,
        cx: &App,
    ) -> Button {
        let label = label.into();
        let copied = self.model.read(cx).copy_feedback_active(&id);
        let content = div()
            .relative()
            .child(
                div()
                    .when(copied, |text| text.opacity(0.))
                    .child(label.clone()),
            )
            .when(copied, |content| {
                content.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(copy_check(cx)),
                )
            });
        Button::new(id.clone())
            .small()
            .accessibility_label(if copied {
                format!("已复制 · {label}").into()
            } else if self.model.read(cx).copy_failed(&id) {
                format!("复制失败，重试 · {label}").into()
            } else {
                label
            })
            .when(copied, |button| button.bg(cx.theme().popover))
            .child(content)
            .on_click(copy_action(&self.model, id, copy))
    }

    fn finish_cycle(&mut self, cx: &mut Context<Self>) {
        let Some(cycle) = self.pending_cycle.take() else {
            return;
        };
        let model = self.model.read(cx);
        let Some(current) = EngineCycle::start(model, cycle.forward) else {
            return;
        };
        if current.service != cycle.service || current.run_id != cycle.run_id {
            return;
        }
        if let Some(service) = cycle.target(&model.bubble.cards) {
            self.compare_run = None;
            self.translation_scroll.set_offset(point(px(0.), px(0.)));
            self.model.update(cx, |model, _| {
                model.choose_primary(service);
                model.request_ui_refresh();
            });
        } else if model.bubble.cards.iter().any(|card| !card.is_terminal()) {
            self.pending_cycle = Some(cycle);
        } else {
            self.compare_run = Some(cycle.run_id);
        }
    }

    fn cycle_minimal(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        let model = self.model.read(cx);
        let Some(cycle) = EngineCycle::start(model, forward) else {
            return false;
        };
        if cycle.target(&model.bubble.cards).is_none() {
            if model.has_deferred_services() {
                self.model.update(cx, |model, _| {
                    model.dispatch_deferred_services();
                    model.request_ui_refresh();
                });
            } else if !model.bubble.cards.iter().any(|card| {
                card.service != crate::translate::Service::Dictionary && !card.is_terminal()
            }) {
                return false;
            }
        }
        self.pending_cycle = Some(cycle);
        self.finish_cycle(cx);
        cx.notify();
        true
    }

    fn cycle_scroll(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.cheatsheet.is_some()
            || window.has_active_dialog(cx)
            || event.modifiers != Modifiers::default()
        {
            return;
        }
        if let ScrollDelta::Lines(delta) = event.delta
            && delta.y != 0.
            && self.cycle_minimal(delta.y < 0., cx)
        {
            cx.stop_propagation();
        }
    }

    fn slash_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        let items = slash_suggestions(self.model.read(cx));
        if items.is_empty() {
            return false;
        }
        if key == "tab" {
            let item = &items[self.slash_index.min(items.len() - 1)];
            self.model.update(cx, |model, _| {
                model.apply_slash_suggestion(&item.trigger, true);
                model.request_ui_refresh();
            });
            self.slash_index = 0;
        } else {
            self.slash_index = move_slash_selection(self.slash_index, key == "down", items.len());
        }
        cx.notify();
        true
    }

    fn key_down(&mut self, event: &KeystrokeEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.read(cx).update_state.blocks_work() {
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        let key = &event.keystroke;
        if self.model.read(cx).snip_overlay_image().is_some() && !window.has_active_dialog(cx) {
            if key.key == "escape" || (key.modifiers.alt && key.key.eq_ignore_ascii_case("o")) {
                self.model
                    .update(cx, |model, _| model.return_to_snip_text());
            } else if matches!(key.key.as_str(), "tab" | "enter" | "space") {
                return;
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if self.mode == Mode::Snip
            && matches!(self.snip_edit, snip::SnipEdit::Adjusting)
            && !window.has_active_dialog(cx)
            && let Some(action) = snip::image_shortcut(key)
        {
            self.submit_snip(action, window, cx);
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if let Some(sheet) = &self.cheatsheet {
            if matches!(key.key.as_str(), "escape" | "enter" | "space")
                || cheatsheet_shortcut(self.mode, key, false)
            {
                self.toggle_cheatsheet(window, cx);
            } else {
                let scroll = &sheet.scroll;
                let offset = scroll.offset().y;
                let page = scroll.bounds().size.height;
                let end = -scroll.max_offset().y;
                let next = match key.key.as_str() {
                    "up" => offset + px(32.),
                    "down" => offset - px(32.),
                    "pageup" => offset + page,
                    "pagedown" => offset - page,
                    "home" => px(0.),
                    "end" => end,
                    _ => offset,
                };
                scroll.set_offset(point(px(0.), next.clamp(end, px(0.))));
                sheet.close.focus(window, cx);
                cx.notify();
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if !window.has_active_dialog(cx)
            && (key.key == "?" || key.key == "/" || key.key_char.as_deref() == Some("?"))
        {
            let typing = self
                .composer
                .iter()
                .chain(self.replacement_editor.iter().map(|editor| &editor.input))
                .chain(self.textareas.values().map(|(editor, _)| editor))
                .any(|editor| editor.focus_handle(cx).is_focused(window))
                || self
                    .fields
                    .values()
                    .any(|(editor, _, _)| editor.focus_handle(cx).is_focused(window));
            let input_or_menu = event
                .context_stack
                .iter()
                .any(|context| context.contains("Input") || context.contains("PopupMenu"));
            let recording = self.mode == Mode::Settings
                && self
                    .model
                    .read(cx)
                    .settings_ui
                    .as_ref()
                    .is_some_and(|ui| ui.recording.is_some());
            if cheatsheet_shortcut(self.mode, key, typing || input_or_menu || recording) {
                self.toggle_cheatsheet(window, cx);
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
        }
        if self.focus_settings_search_from_shortcut(event, window, cx) {
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if event.input_preference == InputPreference::CharacterInput {
            return;
        }
        if matches!(key.key.as_str(), "enter" | "escape" | "up" | "down" | "tab")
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

        if self.mode == Mode::Snip
            && self.snip_edit.is_adjusting()
            && matches!(key.key.as_str(), "escape" | "enter")
        {
            if key.key == "escape" {
                self.reset_snip(cx);
            } else {
                self.confirm_snip(window, key.modifiers.control, cx);
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if self.replacement_editor.is_some() {
            if let Some(finish) = edit_shortcut(key) {
                self.finish_editing_replacement(finish, window, cx);
                window.prevent_default();
                cx.stop_propagation();
            }
            return;
        }
        // Let the open menu confirm or dismiss before the panel handles the same keys.
        if matches!(
            key.key.as_str(),
            "enter" | "escape" | "up" | "down" | "tab" | "left" | "right"
        ) && (event
            .context_stack
            .iter()
            .any(|context| context.contains("PopupMenu"))
            || (self.mode == Mode::Minimal
                && key.key != "escape"
                && !self.focus.is_focused(window)))
        {
            return;
        }
        if key.key == "escape" && cx.stop_active_drag(window) {
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if key.key == "escape" && self.expanded_dock.take().is_some() {
            self.focus.focus(window, cx);
            cx.notify();
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if self.term_key(key, window, cx) {
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        let focused_composer = self
            .composer
            .as_ref()
            .is_some_and(|i| i.focus_handle(cx).is_focused(window));
        if key.modifiers == Modifiers::default()
            && ((focused_composer
                && matches!(key.key.as_str(), "up" | "down" | "tab")
                && self.slash_key(&key.key, cx))
                || (self.mode == Mode::Minimal
                    && matches!(key.key.as_str(), "left" | "right")
                    && !event
                        .context_stack
                        .iter()
                        .any(|context| context.contains("Input") || context.contains("Dropdown"))
                    && self.cycle_minimal(key.key == "right", cx)))
        {
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if self.mode == Mode::Bubble
            && self.flashcard.is_some()
            && self.model.read(cx).bubble.show_history
            && !focused_composer
        {
            let now = Instant::now();
            let plain = key.modifiers == Modifiers::default();
            let alt_only = key.modifiers.alt
                && !key.modifiers.control
                && !key.modifiers.shift
                && !key.modifiers.platform;
            let mut handled = false;
            let mut speak: Option<String> = None;
            if key.key == "escape" {
                self.close_flashcard(cx);
                handled = true;
            } else if plain && matches!(key.key.as_str(), "space" | "enter") {
                if let Some(session) = self.flashcard.as_mut() {
                    session.reveal(now);
                }
                handled = true;
            } else if plain && matches!(key.key.as_str(), "1" | "left") {
                self.rate_flashcard(history::ReviewGrade::Again, cx);
                handled = true;
            } else if plain && key.key == "2" {
                self.rate_flashcard(history::ReviewGrade::Hard, cx);
                handled = true;
            } else if plain && matches!(key.key.as_str(), "3" | "right") {
                self.rate_flashcard(history::ReviewGrade::Good, cx);
                handled = true;
            } else if alt_only && key.key.eq_ignore_ascii_case("s") {
                speak = self
                    .flashcard
                    .as_ref()
                    .and_then(|session| session.current())
                    .map(|entry| entry.source.clone());
                handled = true;
            }
            if let Some(text) = speak {
                let m = self.model.read(cx);
                crate::audio::toggle_speak(
                    "flashcard",
                    plain_text(&text),
                    crate::audio::VoiceAccent::Auto,
                    m.online_pronunciation(),
                    m.wake.clone(),
                );
            }
            if handled {
                window.prevent_default();
                cx.stop_propagation();
                cx.notify();
                return;
            }
        }
        if self.mode == Mode::Bubble
            && self.flashcard.is_none()
            && self.model.read(cx).bubble.show_history
            && !focused_composer
            && key.modifiers == Modifiers::default()
            && matches!(key.key.as_str(), "up" | "down" | "enter")
        {
            let handled = match key.key.as_str() {
                "up" | "down" => {
                    self.history_list
                        .move_selection(if key.key == "up" { -1 } else { 1 })
                }
                "enter" => {
                    if let Some(entry) = self.history_list.selected_entry() {
                        self.history_list.clear_selection();
                        self.model.update(cx, |m, _| {
                            m.load_history_entry(entry);
                            m.request_ui_refresh();
                        });
                        true
                    } else {
                        false
                    }
                }
                _ => false,
            };
            if handled {
                window.prevent_default();
                cx.stop_propagation();
                cx.notify();
                return;
            }
        }
        if self.mode == Mode::Bubble
            && self.flashcard.is_none()
            && !focused_composer
            && !self
                .fields
                .values()
                .any(|(e, _, _)| e.focus_handle(cx).is_focused(window))
            && !self
                .textareas
                .values()
                .any(|(e, _)| e.focus_handle(cx).is_focused(window))
            && key.modifiers == Modifiers::default()
            && matches!(key.key.as_str(), "up" | "down" | "enter" | "escape")
            && !event.context_stack.iter().any(|context| {
                context.contains("Input")
                    || context.contains("PopupMenu")
                    || context.contains("Dropdown")
            })
        {
            let (show_history, show_services) = {
                let m = self.model.read(cx);
                (m.bubble.show_history, m.bubble.show_services)
            };
            if !show_history && !show_services {
                match key.key.as_str() {
                    "up" | "down" => {
                        let model = self.model.read(cx);
                        let visible = bubble::visible_card_services(model);
                        let delta = if key.key == "up" { -1 } else { 1 };
                        if visible.is_empty() {
                            self.selected_card = None;
                            return;
                        }
                        let current = self.selected_card.and_then(|service| {
                            let anchor = bubble::card_anchor(model, service);
                            visible.iter().position(|service| *service == anchor)
                        });
                        self.selected_card = move_card_selection(current, delta, visible.len())
                            .map(|index| visible[index]);
                        window.prevent_default();
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    "enter" => {
                        if self.model.update(cx, |model, _| {
                            copy_selected_card(model, &mut self.selected_card)
                        }) {
                            window.prevent_default();
                            cx.stop_propagation();
                            cx.notify();
                            return;
                        }
                    }
                    "escape" if self.selected_card.take().is_some() => {
                        window.prevent_default();
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    _ => {}
                }
            }
        }
        let combo = combo_text(key);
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
                    s.error = None;
                } else if let Some(combo) = combo {
                    if let Some(v) = s.draft.hotkeys.raw_combo_mut(&id) {
                        *v = combo;
                    }
                    s.draft.hotkeys.set_enabled(&id, true);
                    s.recording = None;
                    s.error = None;
                }
                m.request_ui_refresh();
                return true;
            }
            if m.mode == Mode::WhatsNew
                && (key.key == "escape"
                    || (key.key == "enter" && key.modifiers == Modifiers::default()))
            {
                m.dismiss_whats_new();
            } else if key.key == "escape" {
                if m.mode == Mode::Bubble && (m.bubble.show_history || m.bubble.show_services) {
                    m.bubble.show_history = false;
                    m.bubble.show_services = false;
                } else {
                    m.close_panel();
                }
            } else if m.mode == Mode::Snip
                && key.key.eq_ignore_ascii_case("r")
                && key.modifiers == Modifiers::default()
                && m.snip.start.is_none()
            {
                if m.last_snip_region.is_some() {
                    m.repeat_last_snip();
                } else {
                    return false;
                }
            } else if m.mode == Mode::Snip
                && key.key.eq_ignore_ascii_case("l")
                && key.modifiers == Modifiers::default()
            {
                m.cycle_ocr_language();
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
            } else if focused_composer
                && key.modifiers.control
                && !key.modifiers.shift
                && !key.modifiers.alt
                && !key.modifiers.platform
                && key.key.eq_ignore_ascii_case("z")
                && m.can_restore_input()
            {
                m.restore_input();
            } else if m.mode == Mode::Bubble
                && focused_composer
                && key.key == "enter"
                && !key.modifiers.shift
                && !key.modifiers.alt
                && !key.modifiers.platform
                && (key.modifiers.control || !m.settings.hotkeys.app.submit_with_ctrl_enter)
            {
                if !m.bubble.source.trim().is_empty() {
                    m.submit();
                }
            } else if key.key == "tab"
                && m.mode == Mode::Minimal
                && m.minimal.ocr_text.is_none()
                && key.modifiers == Modifiers::default()
            {
                if m.replacing() {
                    if !m.toggle_replacement_target() {
                        return false;
                    }
                } else if !m.minimal.loading && !m.minimal.recognizing {
                    m.expand_minimal_to_bubble();
                } else {
                    return false;
                }
            } else if m.mode == Mode::Bubble
                && key.key.eq_ignore_ascii_case("v")
                && key.modifiers.control
                && !key.modifiers.alt
                && !key.modifiers.shift
                && !key.modifiers.platform
            {
                // Clipboard images cannot be pasted by the text editor itself.
                if clipboard_has_text() || !crate::selection::clipboard_has_image() {
                    return false;
                }
                m.paste_and_translate();
            } else if key.key == "enter"
                && m.mode == Mode::Minimal
                && key.modifiers == Modifiers::default()
            {
                if m.replacing() {
                    m.accept_replacement();
                } else if m.minimal_source_copy_id().is_some() {
                    m.copy_minimal_source();
                } else if let Some(service) = bubble::primary_copy_service(m) {
                    copy_result_card(m, service);
                } else if !m.has_minimal_source() && !m.minimal.recognizing {
                    m.expand_minimal_to_bubble();
                }
            } else if let Some(handled) = combo.as_deref().and_then(|c| user_hotkey(m, c)) {
                if !handled {
                    return false;
                }
            } else {
                let alt_only = key.modifiers.alt
                    && !key.modifiers.control
                    && !key.modifiers.shift
                    && !key.modifiers.platform;
                let ctrl_only = key.modifiers.control
                    && !key.modifiers.alt
                    && !key.modifiers.shift
                    && !key.modifiers.platform;
                let key_is = |name: &str| key.key.eq_ignore_ascii_case(name);
                if alt_only
                    && allows_alt_style_shortcut(
                        m.mode,
                        m.replacing(),
                        m.minimal.ocr_text.is_some(),
                    )
                    && llm_style_available(m)
                    && let Some(combo) = combo.as_deref()
                    && let Some(profile) = alt_style_profile(&m.settings, combo)
                {
                    m.set_temp_llm_profile(&profile);
                } else if alt_only && key_is("o") && m.can_show_snip_overlay() {
                    m.show_snip_overlay();
                } else if alt_only
                    && key_is("n")
                    && !m.replacing()
                    && !m.settings.copy_formats.is_empty()
                    && !naming_input(m).is_empty()
                {
                    m.bubble.naming_requested = !m.bubble.naming_requested;
                } else if alt_only && key_is("s") {
                    speak_primary(m);
                } else if ctrl_only && key_is("d") {
                    m.toggle_current_star();
                } else if m.mode == Mode::Bubble && ctrl_only && key_is("l") {
                    m.bubble.focus_composer = true;
                } else {
                    return false;
                }
            }
            m.request_ui_refresh();
            true
        });
        if handled {
            window.prevent_default();
            cx.stop_propagation();
        }
    }
}

fn copy_check(cx: &App) -> Icon {
    Icon::empty()
        .path("icons/check.svg")
        .text_color(cx.theme().success)
}

fn copy_action(
    model: &Entity<GlosynApp>,
    id: String,
    copy: impl Fn(&mut GlosynApp, &str) -> bool + 'static,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    action(model, move |model| {
        copy(model, &id);
    })
}

fn cheatsheet_shortcut(mode: Mode, key: &Keystroke, editing: bool) -> bool {
    matches!(mode, Mode::Bubble | Mode::Minimal | Mode::Settings)
        && !editing
        && !key.modifiers.control
        && !key.modifiers.alt
        && !key.modifiers.platform
        && (key.key == "?"
            || key.key_char.as_deref() == Some("?")
            || (key.modifiers.shift && key.key == "/"))
}

/// Settings search focus shortcut: Ctrl+K anywhere in settings (outside IME),
/// or a plain `/` only when no text input or menu is taking characters.
fn settings_search_shortcut(key: &Keystroke, typing: bool, blocked: bool) -> bool {
    if blocked {
        return false;
    }
    let ctrl_k = key.modifiers.control
        && !key.modifiers.alt
        && !key.modifiers.platform
        && !key.modifiers.shift
        && (key.key.eq_ignore_ascii_case("k")
            || key
                .key_char
                .as_deref()
                .is_some_and(|ch| ch.eq_ignore_ascii_case("k")));
    let plain_slash = key.modifiers == Modifiers::default()
        && (key.key == "/" || key.key_char.as_deref() == Some("/"));
    ctrl_k || (plain_slash && !typing)
}

fn clipboard_has_text() -> bool {
    arboard::Clipboard::new()
        .ok()
        .and_then(|mut clipboard| clipboard.get_text().ok())
        .is_some_and(|text| !text.trim().is_empty())
}

/// Alt+1..Alt+9 pick a temporary translation style (built-in + custom styles)
/// unless the combo belongs to the user's numbered copy shortcuts; explicit
/// configuration wins.
fn alt_style_profile(settings: &config::Settings, combo: &str) -> Option<String> {
    let number: usize = combo.strip_prefix("Alt+")?.parse().ok()?;
    let profiles = crate::translate::all_style_codes(settings);
    if !(1..=profiles.len().min(9)).contains(&number) {
        return None;
    }
    let claimed = (1..=9).any(|n| {
        settings
            .hotkeys
            .numbered_copy(n)
            .is_some_and(|configured| crate::app::same_shortcut(&configured, combo))
    });
    (!claimed).then(|| profiles[number - 1].clone())
}

fn allows_alt_style_shortcut(mode: Mode, replacing: bool, minimal_ocr: bool) -> bool {
    match mode {
        Mode::Bubble => true,
        Mode::Minimal => !replacing && !minimal_ocr,
        _ => false,
    }
}

fn move_card_selection(current: Option<usize>, delta: isize, len: usize) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let last = len - 1;
    match current {
        None if delta >= 0 => Some(0),
        None => Some(last),
        Some(index) => {
            let index = index.min(last) as isize;
            Some((index + delta).clamp(0, last as isize) as usize)
        }
    }
}

fn copy_selected_card(
    model: &mut GlosynApp,
    selected: &mut Option<crate::translate::Service>,
) -> bool {
    let Some(service) = *selected else {
        return false;
    };
    if copy_result_card(model, bubble::card_anchor(model, service)) {
        *selected = None;
        if !model.bubble.pinned {
            model.request_hide();
        }
    }
    model.request_ui_refresh();
    true
}

fn copy_result_card(model: &mut GlosynApp, service: crate::translate::Service) -> bool {
    let text = if model.replacing() {
        model.replacement_candidate_text(service).map(str::to_owned)
    } else {
        selected_card_copy_text(
            &model.bubble.cards,
            model.settings.merge_dictionary_cards,
            service,
        )
        .map(|text| plain_text(&text))
    };
    let Some(text) = text.filter(|value| !value.trim().is_empty()) else {
        model.notify(model.unavailable_result().into(), false);
        return false;
    };
    let button = match model.mode {
        Mode::Bubble => Some(format!("copy-{}", service.name())),
        Mode::Minimal
            if model.minimal.ocr_text.is_none()
                && bubble::primary_copy_service(model) == Some(service) =>
        {
            if !model.replacing() {
                Some("minimal-copy".to_owned())
            } else if model.replacement_bilingual() {
                None
            } else {
                Some("confirm-replace".to_owned())
            }
        }
        _ => None,
    };
    model.copy_text(&text, button.as_deref())
}

fn selected_card_copy_text(
    cards: &[crate::app::CardState],
    merge_dictionary: bool,
    service: crate::translate::Service,
) -> Option<String> {
    use crate::translate::Service;

    if merge_dictionary && let Some(text) = bubble::merged_copy_text(cards, service) {
        return Some(text);
    }

    let card = cards.iter().find(|card| card.service == service)?;
    if !card.complete() {
        return None;
    }
    if matches!(service, Service::Dictionary | Service::YoudaoWeb)
        && let Some(entry) = &card.dictionary
    {
        let text = entry.display_text();
        if !text.trim().is_empty() {
            return Some(text);
        }
    }
    (!card.text.trim().is_empty()).then(|| card.text.clone())
}

fn llm_style_available(m: &GlosynApp) -> bool {
    !m.local_only()
        && m.settings
            .services
            .active()
            .any(|service| service.supports_polish())
}

fn spoken_card_text(card: &crate::app::CardState) -> String {
    if card.service == crate::translate::Service::Dictionary {
        card.dictionary
            .as_ref()
            .map(|entry| entry.headword.clone())
            .filter(|text| !text.trim().is_empty())
            .unwrap_or_else(|| card.text.clone())
    } else {
        card.text.clone()
    }
}

fn speak_primary(m: &mut GlosynApp) {
    let (id, text) = match m.mode {
        Mode::Minimal if m.replacing() => match m.replacement_text() {
            Some(text) if !text.trim().is_empty() => ("replacement".to_owned(), text.to_owned()),
            _ => {
                m.notify(m.unavailable_result().into(), false);
                return;
            }
        },
        Mode::Minimal
            if m.minimal
                .ocr_text
                .as_ref()
                .is_some_and(|text| !text.trim().is_empty()) =>
        {
            (
                "ocr".to_owned(),
                m.minimal.ocr_text.clone().unwrap_or_default(),
            )
        }
        Mode::Minimal => match m.primary_card().filter(|card| card.complete()) {
            Some(card) => ("minimal".to_owned(), spoken_card_text(card)),
            None => {
                m.notify(m.unavailable_result().into(), false);
                return;
            }
        },
        Mode::Bubble => match m.primary_card().filter(|card| card.complete()) {
            Some(card)
                if card.service == crate::translate::Service::Dictionary
                    || !card.text.trim().is_empty() =>
            {
                (
                    format!("speak-{}", card.service.name()),
                    spoken_card_text(card),
                )
            }
            _ => ("source".to_owned(), m.bubble.source.clone()),
        },
        _ => ("source".to_owned(), m.bubble.source.clone()),
    };
    let text = plain_text(&text);
    if text.trim().is_empty() {
        m.notify(m.unavailable_result().into(), false);
        return;
    }
    crate::audio::toggle_speak(
        &id,
        text,
        crate::audio::VoiceAccent::Auto,
        m.online_pronunciation(),
        m.wake.clone(),
    );
}

/// Configured shortcuts take priority over built-in panel shortcuts.
/// Returns `None` when the combo is not bound, so callers can fall back.
pub(crate) fn user_hotkey(m: &mut GlosynApp, combo: &str) -> Option<bool> {
    let hk = &m.settings.hotkeys;
    let same = |s: Option<&str>| s.is_some_and(|s| crate::app::same_shortcut(s, combo));
    let pin = same(hk.active_combo(config::HK_APP_PIN));
    let history = same(hk.active_combo(config::HK_APP_HISTORY));
    let primary = same(hk.active_combo(config::HK_APP_COPY_PRIMARY));
    let numbered = (1..=9).find(|n| same(hk.numbered_copy(*n).as_deref()));
    if pin {
        m.toggle_pin();
        return Some(true);
    }
    if history {
        if m.local_only() || m.replacement_writing() {
            return Some(false);
        }
        m.toggle_history();
        return Some(true);
    }

    if primary && m.minimal_source_copy_id().is_some() {
        m.copy_minimal_source();
        return Some(true);
    }
    let service = if primary {
        bubble::primary_copy_service(m)
    } else {
        let index = numbered? - 1;
        bubble::visible_card_services(m).get(index).copied()
    };
    if let Some(service) = service {
        copy_result_card(m, service);
    } else {
        m.notify(m.unavailable_result().into(), false);
    }
    Some(true)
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
    let unshifted = unshift_key(&key.key);
    if unshifted != key.key && !parts.contains(&"Shift") {
        parts.push("Shift");
    }
    let last = unshifted.to_ascii_uppercase();
    parts.push(&last);
    Some(parts.join("+"))
}

/// Windows reports Shift+digit and Shift+symbol as the shifted glyph. Record the base key.
fn unshift_key(key: &str) -> &str {
    match key {
        "!" => "1",
        "@" => "2",
        "#" => "3",
        "$" => "4",
        "%" => "5",
        "^" => "6",
        "&" => "7",
        "*" => "8",
        "(" => "9",
        ")" => "0",
        "_" => "-",
        "+" => "=",
        "{" => "[",
        "}" => "]",
        "|" => "\\",
        ":" => ";",
        "\"" => "'",
        "<" => ",",
        ">" => ".",
        "?" => "/",
        "~" => "`",
        other => other,
    }
}

fn action(
    model: &Entity<GlosynApp>,
    f: impl Fn(&mut GlosynApp) + 'static,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let model = model.clone();
    move |_, _, cx| {
        model.update(cx, |m, _| {
            f(m);
            m.request_ui_refresh();
        })
    }
}

fn tool(id: impl Into<ElementId>, icon: &'static str, label: &'static str) -> Button {
    Button::new(id)
        .ghost()
        .small()
        .icon(Icon::empty().path(format!("icons/{icon}.svg")))
        .accessibility_label(label)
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
        ("star-filled", "取消收藏"),
        cx,
    )
}
fn star(model: &Entity<GlosynApp>, m: &GlosynApp, cx: &App) -> Button {
    let entry = m.history.lookup(&m.bubble.source, &m.bubble.target_lang);
    let starred = entry.is_some_and(|entry| entry.starred);
    favorite("star", starred, cx)
        .when_some(
            entry.filter(|entry| {
                !starred
                    && entry.lookup_count >= 3
                    && m.settings.context_vocab_enabled
                    && !m.bubble.dirty
                    && m.primary_card().is_some()
            }),
            |button, entry| {
                let label = format!("已查询 {} 次，收藏至生词本", entry.lookup_count);
                button
                    .bg(cx.theme().accent)
                    .text_color(cx.theme().accent_foreground)
                    .accessibility_label(label.clone())
                    .tooltip(label)
            },
        )
        .on_click(action(model, GlosynApp::toggle_current_star))
}
fn title(text: impl Into<SharedString>) -> Div {
    div().font_weight(FontWeight::SEMIBOLD).child(text.into())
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
        .child(div().min_w_0().truncate().child(n.text.clone()));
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
    let online = m.online_pronunciation();
    let playing = crate::audio::is_playing(&id);
    tool(
        id.clone(),
        if playing { "square" } else { "volume-2" },
        if playing { "停止朗读" } else { "朗读" },
    )
    .toggled(playing)
    .selected(playing)
    .accessibility_label(if playing { "停止朗读" } else { "朗读" })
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
        let state = &self.model.read(cx).update_state;
        if state.blocks_work() {
            let status = match state {
                crate::updater::UpdateState::SavingHistory { .. } => "更新前正在保存历史…",
                crate::updater::UpdateState::Restarting => "已完成安装。",
                _ => "正在安装并验证新版本…",
            };
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .bg(cx.theme().background)
                .text_color(cx.theme().foreground)
                .track_focus(&self.focus)
                .child(status);
        }
        let mode = self.mode;
        let scale = self.model.read(cx).active_ui_scale();
        if mode == Mode::Bubble {
            if self.model.read(cx).bubble.pending_flashcard {
                let deck = self.model.update(cx, |m, _| {
                    m.bubble.pending_flashcard = false;
                    m.flashcard_deck(10)
                });
                if !deck.is_empty() {
                    self.start_flashcard(deck, window, cx);
                }
            } else if !self.model.read(cx).bubble.show_history && self.flashcard.is_some() {
                self.flashcard = None;
                self.flashcard_run = self.flashcard_run.wrapping_add(1);
            }
        }
        if mode == Mode::Settings {
            let typing = self
                .fields
                .values()
                .any(|(editor, _, _)| editor.focus_handle(cx).is_focused(window))
                || self
                    .textareas
                    .values()
                    .any(|(editor, _)| editor.focus_handle(cx).is_focused(window));
            if typing {
                self.model.update(cx, |m, _| {
                    if let Some(ui) = &mut m.settings_ui
                        && ui.recording.take().is_some()
                    {
                        m.request_ui_refresh();
                    }
                });
            }
        }
        if let Some(image) = self.model.read(cx).snip_overlay_image() {
            return self
                .snip_overlay(image, window, cx)
                .track_focus(&self.focus);
        }
        let inner = match mode {
            Mode::Settings => self.settings(window, cx).into_any_element(),
            Mode::Bubble | Mode::Minimal => self.translation(window, cx).into_any_element(),
            Mode::Snip => self.snip(window, cx).into_any_element(),
            Mode::WhatsNew => self.whats_new_view(cx).into_any_element(),
            Mode::Hidden | Mode::Badge => div().into_any_element(),
        };
        let mut root = v_flex()
            .relative()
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
            .when(mode == Mode::Badge, |d| d.items_center().justify_center())
            .child(inner);
        if mode == Mode::Bubble {
            let edge = |side: ResizeSide| {
                let (id, edge) = match side {
                    ResizeSide::Left => ("bubble-resize-left", div().left_0()),
                    ResizeSide::Right => ("bubble-resize-right", div().right_0()),
                };
                edge.id(id)
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .w(px(5.))
                    .cursor(CursorStyle::ResizeLeftRight)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                            this.begin_resize(side, cx)
                        }),
                    )
            };
            let panel = cx.weak_entity();
            root = root
                .child(edge(ResizeSide::Left))
                .child(edge(ResizeSide::Right))
                .child(div().absolute().top_0().left_0().size(px(1.)).child(canvas(
                    |_, _, _| {},
                    move |_, _, window, _cx| {
                        let panel_move = panel.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                            if phase == DispatchPhase::Bubble {
                                let _ =
                                    panel_move.update(cx, |panel, cx| panel.resize_move(event, cx));
                            }
                        });
                        let panel_up = panel.clone();
                        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                            if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                                let _ = panel_up.update(cx, |panel, cx| panel.finish_resize(cx));
                            }
                        });
                    },
                )));
        }
        if let Some(sheet) = &self.cheatsheet {
            let close_scrim = cx
                .listener(|panel, _: &ClickEvent, window, cx| panel.toggle_cheatsheet(window, cx));
            let close_button = cx
                .listener(|panel, _: &ClickEvent, window, cx| panel.toggle_cheatsheet(window, cx));
            root = root.child(
                div()
                    .id("shortcut-cheatsheet-scrim")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(rgba(0x00000055))
                    .on_click(close_scrim)
                    .child(
                        div()
                            .id("shortcut-cheatsheet-card")
                            .role(Role::Dialog)
                            .aria_label("快捷键速查")
                            .max_w_full()
                            .on_click(|_, _, cx| cx.stop_propagation())
                            .child(onboarding::shortcut_cheatsheet(
                                self.model.read(cx),
                                sheet,
                                window.viewport_size(),
                                close_button,
                                cx,
                            )),
                    ),
            );
        }
        root
    }
}

#[cfg(test)]
mod tests {
    use super::{
        allows_alt_style_shortcut, alt_style_profile, move_card_selection, selected_card_copy_text,
    };
    use crate::config;
    use crate::translate::{DictionaryEntry, Service};

    #[test]
    #[ignore = "requires a dedicated Windows GPUI process with a graphics device"]
    fn isolated_shortcut_sheet_keeps_keyboard_focus_in_a_short_window() {
        use crate::desktop::{draw_hidden_panel, press_hidden_key, run_hidden_panel};
        run_hidden_panel(
            |app| app.set_mode(super::Mode::Minimal),
            |_, panel, handle, cx| {
                draw_hidden_panel(handle, 420., 164., cx);
                handle
                    .update(cx, |_, window, app| {
                        assert!(panel.read(app).focus.is_focused(window));
                        press_hidden_key("shift-/", window, app);
                    })
                    .unwrap();
                let tree = draw_hidden_panel(handle, 420., 164., cx);
                let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
                let focus = tree["gpui_focus"].as_str().unwrap();
                assert_eq!(tree["nodes"][focus]["aria"]["label"], "关闭快捷键速查");
                handle
                    .update(cx, |_, window, app| {
                        let close = window.focused(app).unwrap();
                        press_hidden_key("tab", window, app);
                        assert!(close.is_focused(window));
                        press_hidden_key("end", window, app);
                        let scroll = panel.read(app).cheatsheet.as_ref().unwrap().scroll.clone();
                        assert!(scroll.max_offset().y > gpui_kit::px(0.));
                        assert_eq!(scroll.offset().y, -scroll.max_offset().y);
                        press_hidden_key("home", window, app);
                        assert_eq!(scroll.offset().y, gpui_kit::px(0.));
                        press_hidden_key("escape", window, app);
                        assert!(panel.read(app).focus.is_focused(window));
                    })
                    .unwrap();
            },
        );
    }

    #[test]
    fn replacement_editor_keys_only_finish_or_discard_the_candidate() {
        use super::{FinishEdit, Keystroke, edit_shortcut};
        assert_eq!(
            edit_shortcut(&Keystroke::parse("ctrl-enter").unwrap()),
            Some(FinishEdit::Save)
        );
        assert_eq!(
            edit_shortcut(&Keystroke::parse("escape").unwrap()),
            Some(FinishEdit::Discard)
        );
        assert_eq!(edit_shortcut(&Keystroke::parse("enter").unwrap()), None);
    }

    #[test]
    fn question_mark_yields_to_text_input_and_modified_shortcuts() {
        use super::{Keystroke, Mode, cheatsheet_shortcut};
        for mode in [Mode::Bubble, Mode::Minimal, Mode::Settings] {
            for raw in ["?", "shift-/", "shift-?"] {
                let key = Keystroke::parse(raw).unwrap();
                assert!(cheatsheet_shortcut(mode, &key, false));
                assert!(!cheatsheet_shortcut(mode, &key, true));
            }
            for raw in ["/", "ctrl-shift-/", "alt-shift-/"] {
                assert!(!cheatsheet_shortcut(
                    mode,
                    &Keystroke::parse(raw).unwrap(),
                    false
                ));
            }
        }
        for mode in [Mode::Hidden, Mode::Badge, Mode::WhatsNew, Mode::Snip] {
            assert!(!cheatsheet_shortcut(
                mode,
                &Keystroke::parse("?").unwrap(),
                false
            ));
        }
    }

    #[test]
    fn settings_search_shortcut_only_consumes_ctrl_k_and_plain_slash_when_allowed() {
        use super::{Keystroke, settings_search_shortcut};
        let ctrl_k = Keystroke::parse("ctrl-k").unwrap();
        assert!(settings_search_shortcut(&ctrl_k, false, false));
        assert!(settings_search_shortcut(&ctrl_k, true, false));
        assert!(!settings_search_shortcut(&ctrl_k, false, true));

        let slash = Keystroke::parse("/").unwrap();
        assert!(settings_search_shortcut(&slash, false, false));
        assert!(!settings_search_shortcut(&slash, true, false));
        assert!(!settings_search_shortcut(&slash, false, true));

        for raw in [
            "?",
            "shift-/",
            "shift-?",
            "k",
            "ctrl-shift-k",
            "alt-k",
            "ctrl-alt-k",
            "ctrl-shift-/",
        ] {
            let key = Keystroke::parse(raw).unwrap();
            assert!(
                !settings_search_shortcut(&key, false, false),
                "{raw} must not focus settings search"
            );
        }
    }

    #[test]
    fn shifted_symbols_record_as_shift_plus_base_key() {
        use gpui_kit::{Keystroke, Modifiers as GpuiModifiers};
        let mut key = Keystroke::parse("ctrl-shift-1").unwrap();
        key.key = "!".into();
        key.modifiers.shift = true;
        key.modifiers.control = true;
        assert_eq!(super::combo_text(&key).as_deref(), Some("Ctrl+Shift+1"));
        key.key = "?".into();
        key.modifiers.control = true;
        assert_eq!(super::combo_text(&key).as_deref(), Some("Ctrl+Shift+/"));
        key.key = "_".into();
        assert_eq!(super::combo_text(&key).as_deref(), Some("Ctrl+Shift+-"));
        let plain = Keystroke {
            modifiers: GpuiModifiers::default(),
            key: "a".into(),
            ..key
        };
        assert_eq!(super::combo_text(&plain), None);
    }

    #[test]
    fn alt_number_styles_use_temporary_profiles_and_yield_to_user_copy_shortcuts() {
        let mut settings = config::Settings::default();
        assert_eq!(
            alt_style_profile(&settings, "Alt+1").as_deref(),
            Some("standard")
        );
        assert_eq!(
            alt_style_profile(&settings, "Alt+2").as_deref(),
            Some("technical")
        );
        assert_eq!(
            alt_style_profile(&settings, "Alt+3").as_deref(),
            Some("academic")
        );
        assert_eq!(
            alt_style_profile(&settings, "Alt+4").as_deref(),
            Some("natural")
        );
        assert_eq!(
            alt_style_profile(&settings, "Alt+5").as_deref(),
            Some("explain")
        );
        assert_eq!(alt_style_profile(&settings, "Alt+6"), None);
        assert_eq!(alt_style_profile(&settings, "Ctrl+1"), None);

        let custom = config::CustomLlmStyle {
            id: uuid::Uuid::new_v4(),
            name: "Commit 规范".into(),
            short_label: "Commit".into(),
            prompt: "Rewrite into a Conventional Commit message.".into(),
        };
        let custom_code = custom.code();
        settings.custom_styles.push(custom);
        assert_eq!(
            alt_style_profile(&settings, "Alt+6").as_deref(),
            Some(custom_code.as_str())
        );

        settings.hotkeys.app.copy_numbered = "Alt+1".into();
        assert_eq!(settings.hotkeys.numbered_copy(1).as_deref(), Some("Alt+1"));
        // Numbered copy claims the whole Alt+N family, so every style shortcut yields.
        assert_eq!(alt_style_profile(&settings, "Alt+1"), None);
        assert_eq!(alt_style_profile(&settings, "Alt+2"), None);
        assert_eq!(alt_style_profile(&settings, "Alt+6"), None);

        settings
            .hotkeys
            .set_enabled(config::HK_APP_COPY_NUMBERED, false);
        assert_eq!(
            alt_style_profile(&settings, "Alt+1").as_deref(),
            Some("standard")
        );
        assert_eq!(
            alt_style_profile(&settings, "Alt+6").as_deref(),
            Some(custom_code.as_str())
        );
    }

    fn card_with_text(service: Service, text: &str) -> crate::app::CardState {
        let mut card = crate::app::CardState::new(service);
        card.text = text.to_owned();
        card.finished = true;
        card
    }

    #[test]
    fn slash_selection_wraps_and_yields_to_ime_and_ocr() {
        use super::{GlosynApp, move_slash_selection, slash_suggestions};

        let mut model = GlosynApp::for_test();
        model.bubble.source = "/".into();
        model.bubble.dirty = true;
        let items = slash_suggestions(&model);
        assert_eq!(
            items[move_slash_selection(0, true, items.len())].trigger,
            "/zh"
        );
        let last = move_slash_selection(0, false, items.len());
        assert_eq!(last, items.len() - 1);
        assert_eq!(move_slash_selection(last, true, items.len()), 0);
        assert_eq!(move_slash_selection(last, false, 1), 0);
        model.bubble.composing = true;
        assert!(slash_suggestions(&model).is_empty());
        model.bubble.composing = false;
        model.bubble.local_ocr = true;
        assert!(slash_suggestions(&model).is_empty());
    }

    #[test]
    fn minimal_cycle_skips_missing_failed_or_pending_results_and_expires_on_retry() {
        use super::{EngineCycle, GlosynApp, Mode};

        let mut model = GlosynApp::for_test();
        model.mode = Mode::Minimal;
        model.bubble.cards = vec![
            card_with_text(Service::Google, "first"),
            card_with_text(Service::Dictionary, "word"),
            card_with_text(Service::DeepL, "second"),
            card_with_text(Service::Youdao, "partial"),
            card_with_text(Service::OpenAI, "third"),
            crate::app::CardState::new(Service::Baidu),
        ];
        model.bubble.cards[3].error = Some("超时".into());
        let next = EngineCycle::start(&model, true).unwrap();
        let previous = EngineCycle::start(&model, false).unwrap();
        assert_eq!(next.target(&model.bubble.cards), Some(Service::DeepL));
        assert_eq!(previous.target(&model.bubble.cards), Some(Service::OpenAI));
        model.bubble.cards[0].run_id += 1;
        assert_eq!(next.target(&model.bubble.cards), None);
        model.minimal.ocr_text = Some("local".into());
        assert!(EngineCycle::start(&model, true).is_none());
    }

    #[test]
    fn card_selection_moves_from_edges_and_clamps_inside_the_list() {
        assert_eq!(move_card_selection(None, 1, 0), None);
        assert_eq!(move_card_selection(Some(0), -1, 0), None);
        assert_eq!(move_card_selection(None, 1, 2), Some(0));
        assert_eq!(move_card_selection(None, -1, 2), Some(1));
        assert_eq!(move_card_selection(Some(0), 1, 3), Some(1));
        assert_eq!(move_card_selection(Some(1), 1, 3), Some(2));
        assert_eq!(move_card_selection(Some(2), 1, 3), Some(2));
        assert_eq!(move_card_selection(Some(0), -1, 3), Some(0));
        assert_eq!(move_card_selection(Some(2), -1, 3), Some(1));
        assert_eq!(move_card_selection(Some(99), 1, 3), Some(2));
        assert_eq!(move_card_selection(Some(99), -1, 3), Some(1));
    }

    #[test]
    fn copy_button_success_has_no_global_confirmation() {
        let Some(mut clipboard) = crate::selection::isolated_clipboard() else {
            return;
        };
        let mut model = super::GlosynApp::for_test();
        assert!(model.copy_text("retryIntervalMs", Some("source-name-camel")));
        assert_eq!(clipboard.get_text().unwrap(), "retryIntervalMs");
        assert!(model.copy_feedback_active("source-name-camel"));
        assert!(model.notice.is_none() && model.copy_notice.is_none());
        assert!(model.copy_text("retry-interval-ms", Some("source-name-kebab")));
        assert!(model.copy_feedback_active("source-name-camel"));
        assert!(model.copy_feedback_active("source-name-kebab"));
        assert!(!crate::selection::with_busy_clipboard(|| {
            model.copy_text("retryIntervalMs", Some("source-name-camel"))
        }));
        assert!(!model.copy_feedback_active("source-name-camel"));
        assert!(model.copy_feedback_active("source-name-kebab"));
        assert!(model.copy_notice.as_ref().unwrap().error);
    }

    #[test]
    fn selected_card_enter_retries_failed_copy_before_clearing_selection_or_hiding() {
        use super::{GlosynApp, Mode, copy_selected_card};
        let Some(mut clipboard) = crate::selection::isolated_clipboard() else {
            return;
        };
        for pinned in [false, true] {
            let mut model = GlosynApp::for_test();
            clipboard.set_text("先前内容").unwrap();
            model.bubble.pinned = pinned;
            model.bubble.cards = vec![
                card_with_text(Service::Google, "第一张"),
                card_with_text(Service::OpenAI, "**第二张**"),
            ];
            let mut selected = Some(Service::OpenAI);
            assert!(crate::selection::with_busy_clipboard(|| {
                copy_selected_card(&mut model, &mut selected)
            }));
            assert_eq!(
                (selected, model.mode),
                (Some(Service::OpenAI), Mode::Bubble)
            );
            assert_eq!(clipboard.get_text().unwrap(), "先前内容");
            assert!(!model.copy_feedback_active("copy-openai"));
            let error = model.copy_notice.as_ref().unwrap();
            assert!(error.error && error.text.contains("复制失败") && error.text.contains("重试"));

            assert!(copy_selected_card(&mut model, &mut selected));
            assert_eq!(selected, None);
            assert_eq!(model.mode, if pinned { Mode::Bubble } else { Mode::Hidden });
            assert_eq!(clipboard.get_text().unwrap(), "第二张");
            assert!(model.copy_notice.is_none());
            assert_eq!(model.copy_feedback_active("copy-openai"), pinned);
        }
    }

    #[test]
    fn retry_stays_on_the_selected_result_when_an_earlier_card_is_suppressed() {
        use super::{GlosynApp, copy_selected_card};
        let Some(mut clipboard) = crate::selection::isolated_clipboard() else {
            return;
        };
        let mut model = GlosynApp::for_test();
        model.bubble.cards = vec![
            crate::app::CardState::new(Service::Dictionary),
            card_with_text(Service::Google, "已选译文"),
            card_with_text(Service::OpenAI, "下一张"),
        ];
        let mut selected = super::bubble::visible_card_services(&model).get(1).copied();
        assert!(crate::selection::with_busy_clipboard(|| {
            copy_selected_card(&mut model, &mut selected)
        }));
        model.bubble.cards[0].finished = true;
        assert!(copy_selected_card(&mut model, &mut selected));
        assert_eq!(clipboard.get_text().unwrap(), "已选译文");
    }

    #[test]
    fn selected_card_copy_text_returns_completed_translation_or_dictionary_definition() {
        let mut cards = vec![
            card_with_text(Service::OpenAI, "**Hello** world"),
            card_with_text(Service::Dictionary, "/həˈləʊ/\n你好"),
        ];
        assert_eq!(
            selected_card_copy_text(&cards, true, Service::OpenAI).as_deref(),
            Some("**Hello** world")
        );
        assert_eq!(
            selected_card_copy_text(&cards, true, Service::Dictionary).as_deref(),
            Some("/həˈləʊ/\n你好")
        );
        cards[0].streaming = true;
        assert_eq!(selected_card_copy_text(&cards, true, Service::OpenAI), None);
        cards[0].streaming = false;
        cards[0].text.clear();
        assert_eq!(selected_card_copy_text(&cards, true, Service::OpenAI), None);
        assert_eq!(selected_card_copy_text(&cards, true, Service::Google), None);

        let mut dictionary_card = card_with_text(Service::Dictionary, "stale");
        dictionary_card.dictionary = Some(DictionaryEntry {
            headword: "run".into(),
            meanings: "跑".into(),
            phonetic: "rʌn".into(),
            ..Default::default()
        });
        assert_eq!(
            selected_card_copy_text(&[dictionary_card], true, Service::Dictionary).as_deref(),
            Some("/rʌn/\n跑")
        );
    }

    fn dictionary_card(
        service: Service,
        text: &str,
        entry: DictionaryEntry,
    ) -> crate::app::CardState {
        let mut card = card_with_text(service, text);
        card.dictionary = Some(entry);
        card
    }

    #[test]
    fn numbered_copy_follows_visible_cards_and_leaves_pending_slots_in_place() {
        let Some(mut clipboard) = crate::selection::isolated_clipboard() else {
            return;
        };
        let mut model = super::GlosynApp::for_test();
        model.settings.merge_dictionary_cards = true;
        model.bubble.cards = vec![
            dictionary_card(
                Service::Dictionary,
                "跑",
                DictionaryEntry {
                    headword: "run".into(),
                    phonetic: "rʌn".into(),
                    meanings: "跑".into(),
                    ..Default::default()
                },
            ),
            dictionary_card(
                Service::YoudaoWeb,
                "奔跑",
                DictionaryEntry {
                    headword: "run".into(),
                    meanings: "奔跑".into(),
                    ..Default::default()
                },
            ),
            card_with_text(Service::Google, "**运行**"),
        ];
        let copy = |model: &mut super::GlosynApp, number| {
            assert_eq!(
                super::user_hotkey(model, &format!("Ctrl+{number}")),
                Some(true)
            );
            arboard::Clipboard::new().unwrap().get_text().unwrap()
        };
        assert_eq!(copy(&mut model, 2), "运行");
        assert_eq!(copy(&mut model, 1), "/rʌn/\n奔跑");
        assert!(model.copy_feedback_active("copy-dictionary"));
        assert!(model.copy_feedback_active("copy-google"));
        assert!(model.copy_notice.is_none());
        model.bubble.pinned = true;
        for (index, service, expected) in [
            (0, Service::Dictionary, "/rʌn/\n奔跑"),
            (1, Service::Google, "运行"),
        ] {
            clipboard.set_text("旧值").unwrap();
            assert!(super::copy_result_card(&mut model, service));
            assert_eq!(clipboard.get_text().unwrap(), expected);
            clipboard.set_text("旧值").unwrap();
            let mut selected = super::bubble::visible_card_services(&model)
                .get(index)
                .copied();
            assert!(super::copy_selected_card(&mut model, &mut selected));
            assert_eq!(selected, None);
            assert_eq!(clipboard.get_text().unwrap(), expected);
        }
        assert_eq!(super::user_hotkey(&mut model, "Ctrl+Shift+C"), Some(true));
        assert_eq!(clipboard.get_text().unwrap(), "/rʌn/\n奔跑");
        model.settings.merge_dictionary_cards = false;
        assert_eq!(copy(&mut model, 1), "/rʌn/\n跑");
        assert_eq!(copy(&mut model, 2), "奔跑");
        assert_eq!(copy(&mut model, 3), "运行");
        model.bubble.cards[1].streaming = true;
        clipboard.set_text("保留").unwrap();
        assert_eq!(copy(&mut model, 2), "保留");
        let mut selected = Some(Service::YoudaoWeb);
        assert!(super::copy_selected_card(&mut model, &mut selected));
        assert_eq!(selected, Some(Service::YoudaoWeb));
        assert_eq!(clipboard.get_text().unwrap(), "保留");
        model.bubble.cards[1].streaming = false;
        model.bubble.cards[1].text.clear();
        assert_eq!(copy(&mut model, 2), "运行");
    }

    #[test]
    fn selected_card_copy_text_uses_merged_dictionary_definition_when_valid() {
        let offline_entry = || DictionaryEntry {
            headword: "run".into(),
            meanings: "跑".into(),
            phonetic: "rʌn".into(),
            ..Default::default()
        };
        let online_entry = || DictionaryEntry {
            headword: "run".into(),
            meanings: "奔跑".into(),
            ..Default::default()
        };
        let offline = dictionary_card(Service::Dictionary, "/rʌn/\n跑", offline_entry());
        let online = dictionary_card(Service::YoudaoWeb, "奔跑", online_entry());
        let cards = vec![offline, online];

        // The online entry supplies senses while the offline entry fills the missing phonetic.
        assert_eq!(
            selected_card_copy_text(&cards, true, Service::Dictionary).as_deref(),
            Some("/rʌn/\n奔跑")
        );
        // Disabling the merge keeps each card's own definition.
        assert_eq!(
            selected_card_copy_text(&cards, false, Service::Dictionary).as_deref(),
            Some("/rʌn/\n跑")
        );
        assert_eq!(
            selected_card_copy_text(&cards, false, Service::YoudaoWeb).as_deref(),
            Some("奔跑")
        );

        // If the online entry has no senses or meanings, the offline definition is the valid fallback.
        let online_empty = dictionary_card(
            Service::YoudaoWeb,
            "run",
            DictionaryEntry {
                headword: "run".into(),
                phonetic: "wɜːd".into(),
                ..Default::default()
            },
        );
        let offline_senses = dictionary_card(
            Service::Dictionary,
            "/wɜːd/\n词；单词",
            DictionaryEntry {
                headword: "run".into(),
                meanings: "词；单词".into(),
                ..Default::default()
            },
        );
        let merged_fallback = vec![offline_senses, online_empty];
        assert_eq!(
            selected_card_copy_text(&merged_fallback, true, Service::Dictionary).as_deref(),
            Some("/wɜːd/\n词；单词")
        );

        // Mismatched headwords do not merge; copying falls back to the selected card itself.
        let mismatched = dictionary_card(
            Service::Dictionary,
            "/wɔːk/\n走",
            DictionaryEntry {
                headword: "walk".into(),
                meanings: "走".into(),
                phonetic: "wɔːk".into(),
                ..Default::default()
            },
        );
        let other_online = dictionary_card(Service::YoudaoWeb, "跑", online_entry());
        let mismatched_cards = vec![mismatched, other_online];
        assert_eq!(
            selected_card_copy_text(&mismatched_cards, true, Service::Dictionary).as_deref(),
            Some("/wɔːk/\n走")
        );
    }

    #[test]
    fn alt_style_shortcuts_apply_to_bubble_and_plain_minimal_only() {
        use super::Mode;
        assert!(allows_alt_style_shortcut(Mode::Bubble, false, false));
        assert!(allows_alt_style_shortcut(Mode::Bubble, true, true));
        assert!(allows_alt_style_shortcut(Mode::Minimal, false, false));
        assert!(!allows_alt_style_shortcut(Mode::Minimal, true, false));
        assert!(!allows_alt_style_shortcut(Mode::Minimal, false, true));
        assert!(!allows_alt_style_shortcut(Mode::Minimal, true, true));
        assert!(!allows_alt_style_shortcut(Mode::Settings, false, false));
        assert!(!allows_alt_style_shortcut(Mode::Snip, false, false));
        assert!(!allows_alt_style_shortcut(Mode::Hidden, false, false));
    }
}
