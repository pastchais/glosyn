use super::actions::{CardViewMemo, UiAction};
use super::*;
use crate::{
    app::CardState,
    audio::VoiceAccent,
    history, languages, naming,
    translate::{
        DictionaryEntry, Service,
        bilingual::{
            BilingualDoc, BilingualSegment, DocKey, SegmentJobs, SegmentOperation, SegmentRequest,
            has_multiple_segments, segment_page,
        },
    },
};
use gpui_kit::base::{ElementExt, SelectableText, TextSelection};
use gpui_kit::component::scroll::ScrollableElement;
use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Weak,
};

const LOCAL_STATUS: &str = "本次仅本机 · 不联网、不记历史";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DockPage {
    Tools,
    Format,
}

pub(super) struct TermEditor {
    service: Service,
    run_id: u64,
    original: Entity<InputState>,
    translated: Entity<InputState>,
    existing: Option<String>,
    revealed: bool,
}

#[derive(Default)]
pub(super) struct BilingualView {
    open: Cell<bool>,
    active: Cell<Option<(u64, Service)>>,
    doc: RefCell<Option<BilingualDoc>>,
    stamp: Cell<u64>,
    jobs: RefCell<SegmentJobs>,
    errors: RefCell<HashMap<usize, String>>,
    editing: Cell<Option<(usize, bool)>>,
    changed: Cell<bool>,
    page: Cell<usize>,
}

impl BilingualView {
    fn close_segment_editor(&self, segment_id: usize) -> bool {
        if self
            .editing
            .get()
            .is_some_and(|(editing_id, _)| editing_id == segment_id)
        {
            self.editing.set(None);
            true
        } else {
            false
        }
    }

    fn unfinished(&self) -> bool {
        self.open.get()
            && (self.changed.get()
                || self.editing.get().is_some()
                || self.jobs.borrow().has_pending())
    }

    fn is_active(&self, run_id: u64, service: Service) -> bool {
        self.open.get() && self.active.get() == Some((run_id, service))
    }

    fn toggle(&mut self, run_id: u64, service: Service) {
        if self.active.get() == Some((run_id, service)) && self.open.get() {
            self.open.set(false);
        } else {
            self.open.set(true);
            self.active.set(Some((run_id, service)));
        }
        self.bump_stamp();
        self.jobs.borrow_mut().clear();
        self.errors.borrow_mut().clear();
        self.editing.set(None);
        self.page.set(0);
    }

    fn bump_stamp(&self) {
        self.stamp.set(self.stamp.get().wrapping_add(1).max(1));
    }

    fn ensure_doc(
        &self,
        run_id: u64,
        service: Service,
        source_lang: &str,
        target_lang: &str,
        source: &str,
        translation: &str,
    ) -> bool {
        let mut doc = self.doc.borrow_mut();
        if let Some(existing) = doc.as_ref()
            && existing.key.run_id == run_id
            && existing.key.service == service
            && existing.key.source_lang == source_lang
            && existing.key.target_lang == target_lang
            && existing.key.source == source
            && existing.key.base_translation == translation
        {
            return false;
        }
        *doc = Some(BilingualDoc::from_texts(
            DocKey {
                run_id,
                service,
                source_lang: source_lang.to_owned(),
                target_lang: target_lang.to_owned(),
                source: source.to_owned(),
                base_translation: translation.to_owned(),
            },
            source,
            translation,
        ));
        self.jobs.borrow_mut().clear();
        self.errors.borrow_mut().clear();
        self.editing.set(None);
        self.changed.set(false);
        self.page.set(0);
        self.bump_stamp();
        true
    }

    fn markdown(&self) -> Option<String> {
        self.doc.borrow().as_ref().map(BilingualDoc::markdown)
    }

    /// Resolve a stamped click back to the live document so per-segment
    /// closures only carry Copy ids instead of full source/translation keys.
    fn current_segment(&self, stamp: u64, segment_id: usize) -> Option<(DocKey, BilingualSegment)> {
        if !self.open.get() || self.stamp.get() != stamp {
            return None;
        }
        let doc = self.doc.borrow();
        let doc = doc.as_ref()?;
        if let Some((run_id, service)) = self.active.get()
            && (doc.key.run_id != run_id || doc.key.service != service)
        {
            return None;
        }
        Some((doc.key.clone(), doc.segment(segment_id)?.clone()))
    }
}

fn bilingual_field_key(mode: &str, stamp: u64, segment_id: usize, service: Service) -> String {
    format!("bilingual-{mode}-{stamp}-{segment_id}-{}", service.name())
}

fn clear_bilingual_segment_fields<T>(
    fields: &mut HashMap<String, T>,
    stamp: u64,
    segment_id: usize,
    service: Service,
) {
    for mode in ["edit", "refine"] {
        fields.remove(&bilingual_field_key(mode, stamp, segment_id, service));
    }
}

#[derive(Default)]
pub(super) struct HistoryList {
    snapshot: Weak<history::HistoryStore>,
    query: String,
    starred_only: bool,
    starred_count: usize,
    indices: Rc<[usize]>,
    scroll: UniformListScrollHandle,
    /// Keyboard-highlighted position inside `indices`.
    selected: Option<usize>,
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
        // Any rebuild may reorder or remove rows, so the old highlight is stale.
        self.selected = None;
        self.snapshot = snapshot;
        self.query = query.to_owned();
        self.starred_only = starred_only;
        self.starred_count = store.starred_count();
        self.indices = store.search_indices(query, starred_only).into();
    }

    /// Move the keyboard highlight within the filtered rows. Returns false only
    /// when there is nothing to highlight.
    pub(super) fn move_selection(&mut self, delta: isize) -> bool {
        let len = self.indices.len();
        if len == 0 {
            self.selected = None;
            return false;
        }
        let next = match self.selected {
            Some(current) => (current as isize + delta).clamp(0, len as isize - 1) as usize,
            None if delta >= 0 => 0,
            None => len - 1,
        };
        self.selected = Some(next);
        self.scroll.scroll_to_item(next, ScrollStrategy::Nearest);
        true
    }

    /// Original `HistoryStore::entries` index of the highlighted row.
    pub(super) fn selected_index(&self) -> Option<usize> {
        self.selected.and_then(|pos| self.indices.get(pos).copied())
    }

    pub(super) fn selected_position(&self) -> Option<usize> {
        self.selected.filter(|pos| *pos < self.indices.len())
    }

    pub(super) fn clear_selection(&mut self) {
        self.selected = None;
    }

    /// Entry from the snapshot used to build the list, not a later store revision.
    pub(super) fn selected_entry(&self) -> Option<history::HistoryEntry> {
        let store = self.snapshot.upgrade()?;
        let index = self.selected_index()?;
        store.entries.get(index).map(|entry| entry.as_ref().clone())
    }
}

const FLASHCARD_DURATION: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FlashcardRating {
    pub source: String,
    pub target_lang: String,
    pub grade: history::ReviewGrade,
}

#[derive(Clone)]
pub(super) struct FlashcardSession {
    pub deck: Vec<history::HistoryEntry>,
    pub index: usize,
    pub revealed: bool,
    pub known: usize,
    pub hard: usize,
    pub again: usize,
    pub started_at: Instant,
    pub duration: Duration,
    pub finished: bool,
    pub last_ratings: Vec<FlashcardRating>,
}

impl FlashcardSession {
    pub(super) fn start(deck: Vec<history::HistoryEntry>, now: Instant) -> Self {
        Self {
            finished: deck.is_empty(),
            deck,
            index: 0,
            revealed: false,
            known: 0,
            hard: 0,
            again: 0,
            started_at: now,
            duration: FLASHCARD_DURATION,
            last_ratings: Vec::new(),
        }
    }

    pub(super) fn current(&self) -> Option<&history::HistoryEntry> {
        (!self.finished)
            .then(|| self.deck.get(self.index))
            .flatten()
    }

    pub(super) fn deadline(&self) -> Instant {
        self.started_at + self.duration
    }

    pub(super) fn remaining(&self, now: Instant) -> Duration {
        self.deadline().saturating_duration_since(now)
    }

    pub(super) fn remaining_secs(&self, now: Instant) -> u64 {
        if self.finished {
            return 0;
        }
        let millis = self.remaining(now).as_millis() as u64;
        millis.div_ceil(1000)
    }

    pub(super) fn refresh_timeout(&mut self, now: Instant) {
        if !self.finished && now >= self.deadline() {
            self.finish();
        }
    }

    fn finish(&mut self) {
        self.finished = true;
        self.revealed = false;
    }

    pub(super) fn reveal(&mut self, now: Instant) -> bool {
        self.refresh_timeout(now);
        if self.finished || self.revealed || self.index >= self.deck.len() {
            return false;
        }
        self.revealed = true;
        true
    }

    pub(super) fn restart(&mut self, now: Instant) {
        self.index = 0;
        self.revealed = false;
        self.known = 0;
        self.hard = 0;
        self.again = 0;
        self.started_at = now;
        self.finished = self.deck.is_empty();
        self.last_ratings.clear();
    }

    pub(super) fn rate_grade(&mut self, grade: history::ReviewGrade, now: Instant) -> bool {
        self.refresh_timeout(now);
        if self.finished || !self.revealed {
            return false;
        }
        let Some(entry) = self.deck.get(self.index) else {
            self.finish();
            return false;
        };
        self.last_ratings.push(FlashcardRating {
            source: entry.source.clone(),
            target_lang: entry.target_lang.clone(),
            grade,
        });
        match grade {
            history::ReviewGrade::Good => self.known += 1,
            history::ReviewGrade::Hard => self.hard += 1,
            history::ReviewGrade::Again => self.again += 1,
        }
        self.index += 1;
        self.revealed = false;
        if self.index >= self.deck.len() {
            self.finish();
        }
        true
    }

    #[cfg(test)]
    pub(super) fn rate(&mut self, known: bool, now: Instant) -> bool {
        self.rate_grade(history::ReviewGrade::from_bool(known), now)
    }
}

#[derive(Default)]
struct AltFlags {
    primary: bool,
    dictionary: bool,
    suppressed: bool,
    replacing_complete: bool,
    candidate: bool,
    complete: bool,
    in_flight: bool,
    failed: bool,
}

fn alternative_card_included(flags: &AltFlags) -> bool {
    if flags.primary || flags.dictionary || flags.suppressed {
        return false;
    }
    if flags.replacing_complete {
        flags.candidate
    } else {
        flags.complete || flags.in_flight || flags.failed
    }
}

fn show_compare_trigger(
    expanded: bool,
    alternatives: usize,
    has_completed: bool,
    has_inflight: bool,
    has_failed: bool,
    deferred: bool,
    primary_ready: bool,
) -> bool {
    if alternatives == 0 && !deferred {
        return false;
    }
    (expanded && alternatives > 0)
        || has_completed
        || ((has_inflight || has_failed) && primary_ready)
        || (deferred && primary_ready)
}

struct DictionaryPair<'a> {
    anchor: Service,
    offline: &'a CardState,
    online: &'a CardState,
    entry: Cow<'a, DictionaryEntry>,
}

impl DictionaryPair<'_> {
    fn source(&self) -> &CardState {
        if self.online.complete() {
            self.online
        } else {
            self.offline
        }
    }

    fn covers_translation(&self, text: &str) -> bool {
        let text = text.trim();
        self.online.dictionary.is_some()
            || text.eq_ignore_ascii_case(self.entry.headword.trim())
            || text == self.entry.meanings.trim()
            || self.entry.pos_items.iter().any(|item| {
                text == item.meaning.trim()
                    || item.senses.iter().any(|sense| text == sense.meaning.trim())
            })
    }
}

fn dictionary_pair(cards: &[CardState], enabled: bool) -> Option<DictionaryPair<'_>> {
    cached_dictionary_pair(cards, enabled, None)
}

pub(super) fn merged_copy_text(cards: &[CardState], service: Service) -> Option<String> {
    if !matches!(service, Service::Dictionary | Service::YoudaoWeb) {
        return None;
    }
    let pair = dictionary_pair(cards, true)?;
    if pair.anchor != service || !pair.source().complete() {
        return None;
    }
    let text = pair.entry.display_text();
    (!text.trim().is_empty()).then_some(text)
}

fn cached_dictionary_pair<'a>(
    cards: &'a [CardState],
    enabled: bool,
    memo: Option<&'a mut CardViewMemo<DictionaryEntry>>,
) -> Option<DictionaryPair<'a>> {
    if !enabled {
        return None;
    }
    let offline = cards
        .iter()
        .find(|card| card.service == Service::Dictionary)?;
    let online = cards
        .iter()
        .find(|card| card.service == Service::YoudaoWeb)?;
    let anchor = cards
        .iter()
        .find(|card| {
            !card.is_suppressed()
                && matches!(card.service, Service::Dictionary | Service::YoudaoWeb)
        })?
        .service;
    let entry = match (&offline.dictionary, &online.dictionary) {
        (None, None) => return None,
        (Some(entry), None) | (None, Some(entry)) => Cow::Borrowed(entry),
        (Some(local), Some(web)) => {
            if !web
                .headword
                .trim()
                .eq_ignore_ascii_case(local.headword.trim())
            {
                return None;
            }
            if let Some(memo) = memo {
                let entry = memo.get_or_build(offline.run_id, online.run_id, enabled, || {
                    combine_entries(local, web).into_owned()
                });
                Cow::Borrowed(entry)
            } else {
                combine_entries(local, web)
            }
        }
    };
    Some(DictionaryPair {
        anchor,
        offline,
        online,
        entry,
    })
}

fn combine_entries<'a>(
    local: &DictionaryEntry,
    web: &'a DictionaryEntry,
) -> Cow<'a, DictionaryEntry> {
    let mut entry = Cow::Borrowed(web);
    if web.base_lemma.is_none() && local.base_lemma.is_some() {
        entry.to_mut().base_lemma.clone_from(&local.base_lemma);
    }
    if web.phonetic.is_empty() && !local.phonetic.is_empty() {
        entry.to_mut().phonetic.clone_from(&local.phonetic);
    }
    if web.pos_items.is_empty() && web.meanings.trim().is_empty() {
        entry.to_mut().pos_items.clone_from(&local.pos_items);
        entry.to_mut().meanings.clone_from(&local.meanings);
    }
    for form in &local.word_forms {
        if !entry
            .word_forms
            .iter()
            .any(|(_, word)| word.eq_ignore_ascii_case(&form.1))
        {
            entry.to_mut().word_forms.push(form.clone());
        }
    }
    for derivative in &local.derivatives {
        let word = derivative.1.split_whitespace().next();
        if !entry
            .derivatives
            .iter()
            .any(|(_, desc)| desc.split_whitespace().next() == word)
        {
            entry.to_mut().derivatives.push(derivative.clone());
        }
    }
    let mut metadata = web.metadata.clone();
    metadata.merge_from(&local.metadata);
    if metadata != web.metadata {
        entry.to_mut().metadata = metadata;
    }
    entry
}

fn visible_cards<'a>(
    cards: &'a [CardState],
    pair: Option<&'a DictionaryPair<'a>>,
) -> impl Iterator<Item = (&'a CardState, Option<&'a DictionaryPair<'a>>)> + Clone {
    cards
        .iter()
        .filter(|card| !card.is_suppressed())
        .filter_map(move |anchor| {
            let merged =
                pair.filter(|_| matches!(anchor.service, Service::Dictionary | Service::YoudaoWeb));
            merged
                .is_none_or(|pair| pair.anchor == anchor.service)
                .then_some((anchor, merged))
        })
}

pub(super) fn visible_card_services(model: &GlosynApp) -> Vec<Service> {
    let pair = dictionary_pair(
        &model.bubble.cards,
        model.settings.merge_dictionary_cards && !model.replacing(),
    );
    visible_cards(&model.bubble.cards, pair.as_ref())
        .map(|(anchor, _)| anchor.service)
        .collect()
}

pub(super) fn card_anchor(model: &GlosynApp, service: Service) -> Service {
    if matches!(service, Service::Dictionary | Service::YoudaoWeb)
        && !model.replacing()
        && let Some(pair) =
            dictionary_pair(&model.bubble.cards, model.settings.merge_dictionary_cards)
    {
        return pair.anchor;
    }
    service
}

pub(super) fn primary_copy_service(model: &GlosynApp) -> Option<Service> {
    Some(card_anchor(model, model.primary_card()?.service))
}

fn show_naming(app: &GlosynApp, text: &str) -> bool {
    if app.settings.copy_formats.is_empty() || app.replacing() {
        return false;
    }
    if app.bubble.naming_requested {
        return naming::is_convertible_source(text);
    }
    if naming::is_code_identifier(text) {
        return true;
    }
    !app.bubble.from_ocr
        && app.settings.app_scene_presets
        && app
            .bubble
            .active_scene
            .as_ref()
            .is_some_and(|scene| scene.llm_profile.as_deref() == Some("technical"))
        && naming::is_convertible_source_strict(text)
}

fn loading_lines(cx: &App) -> AnyElement {
    let lines = v_flex()
        .w_full()
        .py_1()
        .gap(px(8.))
        .child(style::skeleton(420., 9., cx).max_w(relative(0.94)))
        .child(style::skeleton(340., 9., cx).max_w(relative(0.79)))
        .child(style::skeleton(188., 9., cx).max_w(relative(0.52)));
    style::soft_transition(lines, "translation-loading", cx)
}

fn history_row(
    model: &Entity<GlosynApp>,
    store: &Arc<history::HistoryStore>,
    index: usize,
    height: f32,
    selected: bool,
    cx: &App,
) -> Div {
    let entry = &store.entries[index];
    let (anki_enabled, anki_syncing) = {
        let m = model.read(cx);
        (m.settings.anki.enabled, m.anki_syncing)
    };
    let copy_id = format!("history-copy-{index}-{}", entry.timestamp);
    let copied = model.read(cx).copy_feedback_active(&copy_id);
    let copy_store = Arc::clone(store);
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
        .when(selected, |r| {
            r.bg(cx.theme().accent.opacity(0.14)).rounded(px(6.))
        })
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
            row()
                .gap_1()
                .flex_shrink_0()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .when(entry.lookup_count >= 2, |r| {
                    r.child(format!("×{}", entry.lookup_count))
                })
                .when(!entry.source_app.is_empty(), |r| {
                    let label = source_app_label(&entry.source_app);
                    r.child(
                        div()
                            .px_1()
                            .rounded(px(4.))
                            .bg(cx.theme().secondary)
                            .child(label),
                    )
                })
                .child(history::format_relative_time(entry.timestamp)),
        )
        .child(
            tool(("copy-entry", index), "copy", "复制译文")
                .when(copied, |button| {
                    button.icon(copy_check(cx)).accessibility_label("已复制")
                })
                .on_click(copy_action(model, copy_id, move |model, id| {
                    let entry = &copy_store.entries[index];
                    model.copy_text(&plain_text(&entry.translation), Some(id))
                })),
        )
        .when(anki_enabled && entry.starred, |r| {
            r.child(
                command(("anki-send", index), "发送")
                    .ghost()
                    .disabled(anki_syncing)
                    .accessibility_label("发送此条到 Anki")
                    .tooltip("发送该词条到本机 Anki")
                    .on_click(on_entry(|m, e| m.send_entry_to_anki(e.clone()))),
            )
        })
        .child(
            favorite(("star", index), entry.starred, cx)
                .when(
                    entry.starred && model.read(cx).bubble.history_starred_only,
                    |button| button.label("取消收藏").accessibility_label("取消收藏"),
                )
                .on_click(on_entry(|app, entry| {
                    let entry = entry.clone();
                    app.edit_history(move |store| {
                        store.toggle_star(&entry.source, &entry.target_lang, None)
                    });
                })),
        )
        .when(!entry.starred, |row| {
            row.child(
                tool(("remove", index), "trash", "删除记录")
                    .on_click(on_entry(GlosynApp::delete_history_entry)),
            )
        })
        .when(entry.starred, |row| {
            let model = model.clone();
            let entry = entry.clone();
            row.child(
                tool(("entry-more", index), "ellipsis", "更多操作").dropdown_menu(
                    move |menu, _, _| {
                        let entry = entry.clone();
                        let menu = if anki_enabled {
                            let update = entry.clone();
                            menu.item(
                                PopupMenuItem::new("更新已有卡")
                                    .disabled(anki_syncing)
                                    .on_click(action(&model, move |app| {
                                        app.update_entry_in_anki((*update).clone())
                                    })),
                            )
                            .separator()
                        } else {
                            menu
                        };
                        menu.item(
                            PopupMenuItem::new("删除记录及学习数据")
                                .on_click(action(&model, move |app| {
                                    app.delete_history_entry(&entry)
                                })),
                        )
                    },
                ),
            )
        })
}

fn source_app_label(source_app: &str) -> String {
    let name = source_app
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(source_app)
        .trim();
    let stem = name
        .strip_suffix(".exe")
        .or_else(|| name.strip_suffix(".EXE"))
        .unwrap_or(name);
    stem.to_lowercase().chars().take(14).collect()
}

fn text(id: impl Into<ElementId>, value: String) -> SelectableText {
    SelectableText::new(id, value)
}

fn source_overflows(source: &str, window: &Window, cx: &App) -> bool {
    if source.len() > 320 || source.lines().nth(2).is_some() {
        return true;
    }
    let em = cx.theme().font_size;
    let width = (window.viewport_size().width - px(28.) - em * 8.).max(px(1.));
    let mut run = window.text_style().to_run(source.len());
    run.font.family = cx.theme().font_family.clone();
    let Ok(lines) = window.text_system().shape_text(
        source.to_owned().into(),
        em * 0.875,
        &[run],
        Some(width),
        Some(3),
    ) else {
        return true;
    };
    lines.len()
        + lines
            .iter()
            .map(|line| line.wrap_boundaries().len())
            .sum::<usize>()
        > 2
}

fn minimal_body<'a>(result: &'a str, dictionary: Option<&DictionaryEntry>) -> &'a str {
    let Some(entry) = dictionary.filter(|entry| !entry.headword.trim().is_empty()) else {
        return result;
    };
    let trimmed = result.trim_start();
    let (first, rest) = trimmed.split_once('\n').unwrap_or((trimmed, ""));
    let heading = first.trim().trim_start_matches('#').trim();
    let word = heading.trim_matches(['*', '_', '`']).trim();
    if !word.eq_ignore_ascii_case(entry.headword.trim()) {
        return result;
    }
    let rest = rest.trim_start();
    if rest.trim_end() == entry.meanings.trim() {
        return "";
    }
    rest
}

fn thinking_text(card: &CardState) -> Option<&str> {
    card.thinking
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

fn thinking_expanded(card: &CardState, collapse_default: bool) -> bool {
    card.thinking_expanded.unwrap_or(!collapse_default)
}

fn thinking_section(
    model: &Entity<GlosynApp>,
    card: &CardState,
    id: &str,
    m: &GlosynApp,
    cx: &App,
) -> Option<Div> {
    if m.replacing() {
        return None;
    }
    let thinking = thinking_text(card)?;
    let expanded = thinking_expanded(card, m.settings.collapse_llm_thinking);
    let service = card.service;
    let toggle = command(format!("thinking-toggle-{id}"), "思考过程")
        .ghost()
        .text_xs()
        .px_1()
        .aria_expanded(expanded)
        .icon(Icon::empty().path(if expanded {
            "icons/chevron-down.svg"
        } else {
            "icons/chevron-right.svg"
        }))
        .tooltip("展开或折叠思考过程")
        .on_click(action(model, move |app| app.toggle_thinking(service)));
    let mut section = v_flex().gap_1().child(row().child(toggle));
    if expanded {
        section = section.child(
            div()
                .w_full()
                .min_w_0()
                .pl_3()
                .border_l_2()
                .border_color(cx.theme().border)
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .line_height(relative(1.55))
                .child(thinking.to_owned()),
        );
    }
    Some(section)
}

fn translation_body(
    id: &str,
    result: &markdown::ResultText,
    body: &str,
    streaming: bool,
    local_only: bool,
    cx: &App,
) -> AnyElement {
    if !local_only && result.is_markdown() && body == result.raw.as_ref() {
        return markdown::render_result(id, result, streaming, cx);
    }
    if markdown::looks_like_markdown(body) {
        return markdown::render_markdown_document(id, body, local_only, cx);
    }
    div()
        .w_full()
        .min_w_0()
        .line_height(relative(1.62))
        .child(text(id.to_owned(), body.to_owned()))
        .into_any_element()
}

fn panel_action(
    model: &Entity<GlosynApp>,
    command: UiAction,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    action(model, move |app| match command {
        UiAction::SetPrimary { service } => app.choose_primary(service),
        UiAction::Retry { service } => app.retry_card(service),
        UiAction::RetryMinimal => app.retry_minimal(),
        UiAction::Stop { service } => app.stop_card(service),
        UiAction::OpenServiceSettings { service } => app.open_settings_for_service(service),
        UiAction::BeginSnip => app.begin_snip(),
        UiAction::ToggleCard { service } => {
            if let Some(card) = app
                .bubble
                .cards
                .iter_mut()
                .find(|card| card.service == service)
            {
                card.collapsed = !card.collapsed;
            }
        }
        _ => unreachable!("unsupported result action {command:?}"),
    })
}

#[derive(Debug, PartialEq, Eq)]
enum Repair {
    LanguagePack,
    Screenshot,
    Configure(Service),
    Switch(Service),
    RetryAlternate(Service),
}

fn credential_error(message: &str) -> bool {
    message.starts_with("未配置") || message.contains("凭据") || message.contains("API Key")
}

fn repair_for(message: &str, service: Option<Service>, model: &GlosynApp) -> Option<Repair> {
    if message.contains("OCR") && message.contains("语言包") {
        return Some(Repair::LanguagePack);
    }
    if message.contains("管理员") && (message.contains("窗口") || message.contains("取词")) {
        return Some(Repair::Screenshot);
    }
    let service = service?;
    if credential_error(message) {
        return Some(Repair::Configure(service));
    }
    if model.replacing() || model.bubble.dirty || !message.contains("超时") {
        return None;
    }
    let mut alternatives = model.bubble.cards.iter().filter(|card| {
        card.service != service
            && !matches!(card.service, Service::Dictionary | Service::SavedResult)
    });
    if let Some(card) = alternatives.clone().find(|card| card.complete()) {
        return Some(Repair::Switch(card.service));
    }
    alternatives
        .find(|card| {
            card.error
                .as_deref()
                .is_some_and(|message| !credential_error(message) && message != "已停止生成")
        })
        .map(|card| Repair::RetryAlternate(card.service))
}

impl Panel {
    fn error_bar(
        &self,
        id: &str,
        message: &str,
        service: Option<Service>,
        retry: Option<UiAction>,
        cx: &App,
    ) -> Div {
        let model = self.model.read(cx);
        if model.local_only() && message == crate::app::LOCAL_LOOKUP_MISS {
            return div()
                .py_1()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(message.to_owned());
        }
        let repair = repair_for(message, service, model);
        let needs_language_pack = repair == Some(Repair::LanguagePack);
        let button_id = format!("repair-{id}");
        let mut bar = row().w_full().flex_wrap().gap_1().py_1().text_sm().child(
            div()
                .min_w_0()
                .text_color(cx.theme().danger)
                .child(message.to_owned()),
        );
        if let Some(repair) = repair {
            let button = match repair {
                Repair::LanguagePack => command(button_id, "安装语言包")
                    .on_click(|_, _, cx| cx.open_url("ms-settings:regionlanguage")),
                Repair::Screenshot => command(button_id, "改用截图 OCR")
                    .on_click(panel_action(&self.model, UiAction::BeginSnip)),
                Repair::Configure(service) => command(button_id, "去配置").on_click(panel_action(
                    &self.model,
                    UiAction::OpenServiceSettings { service },
                )),
                Repair::Switch(service) => command(
                    button_id,
                    format!("切换到 {}", service.label(&model.settings.services)),
                )
                .on_click(panel_action(&self.model, UiAction::SetPrimary { service })),
                Repair::RetryAlternate(service) => command(
                    button_id,
                    format!("改用 {}", service.label(&model.settings.services)),
                )
                .on_click(panel_action(&self.model, UiAction::Retry { service })),
            };
            bar = bar.child(button);
        }
        if let Some(retry) = retry
            && !needs_language_pack
            && message != "已停止生成"
            && (service.is_none() || !credential_error(message))
        {
            let label = if retry == UiAction::RetryMinimal {
                model.ocr_retry_label().unwrap_or("重试")
            } else {
                "重试"
            };
            bar = bar.child(
                command(format!("retry-error-{id}"), label)
                    .on_click(panel_action(&self.model, retry)),
            );
        }
        bar
    }

    fn translation_notice(&self, note: &crate::app::Notice, cx: &App) -> AnyElement {
        if note.error && repair_for(&note.text, None, self.model.read(cx)).is_some() {
            return self
                .error_bar("notice", &note.text, None, None, cx)
                .into_any_element();
        }
        notice(note, cx)
    }

    fn result_copy_button(
        &self,
        id: &str,
        service: Service,
        value: markdown::ResultText,
        show_markdown: bool,
        cx: &Context<Self>,
    ) -> Div {
        let mut buttons = row().gap_0().flex_shrink_0();
        if show_markdown && value.is_markdown() {
            let raw = value.raw.clone();
            let markdown_id = format!("{id}-markdown");
            buttons = buttons.child(
                self.copy_label_button(
                    markdown_id,
                    "MD",
                    move |app, button| app.copy_text(&raw, Some(button)),
                    cx,
                )
                .ghost()
                .w(rems(2.5))
                .px_0()
                .tooltip("复制为 Markdown"),
            );
        }
        buttons.child(self.copy_feedback_button(
            id,
            "复制译文纯文本",
            tool(id.to_owned(), "copy", "复制译文纯文本"),
            move |app, _| copy_result_card(app, service),
            cx,
        ))
    }

    fn copy_button(&self, id: &'static str, text: String, cx: &Context<Self>) -> Button {
        self.copy_feedback_button(
            id,
            "复制原文",
            tool(id, "copy", "复制原文").disabled(text.is_empty()),
            move |app, button| app.copy_text(&text, Some(button)),
            cx,
        )
    }
}

fn pos_badge(pos: &str, cx: &App) -> Div {
    let color = Hsla::from(style::pos_ink(pos, cx.theme().is_dark()));
    div()
        .flex_shrink_0()
        .px_1()
        .rounded(px(4.))
        .text_xs()
        .text_color(color)
        .bg(color.opacity(style::POS_BADGE_OPACITY))
        .child(pos.to_owned())
}

impl Panel {
    fn alternative_translations(
        &mut self,
        m: &GlosynApp,
        cx: &Context<Self>,
    ) -> Option<(Button, Option<Div>)> {
        let primary = m.primary_card()?;
        if self.compare_run.is_some_and(|run| run != primary.run_id)
            || self.replacement_editor.is_some()
            || m.replacement_writing()
        {
            self.compare_run = None;
        }
        let expanded = self.compare_run == Some(primary.run_id);
        let primary_ready = primary.complete() || expanded;
        let alternatives: Vec<_> = m
            .bubble
            .cards
            .iter()
            .filter(|card| {
                alternative_card_included(&AltFlags {
                    primary: card.service == primary.service,
                    dictionary: card.service == Service::Dictionary,
                    suppressed: card.is_suppressed(),
                    replacing_complete: m.replacing() && card.complete(),
                    candidate: m
                        .replacement_candidates()
                        .any(|service| service == card.service),
                    complete: card.complete(),
                    in_flight: !card.is_terminal(),
                    failed: card.error.is_some(),
                })
            })
            .collect();
        let has_completed = alternatives.iter().any(|card| card.complete());
        let has_inflight = alternatives.iter().any(|card| !card.is_terminal());
        let has_failed = alternatives.iter().any(|card| card.error.is_some());
        let deferred = m.has_deferred_services();
        if !show_compare_trigger(
            expanded,
            alternatives.len(),
            has_completed,
            has_inflight,
            has_failed,
            deferred,
            primary_ready,
        ) {
            if alternatives.is_empty() && !deferred {
                self.compare_run = None;
            }
            return None;
        }
        let run = primary.run_id;
        let label = if m.replacement_polishing() {
            "其他表达"
        } else {
            "其他译文"
        };
        let trigger = command("compare", label)
            .ghost()
            .selected(expanded)
            .aria_expanded(expanded)
            .dropdown_caret(true)
            .flex_shrink_0()
            .tooltip("查看其他译文，选择后切换当前结果")
            .on_click(cx.listener(move |this, _, _, cx| {
                if expanded {
                    this.pending_compare_scroll = false;
                }
                this.compare_run = (!expanded).then_some(run);
                if !expanded {
                    this.pending_compare_scroll = true;
                    this.model.update(cx, |app, _| {
                        if app.has_deferred_services() {
                            app.dispatch_deferred_services();
                            app.request_ui_refresh();
                        }
                    });
                }
                cx.notify();
            }));
        let list = expanded.then(|| {
            let mut list = v_flex().gap_1();
            for card in &alternatives {
                let service = card.service;
                let preview: String = if !card.is_terminal() {
                    if card.text.trim().is_empty() {
                        String::new()
                    } else {
                        plain_text(&card.text)
                    }
                } else if card.complete() {
                    if let Some(edited) = m.replacement_candidate_text(service) {
                        edited.to_owned()
                    } else if let Some(cached) = self.result_text.get(service) {
                        cached.plain().to_string()
                    } else {
                        card.text.clone()
                    }
                } else if card.error.is_some() {
                    String::new()
                } else {
                    continue;
                };
                let failed = card.error.clone();
                let mut item = v_flex()
                    .id(format!("alternative-{}", service.name()))
                    .gap_1()
                    .p_2()
                    .rounded(px(8.))
                    .bg(cx.theme().muted)
                    .child(
                        row()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(style::dot(style::service_color(service)))
                            .child(service.label(&m.settings.services).to_owned())
                            .child(div().flex_1())
                            .when(card.complete(), |head| {
                                head.child(
                                    command(format!("alt-primary-{}", service.name()), "选用")
                                        .ghost()
                                        .px_1()
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.compare_run = None;
                                            this.focus.focus(window, cx);
                                            this.model.update(cx, |app, _| {
                                                app.choose_primary(service);
                                                app.request_ui_refresh();
                                            });
                                            cx.notify();
                                        })),
                                )
                            }),
                    );
                if let Some(err) = failed {
                    item = item.child(self.error_bar(
                        &format!("alt-{}", service.name()),
                        &err,
                        Some(service),
                        Some(UiAction::Retry { service }),
                        cx,
                    ));
                } else {
                    item = if preview.is_empty() && !card.is_terminal() {
                        item.child(loading_lines(cx))
                    } else {
                        item.child(
                            div()
                                .text_sm()
                                .line_height(relative(1.62))
                                .child(text(format!("alt-text-{}", service.name()), preview)),
                        )
                    };
                }
                list = list.child(item);
            }
            list
        });
        Some((trigger, list))
    }

    fn back_translation_section(&self, model: &GlosynApp, cx: &App) -> Option<Div> {
        if model.replacement_writing()
            || model.replacement_tone_pending()
            || model
                .replacement_text()
                .is_none_or(|text| text.trim().is_empty() || text.contains('\0'))
        {
            return None;
        }
        let check = model
            .replacement_back_translation()
            .filter(|check| check.expanded)?;
        let label = format!("收起回译 · {}", languages::short_name(&check.target_lang));
        let mut section = v_flex()
            .gap_1()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(
                row().child(
                    command("check-back-translation", label)
                        .ghost()
                        .px_1()
                        .aria_expanded(true)
                        .on_click(action(&self.model, GlosynApp::toggle_back_translation)),
                ),
            );
        if check.loading {
            section = section.child("回译中…");
        } else if let Some(error) = &check.error {
            section = section.child(
                row()
                    .flex_wrap()
                    .child(div().text_color(cx.theme().danger).child(error.clone()))
                    .child(
                        command("retry-back-translation", "重试回译").on_click(action(
                            &self.model,
                            GlosynApp::request_replacement_back_translation,
                        )),
                    ),
            );
        } else {
            section = section.child(text("back-translation-text", check.text.clone()));
        }
        Some(section)
    }

    fn processed_source_section(&self, model: &GlosynApp, cx: &App) -> Option<Div> {
        if self.replacement_editor.is_some() || model.replacement_writing() {
            return None;
        }
        let prepared = model.processed_source()?;
        let expanded = model.bubble.show_processed;
        let mut section = v_flex()
            .gap_1()
            .px_3()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(
                row()
                    .flex_wrap()
                    .child(
                        command(
                            "processed-source",
                            if expanded {
                                "收起处理后文本"
                            } else {
                                "查看处理后文本"
                            },
                        )
                        .ghost()
                        .px_1()
                        .aria_expanded(expanded)
                        .on_click(action(&self.model, |app| {
                            app.bubble.show_processed = !app.bubble.show_processed
                        })),
                    )
                    .when(expanded, |row| {
                        row.child(
                            command("use-original-source", "本次用原文重查")
                                .on_click(action(&self.model, GlosynApp::use_original_for_query)),
                        )
                    }),
            );
        if expanded {
            section = section.child(text("processed-text", prepared.to_owned()));
        }
        Some(section)
    }

    fn result_tools(&self, state: &GlosynApp, cx: &Context<Self>) -> Option<Div> {
        let primary = state.primary_card()?;
        if primary.service == Service::Dictionary
            || state.local_only()
            || state.replacement_writing()
            || self.replacement_editor.is_some()
        {
            return None;
        }
        let polishing = state.replacement_polishing();
        let voice = if state.replacing() {
            "replacement"
        } else {
            "minimal"
        };
        let playing = crate::audio::is_playing(voice);
        let label = match (playing, polishing) {
            (true, _) => "停止朗读",
            (_, true) => "朗读结果",
            _ => "朗读译文",
        };
        let mut buttons = row().flex_shrink_0().gap_0().child(
            tool(voice, if playing { "square" } else { "volume-2" }, label)
                .toggled(playing)
                .selected(playing)
                .on_click(action(&self.model, speak_primary)),
        );
        if state.can_open_translation_tools() {
            let edit = if polishing {
                "编辑结果"
            } else {
                "编辑译文"
            };
            buttons = buttons.child(tool("edit-translation", "pencil", edit).on_click(
                cx.listener(|this, _, window, cx| {
                    let ready = this.model.update(cx, |app, _| {
                        if !app.open_translation_tools() {
                            return false;
                        }
                        app.clear_replacement_back_translation();
                        true
                    });
                    if ready {
                        this.start_editing_replacement(window, cx);
                    }
                }),
            ));
        }
        Some(buttons)
    }

    fn polish_button(&self, polishing: bool, cx: &Context<Self>) -> Button {
        let label = if polishing {
            "切回翻译"
        } else {
            "润色原文"
        };
        command("translation-polish", if polishing { label } else { "润色" })
            .ghost()
            .px_1()
            .accessibility_label(label)
            .tooltip(label)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.expanded_dock = None;
                this.focus.focus(window, cx);
                this.model.update(cx, |app, _| {
                    if polishing || app.open_translation_tools() {
                        app.set_replacement_polish(!polishing);
                    }
                    app.request_ui_refresh();
                });
            }))
    }

    fn translation_tools(
        &self,
        state: &GlosynApp,
        word: bool,
        narrow: bool,
        cx: &Context<Self>,
    ) -> Vec<Button> {
        let mut buttons = Vec::new();
        if !state.can_open_translation_tools() || self.replacement_editor.is_some() {
            return buttons;
        }
        let polishing = state.replacement_polishing();
        if word && !polishing && state.can_polish_replacement() {
            buttons.push(self.polish_button(false, cx));
        }
        let option = |id: &'static str,
                      label: &'static str,
                      short: &'static str,
                      expanded,
                      toggle: fn(&mut GlosynApp)| {
            command(id, if narrow { short } else { label })
                .ghost()
                .px_1()
                .selected(expanded)
                .aria_expanded(expanded)
                .accessibility_label(label)
                .tooltip(label)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.expanded_dock = None;
                    this.focus.focus(window, cx);
                    this.model.update(cx, |app, _| {
                        if app.open_translation_tools() {
                            toggle(app);
                            app.request_ui_refresh();
                        }
                    });
                }))
        };
        if state.replacement_back_translation_target().is_some() {
            buttons.push(
                option(
                    "translation-back",
                    "回译核对",
                    "回译",
                    state
                        .replacement_back_translation()
                        .is_some_and(|check| check.expanded),
                    GlosynApp::toggle_back_translation,
                )
                .disabled(state.replacement_tone_pending()),
            );
        }
        if !polishing || state.can_tone_replacement() {
            buttons.push(option(
                "translation-options",
                if polishing {
                    "调整语气"
                } else {
                    "语气与双语"
                },
                if polishing {
                    "语气"
                } else {
                    "语气与双语"
                },
                state.replacement_options_expanded(),
                GlosynApp::toggle_replacement_options,
            ));
        }
        buttons
    }

    fn minimal_markdown(&self, state: &GlosynApp) -> Option<SharedString> {
        if state.local_only() || state.replacing() || state.replacement_writing() {
            return None;
        }
        let card = state.primary_card()?;
        let value = self.result_text.get(card.service)?;
        value.is_markdown().then(|| value.raw.clone())
    }

    fn dock_toggle(&self, page: DockPage, cx: &Context<Self>) -> Button {
        let open = self
            .expanded_dock
            .is_some_and(|(_, _, active)| active == page);
        let button = match (page, open) {
            (DockPage::Tools, false) => tool("translation-more", "ellipsis", "更多操作"),
            (DockPage::Tools, true) => tool("translation-more", "arrow-left", "收起更多操作"),
            (DockPage::Format, false) => tool("copy-format", "chevron-down", "选择复制格式"),
            (DockPage::Format, true) => tool("copy-format", "chevron-up", "收起格式选项"),
        };
        button
            .aria_expanded(open)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.expanded_dock = this
                    .model
                    .read(cx)
                    .primary_card()
                    .filter(|_| !open)
                    .map(|card| (card.run_id, card.service, page));
                cx.notify();
            }))
    }

    fn translation_dock(
        &mut self,
        state: &GlosynApp,
        word: bool,
        width: f32,
        cx: &Context<Self>,
    ) -> (Div, Option<Div>) {
        let mut dock = h_flex()
            .gap(px(4.))
            .items_center()
            .px(px(9.))
            .h(rems(3.))
            .on_scroll(cx.listener(Self::cycle_scroll));
        if self.replacement_editor.is_some()
            || state.local_only()
            || state.replacement_writing()
            || state.minimal.ocr_text.is_some()
            || state.primary_card().is_none()
        {
            self.expanded_dock = None;
            self.compare_run = None;
            return (dock, None);
        }
        let markdown = self.minimal_markdown(state);
        let narrow = width < 390. || word || markdown.is_some() || state.replacement_bilingual();
        let buttons = self.translation_tools(state, word, narrow, cx);
        let (compare, list) = self.alternative_translations(state, cx).unzip();
        let list = list.flatten();
        self.expanded_dock = self.expanded_dock.filter(|&(run, service, page)| {
            state
                .primary_card()
                .is_some_and(|card| card.run_id == run && card.service == service)
                && match page {
                    DockPage::Tools => buttons.len() > 1,
                    DockPage::Format => markdown.is_some(),
                }
        });
        let page = self.expanded_dock.map(|(_, _, page)| page);
        if page == Some(DockPage::Format)
            && let Some(raw) = markdown
        {
            let back = tool("format-back", "arrow-left", "返回翻译操作").on_click(cx.listener(
                |this, _, window, cx| {
                    this.expanded_dock = None;
                    this.focus.focus(window, cx);
                    cx.notify();
                },
            ));
            let copy = self
                .copy_label_button(
                    "minimal-copy-markdown".into(),
                    "复制 Markdown",
                    move |app, button| {
                        if app.local_only()
                            || app.replacing()
                            || !app
                                .primary_card()
                                .is_some_and(|card| card.text == raw.as_ref())
                        {
                            return false;
                        }
                        app.copy_text(raw.as_ref(), Some(button))
                    },
                    cx,
                )
                .ghost()
                .px_1();
            return (dock.child(back).child(copy), list);
        }
        if state.can_show_snip_overlay() {
            dock = dock.child(self.snip_view_switch(false));
        }
        let has_tools = !buttons.is_empty();
        if buttons.len() > 1 {
            dock = dock.child(self.dock_toggle(DockPage::Tools, cx));
            if page == Some(DockPage::Tools) {
                return (dock.children(buttons), list);
            }
        } else {
            dock = dock.children(buttons);
        }
        if let Some(compare) = compare {
            if has_tools {
                dock = dock.child(div().w(px(1.)).h(rems(1.)).bg(cx.theme().border));
            }
            dock = dock.child(compare.px_1());
        }
        (dock, list)
    }

    fn end_local_button(&self) -> Button {
        command("end-local", "结束并清空")
            .ghost()
            .px_1()
            .on_click(action(&self.model, GlosynApp::request_hide))
    }

    fn translation_header(
        &self,
        state: &GlosynApp,
        dictionary: Option<&DictionaryEntry>,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let model = &self.model;
        let locked = state.replacement_writing() || self.replacement_editor.is_some();
        let has_source = state.has_minimal_source();
        let extracted = state.minimal.ocr_text.is_some();
        let ocr = extracted || state.minimal.recognizing || state.ocr_retry_label().is_some();
        let mut repeat = state
            .repeat_snip_label()
            .filter(|_| (ocr || state.bubble.from_ocr) && !state.replacing())
            .map(|label| {
                tool("repeat-snip-mini", "crop", label)
                    .disabled(locked || state.minimal.recognizing)
                    .on_click(action(model, GlosynApp::repeat_last_snip))
            });
        let language = if state.bubble.source_lang != "auto" {
            languages::short_name(&state.bubble.source_lang)
        } else if state.bubble.source_mixed {
            "混合文本"
        } else if state.bubble.detected.is_empty() {
            "自动检测"
        } else {
            languages::short_name(&state.bubble.detected)
        };
        let mut header = row().px(px(14.)).text_sm();
        if state.local_only() {
            let compact = window.viewport_size().width < px(380. * state.active_ui_scale())
                || state.minimal.pinned;
            header = header.child(if compact {
                "本次仅本机"
            } else {
                LOCAL_STATUS
            });
        } else if !has_source {
            header = header.child(if ocr { "本机识别" } else { "划词翻译" });
        } else {
            header = header
                .when(state.bubble.from_ocr, |row| {
                    row.child(Icon::empty().path("icons/crop.svg").small())
                })
                .child(
                    div()
                        .text_color(cx.theme().muted_foreground)
                        .child(language),
                );
        }
        let polishing = state.replacement_polishing();
        if polishing {
            header = header.child("·").child("润色");
        } else if has_source && !state.local_only() {
            header = header.child("→").child(choice(
                command(
                    "translation-language",
                    languages::short_name(&state.bubble.target_lang),
                )
                .disabled(locked)
                .px_1(),
                languages::list()
                    .into_iter()
                    .map(|language| (language.clone(), languages::name(&language).into()))
                    .collect(),
                state.bubble.target_lang.clone(),
                model,
                GlosynApp::set_target_language,
            ));
        }
        header = header
            .child(drag_gap())
            .when(state.minimal.pinned && !state.replacing(), |header| {
                header.child(follow_button(
                    model,
                    state.settings.pin_follow_selection,
                    state.selection_paused,
                    cx,
                ))
            })
            .when(!has_source, |header| header.children(repeat.take()))
            .when(!extracted && !locked && !state.replacing(), |header| {
                header.child(
                    tool("expand", "maximize-2", "展开完整面板")
                        .on_click(action(model, GlosynApp::expand_minimal_to_bubble)),
                )
            })
            .child(pin(state.minimal.pinned, cx).on_click(action(model, GlosynApp::toggle_pin)))
            .child(tool("close", "x", "关闭").on_click(action(model, GlosynApp::request_hide)));
        if !has_source && !state.local_only() {
            return v_flex().pb(px(6.)).child(header);
        }
        let expanded = state.minimal.source_expanded;
        let source = &state.bubble.source;
        let word = dictionary.filter(|entry| source.trim().eq_ignore_ascii_case(&entry.headword));
        let long =
            has_source && word.is_none() && (expanded || source_overflows(source, window, cx));
        let mut original = row()
            .px(px(14.))
            .pb(px(6.))
            .text_sm()
            .text_color(cx.theme().muted_foreground);
        let line = div().flex_1().min_w_0();
        if !has_source {
            original =
                original.child(line.child(if ocr { "本机识别" } else { "离线词典" }));
        } else if let Some(entry) = word {
            let heading = row().flex_1().min_w_0().flex_wrap().child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_base()
                    .font_semibold()
                    .text_color(cx.theme().foreground)
                    .child(source.clone()),
            );
            original = original.child(self.pronunciation(heading, "minimal", entry, cx));
        } else if expanded {
            original = original.child(
                line.on_scroll(|_, _, cx| cx.stop_propagation()).child(
                    div()
                        .id("minimal-original-scroll")
                        .max_h(rems(5.25))
                        .line_height(relative(1.5))
                        .pr_2()
                        .child(text("minimal-original", source.clone()))
                        .overflow_y_scrollbar(),
                ),
            );
        } else {
            original = original.child(
                line.line_clamp(2)
                    .text_ellipsis()
                    .line_height(relative(1.45))
                    .child(source.clone()),
            );
        }
        original = original
            .when(long, |row| {
                row.child(
                    tool(
                        "toggle-original",
                        if expanded {
                            "chevron-up"
                        } else {
                            "chevron-down"
                        },
                        if expanded {
                            "收起原文"
                        } else {
                            "展开原文"
                        },
                    )
                    .aria_expanded(expanded)
                    .on_click(action(model, GlosynApp::toggle_minimal_source)),
                )
            })
            .children(repeat)
            .when(
                polishing
                    || (dictionary.is_none()
                        && state.can_open_translation_tools()
                        && state.can_polish_replacement()),
                |row| row.child(self.polish_button(polishing, cx).disabled(locked)),
            )
            .when(
                has_source && state.minimal_source_copy_id().is_none(),
                |row| row.child(self.copy_button("minimal-source-copy", source.clone(), cx)),
            )
            .when(state.local_only(), |row| row.child(self.end_local_button()))
            .when(!state.local_only() && !state.bubble.from_ocr, |row| {
                row.child(star(model, state, cx).disabled(locked || state.primary_card().is_none()))
            });
        v_flex().child(header).child(original)
    }

    fn translation_actions(
        &self,
        dock: Div,
        state: &GlosynApp,
        edit_blocked: bool,
        cx: &Context<Self>,
    ) -> Div {
        if self.replacement_editor.is_some() {
            let commit = state.replacement_requested();
            let done = command("save-edit", "完成")
                .tooltip("完成编辑  Ctrl+Enter")
                .when(!commit, |button| button.primary())
                .on_click(cx.listener(|this, _, window, cx| {
                    this.finish_editing_replacement(FinishEdit::Save, window, cx)
                }));
            return dock
                .child(
                    command("discard-edit", "取消")
                        .ghost()
                        .tooltip("取消编辑  Esc")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.finish_editing_replacement(FinishEdit::Discard, window, cx)
                        })),
                )
                .child(drag_gap())
                .child(done)
                .when(commit, |dock| {
                    let (label, finish) =
                        match (state.replacement_read_only(), state.replacement_bilingual()) {
                            (true, false) => ("复制", FinishEdit::Copy),
                            (true, true) => ("复制双语", FinishEdit::Copy),
                            (false, false) => ("保存并替换", FinishEdit::Replace),
                            (false, true) => ("保存并替换双语", FinishEdit::Replace),
                        };
                    dock.child(
                        command("commit-edit", label)
                            .primary()
                            .disabled(edit_blocked)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.finish_editing_replacement(finish, window, cx)
                            })),
                    )
                });
        }
        if let Some(id) = state.minimal_source_copy_id() {
            let copy = command(id, "复制原文")
                .icon(Icon::empty().path("icons/copy.svg"))
                .tooltip("复制原文  Enter")
                .when(!state.copy_feedback_active(id), |button| button.primary());
            return dock
                .when(state.minimal.ocr_text.is_some(), |dock| {
                    dock.child(
                        command(
                            "ocr-translate",
                            if state.local_only() {
                                "查词"
                            } else {
                                "翻译"
                            },
                        )
                        .ghost()
                        .on_click(action(&self.model, GlosynApp::translate_ocr_text)),
                    )
                    .child(
                        command("ocr-edit", "编辑原文")
                            .ghost()
                            .on_click(action(&self.model, GlosynApp::expand_minimal_to_bubble)),
                    )
                })
                .child(drag_gap())
                .child(self.copy_feedback_button(
                    id,
                    "复制原文",
                    copy,
                    |app, _| app.copy_minimal_source(),
                    cx,
                ));
        }
        let mut dock = dock.child(drag_gap());
        let Some(card) = state.primary_card() else {
            return dock;
        };
        let polishing = state.replacement_polishing();
        let bilingual = state.replacement_bilingual();
        let can_write = state.can_replace();
        let primary_write = can_write && (state.replacement_requested() || polishing);
        if can_write {
            let label = if polishing {
                "采用"
            } else if bilingual {
                "替换双语"
            } else {
                "替换"
            };
            dock = dock.child(
                command("confirm-write", label)
                    .when(primary_write, |button| button.primary())
                    .tooltip(state.replacement_destination())
                    .on_click(action(&self.model, GlosynApp::confirm_replacement)),
            );
        } else if let Some(value) = state.selection_replacement_candidate(card.service, card.run_id)
        {
            let service = card.service;
            let run_id = card.run_id;
            dock = dock.child(
                command("replace-selection", "替换")
                    .tooltip("替换原应用中的选区")
                    .on_click(action(&self.model, move |app| {
                        app.replace_selection_candidate(service, run_id, value.clone());
                    })),
            );
        }
        let label = if bilingual {
            "复制双语"
        } else if polishing {
            "复制结果"
        } else if card.service == Service::Dictionary {
            "复制释义"
        } else {
            "复制译文"
        };
        let id = if state.replacing() {
            "confirm-replace"
        } else {
            "minimal-copy"
        };
        let service = card_anchor(state, card.service);
        let disabled = state.replacement_writing()
            || (state.replacing()
                && state
                    .replacement_text()
                    .is_none_or(|text| text.trim().is_empty() || text.contains('\0')));
        let copy = command(id, label)
            .icon(Icon::empty().path("icons/copy.svg"))
            .disabled(disabled)
            .when(
                !primary_write && !state.copy_feedback_active(id),
                |button| button.primary(),
            );
        let copy = self.copy_feedback_button(
            id,
            label,
            copy,
            move |app, button| {
                if app.replacing() {
                    app.copy_replacement(button)
                } else {
                    copy_result_card(app, service)
                }
            },
            cx,
        );
        if self.minimal_markdown(state).is_some() {
            let format = self.dock_toggle(DockPage::Format, cx).when(
                !primary_write && !state.copy_feedback_active(id),
                |button| button.primary(),
            );
            dock.child(
                ButtonGroup::new("minimal-copy-group")
                    .flex_shrink_0()
                    .child(copy)
                    .child(format),
            )
        } else {
            dock.child(copy)
        }
    }

    pub(super) fn translation(&mut self, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let model = self.model.clone();
        let m = model.read(cx);
        if self.term_editor.as_ref().is_some_and(|editor| {
            m.local_only()
                || m.replacing()
                || m.bubble.dirty
                || !m.bubble.cards.iter().any(|card| {
                    card.service == editor.service
                        && card.run_id == editor.run_id
                        && card.complete()
                })
        }) {
            self.term_editor = None;
        }
        let mode = self.mode;
        let compact = mode == Mode::Minimal;
        let drag_bar = px(0.)..px(16.);
        let comparing = self
            .compare_run
            .is_some_and(|run| m.primary_card().is_some_and(|c| c.run_id == run));
        self.result_text.sync_with_streaming(
            m.bubble
                .cards
                .iter()
                .filter(|card| {
                    !card.is_suppressed()
                        && (!compact
                            || (!m.replacing()
                                && (Some(card.service) == m.minimal.service
                                    || comparing && card.complete())))
                })
                .map(|card| (card.service, card.text.as_str(), card.streaming)),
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
        if m.local_only() && !compact {
            top = top.child(
                row()
                    .px_3()
                    .py_1()
                    .text_size(rems(13. / 14.))
                    .bg(cx.theme().sidebar)
                    .child(LOCAL_STATUS)
                    .child(div().flex_1())
                    .child(self.end_local_button()),
            );
        }
        if compact {
            let mut memo = self.merged_dictionary.borrow_mut();
            let pair = cached_dictionary_pair(
                &m.bubble.cards,
                m.settings.merge_dictionary_cards
                    && !m.replacing()
                    && m.minimal.ocr_text.is_none()
                    && matches!(
                        m.minimal.service,
                        None | Some(Service::Dictionary | Service::YoudaoWeb)
                    ),
                Some(&mut memo),
            );
            let dictionary = pair
                .as_ref()
                .map(|pair| pair.entry.as_ref())
                .or(m.minimal.dictionary.as_ref());
            let result = minimal_body(m.minimal_text(), dictionary);
            let derived = m
                .minimal
                .service
                .and_then(|service| self.result_text.get(service))
                .cloned()
                .unwrap_or_default();
            let cursor = w.mouse_position();
            let highlighted = if crate::platform::window_is_moving(crate::platform::main_window()) {
                self.mini_drag_from_bar
            } else {
                w.is_window_hovered() && drag_bar.contains(&cursor.y)
            };
            top = top.child(
                div()
                    .id("mini-drag")
                    .h(drag_bar.end)
                    .cursor(CursorStyle::OpenHand)
                    .flex()
                    .justify_center()
                    .items_center()
                    .window_control_area(WindowControlArea::Drag)
                    .on_hover(|_, w, _| w.refresh())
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
            let width = f32::from(w.viewport_size().width) / m.active_ui_scale();
            let word = dictionary.is_some();
            top = top.child(self.translation_header(m, dictionary, w, cx));
            let result_block = |body: AnyElement| {
                if let Some(tools) = self.result_tools(m, cx) {
                    row()
                        .items_start()
                        .child(div().flex_1().min_w_0().child(body))
                        .child(tools)
                } else {
                    div().w_full().min_w_0().child(body)
                }
            };
            content = content
                .px(px(12.))
                .pt(px(9.))
                .pb(px(4.))
                .gap_2()
                .text_size(rems(15. / 14.));
            if self.replacement_editor.is_none()
                && !m.replacement_writing()
                && m.minimal.ocr_text.is_none()
                && let Some(chip) = scene_chip(&model, m, "mini", cx)
            {
                content = content.child(chip);
            }
            if comparing
                && self.replacement_editor.is_none()
                && !m.replacement_writing()
                && let Some(card) = m.primary_card()
            {
                content = content.child(
                    row()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(style::dot(style::service_color(card.service)))
                        .child(card.service.label(&m.settings.services).to_owned())
                        .child("首选"),
                );
            }
            if m.replacing() {
                let locked = m.replacement_writing() || self.replacement_editor.is_some();
                if m.replacement_options_expanded() {
                    let tone_service = m.replacement_tone_service_label();
                    let can_tone = m.can_tone_replacement();
                    let tone_tip = match tone_service {
                        Some(service) => format!("使用 {service} 调整语气"),
                        None => "需启用支持润色的翻译服务（Bilibili 或大模型）".to_owned(),
                    };
                    let mut tone_row = row()
                        .flex_wrap()
                        .items_center()
                        .gap_1()
                        .text_xs()
                        .child(div().text_color(cx.theme().muted_foreground).child("语气"));
                    for (slug, label) in GlosynApp::replacement_tone_options() {
                        let active = m.replacement_toning() == Some(slug);
                        let tip = tone_tip.clone();
                        tone_row = tone_row.child(
                            command(format!("replace-tone-{slug}"), label)
                                .ghost()
                                .text_xs()
                                .h(rems(1.65))
                                .px_1()
                                .selected(active)
                                .disabled(locked || !can_tone)
                                .tooltip(tip)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let request = this
                                        .model
                                        .update(cx, |app, _| app.toggle_replacement_tone(slug));
                                    if let Some((request_id, rx)) = request {
                                        cx.spawn(async move |panel, cx| {
                                            let result = match rx.await {
                                                Ok(result) => result,
                                                Err(_) => Err("语气调整已取消。".to_owned()),
                                            };
                                            let _ = panel.update(cx, |panel, cx| {
                                                panel.model.update(cx, |app, _| {
                                                    app.finish_replacement_tone(request_id, result);
                                                    app.request_ui_refresh();
                                                });
                                                cx.notify();
                                            });
                                        })
                                        .detach();
                                    }
                                    cx.notify();
                                })),
                        );
                    }
                    if m.replacement_tone_pending() {
                        tone_row = tone_row.child(
                            div()
                                .text_color(cx.theme().muted_foreground)
                                .child("调整中…"),
                        );
                    }
                    if !m.replacement_polishing() {
                        tone_row = tone_row.child(div().flex_1()).child(
                            command(
                                "replace-bilingual",
                                if m.replacement_read_only() {
                                    "双语复制"
                                } else {
                                    "双语写回"
                                },
                            )
                            .ghost()
                            .text_xs()
                            .h(rems(1.65))
                            .px_1()
                            .selected(m.replacement_bilingual())
                            .toggled(m.replacement_bilingual())
                            .disabled(locked || !m.can_toggle_replacement_bilingual())
                            .tooltip("写回或复制时，在译文后附上原文")
                            .on_click(action(&model, GlosynApp::toggle_replacement_bilingual)),
                        );
                    }
                    content = content.child(
                        tone_row.child(
                            tool("close-options", "chevron-up", "收起语气选项")
                                .size(rems(1.65))
                                .disabled(locked)
                                .on_click(action(&model, GlosynApp::toggle_replacement_options)),
                        ),
                    );
                }
                if let Some(error) = m.replacement_tone_error() {
                    content =
                        content.child(div().text_xs().text_color(cx.theme().danger).child(error));
                }
                if m.replacement_options_expanded()
                    && let Some(pair) = m.suggested_pair()
                {
                    content = content.child(
                        row()
                            .text_xs()
                            .child(format!(
                                "母语 {}  ·  常用外语 {}",
                                languages::short_name(&pair.native),
                                languages::short_name(&pair.foreign)
                            ))
                            .child(div().flex_1())
                            .child(
                                command("replace-preferences", "采用此设置")
                                    .disabled(locked)
                                    .on_click(action(&model, GlosynApp::accept_suggested_pair)),
                            ),
                    );
                }
            }
            content = content.children(self.processed_source_section(m, cx));
            let show_translation = !result.is_empty()
                && !pair
                    .as_ref()
                    .is_some_and(|pair| pair.covers_translation(result))
                && (m.minimal.service != Some(Service::Dictionary) || dictionary.is_none());
            if let Some(source) = m.minimal.ocr_text.as_deref() {
                content = content.child(text("ocr-source", source.to_owned()));
            } else if let Some(err) = &m.minimal.error {
                let failed = m
                    .bubble
                    .cards
                    .iter()
                    .find(|card| card.error.as_ref() == Some(err))
                    .map(|card| card.service);
                content = content.child(
                    self.error_bar(
                        "minimal",
                        err,
                        failed,
                        ((!m.local_only() || m.ocr_retry_label().is_some())
                            && m.can_retry_minimal())
                        .then_some(UiAction::RetryMinimal),
                        cx,
                    ),
                );
            } else if m.minimal.loading || m.minimal.recognizing {
                if m.minimal.recognizing {
                    content = content.child("正在识别截图文字…");
                } else if dictionary.is_none() || m.replacing() {
                    content = content.child(loading_lines(cx));
                }
            } else if let Some(editor) = &self.replacement_editor {
                content = content.child(
                    Textarea::new(&editor.input)
                        .w_full()
                        .text_size(rems(15. / 14.)),
                );
            } else if m.replacing() {
                if let Some(value) = m.replacement_output_text() {
                    content = content.child(result_block(
                        div()
                            .line_height(relative(1.62))
                            .child(text("replace-preview", value))
                            .into_any_element(),
                    ));
                    if let Some(check) = self.back_translation_section(m, cx) {
                        content = content.child(check);
                    }
                } else {
                    content = content.child(loading_lines(cx));
                }
            } else if show_translation {
                content = content.child(result_block(translation_body(
                    "minimal-result",
                    &derived,
                    result,
                    m.minimal.streaming,
                    m.local_only(),
                    cx,
                )));
            }
            if !m.replacing()
                && m.minimal.ocr_text.is_none()
                && let Some(card) = m
                    .bubble
                    .cards
                    .iter()
                    .find(|card| Some(card.service) == m.minimal.service)
                && let Some(section) = thinking_section(&model, card, "minimal", m, cx)
            {
                content = content.child(section);
            }
            if let Some(d) = dictionary
                && !m.replacing()
                && m.minimal.ocr_text.is_none()
            {
                let entry = self.dictionary("minimal", d, cx);
                content = content.child(if show_translation {
                    entry
                } else {
                    result_block(entry.into_any_element())
                });
            }
            drop(memo);
            if !m.replacing() && m.minimal.ocr_text.is_none() {
                let suggestions = self.cached_suggestions(m, &m.bubble.source);
                if let Some(strip) = spelling_suggestions_bar(&model, m, "mini", &suggestions.1, cx)
                {
                    content = content.child(strip);
                }
            }
            let input = naming_input(m);
            let naming_source = if show_naming(m, input) {
                Some(("minimal", input.to_owned()))
            } else if m.minimal.ocr_text.is_none()
                && !derived.raw.is_empty()
                && m.primary_card()
                    .is_some_and(|card| card.complete() && card.service != Service::Dictionary)
            {
                let plain = derived.plain();
                if !plain.is_empty() && show_naming(m, &plain) && !naming::same_words(input, &plain)
                {
                    Some(("minimal-result", plain.to_string()))
                } else {
                    None
                }
            } else {
                None
            };
            if let Some((prefix, source)) = naming_source {
                content = content.child(
                    div()
                        .pt(px(8.))
                        .text_color(cx.theme().muted_foreground)
                        .child(self.naming_buttons(prefix, &source, w, cx)),
                );
            }
            if let Some(note) = &m.notice
                && m.minimal.error.as_ref() != Some(&note.text)
            {
                bottom = bottom.child(div().px_3().pb_1().child(self.translation_notice(note, cx)));
            }
            let (dock, alternatives) = self.translation_dock(m, word, width, cx);
            if let Some(list) = alternatives {
                content = content.child(list);
            }
            if m.replacement_uses_paste_fallback() && m.can_replace() {
                bottom = bottom.child(
                    div()
                        .px_3()
                        .pb_1()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("通过受保护的剪贴板粘贴到原选区"),
                );
            }
            let issue = if let Some(editor) = &self.replacement_editor {
                m.replacement_edit_issue(editor.key, &editor.input.read(cx).value())
            } else {
                m.replacement_issue().map(str::to_owned)
            };
            let edit_blocked = issue.is_some();
            if let Some(issue) = issue {
                bottom = bottom.child(
                    div()
                        .px_3()
                        .pb_2()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(issue),
                );
            }
            if m.primary_card().is_some() || m.minimal_source_copy_id().is_some() {
                let actions = self.translation_actions(dock, m, edit_blocked, cx);
                #[cfg(test)]
                let actions = {
                    let copy_bounds = self.dock_copy_bounds.clone();
                    actions.on_children_prepainted(move |bounds, _, _| {
                        copy_bounds.set(bounds.last().copied());
                    })
                };
                bottom = bottom.child(actions);
            }
        } else {
            top = top
                .px(px(14.))
                .pt(px(12.))
                .pb(px(12.))
                .gap_2()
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
                                if m.toggle_service_enabled(&name) && m.can_resubmit_source() {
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
            if !m.bubble.show_history {
                self.history_list.clear_selection();
            }
            let has_text = !m.bubble.source.trim().is_empty();
            let has_profiles = super::llm_style_available(m);
            let mut actions = row().flex_wrap().pt_1();
            if has_text {
                if m.bubble.local_ocr {
                    actions = actions.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("本机识别"),
                    );
                } else if !m.bubble.from_ocr {
                    actions = actions.child(speak_button(
                        "source".into(),
                        m.bubble.source.clone(),
                        VoiceAccent::Auto,
                        m,
                    ));
                }
                let copy_source = if m.bubble.from_ocr {
                    self.copy_label_button(
                        "source-copy".into(),
                        "复制原文",
                        |app, button| app.copy_text(&app.bubble.source.clone(), Some(button)),
                        cx,
                    )
                } else {
                    self.copy_button("source-copy", m.bubble.source.clone(), cx)
                };
                actions = actions
                    .child(copy_source)
                    .when(!m.local_only() && !m.bubble.from_ocr, |r| {
                        r.child(star(&model, m, cx))
                    })
                    .when(
                        !m.bubble.from_ocr && m.bubble.source.chars().count() > 100,
                        |row| {
                            row.child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(m.bubble.source.chars().count().to_string()),
                            )
                        },
                    );
            } else {
                actions = actions
                    .child(
                        command(
                            "screenshot",
                            if m.local_only() {
                                "截图查词"
                            } else {
                                "截图翻译"
                            },
                        )
                        .icon(Icon::empty().path("icons/crop.svg"))
                        .ghost()
                        .on_click(panel_action(&model, UiAction::BeginSnip)),
                    )
                    .child(
                        command(
                            "paste",
                            if m.local_only() {
                                "粘贴查词"
                            } else {
                                "粘贴并翻译"
                            },
                        )
                        .icon(Icon::empty().path("icons/clipboard.svg"))
                        .tooltip("支持文本与剪贴板图片")
                        .on_click(action(&model, GlosynApp::paste_and_translate)),
                    )
                    .when_some(m.repeat_snip_label(), |r, label| {
                        r.child(
                            command("repeat-snip-empty", label)
                                .ghost()
                                .on_click(action(&model, GlosynApp::repeat_last_snip)),
                        )
                    });
            }
            if has_profiles {
                let active =
                    crate::translate::style_short_label(m.active_llm_profile(), &m.settings);
                actions = actions.child(
                    command("style-toggle", format!("风格 · {active}"))
                        .ghost()
                        .px_1()
                        .h(rems(1.7))
                        .text_color(cx.theme().muted_foreground)
                        .selected(self.style_bar_expanded)
                        .aria_expanded(self.style_bar_expanded)
                        .tooltip("展开或收起翻译风格  Alt+1~9")
                        .on_click(cx.listener(|panel, _, _, cx| {
                            panel.style_bar_expanded = !panel.style_bar_expanded;
                            cx.notify();
                        })),
                );
            }
            let submit_key = if m.settings.hotkeys.app.submit_with_ctrl_enter {
                "Ctrl+Enter"
            } else {
                "↵"
            };
            let submit_label = if m.local_only() {
                "查词"
            } else if m.viewing_saved_translation() {
                "重新翻译"
            } else {
                "翻译"
            };
            actions = actions
                .child(div().flex_1())
                .when(has_text, |r| {
                    r.child(
                        command("clear", "清空")
                            .ghost()
                            .disabled(m.bubble.composing)
                            .on_click(action(&model, GlosynApp::clear_bubble)),
                    )
                })
                .when(m.can_restore_input(), |row| {
                    row.child(
                        command("restore-input", "恢复原文")
                            .ghost()
                            .tooltip("恢复原文  Ctrl+Z")
                            .on_click(action(&model, GlosynApp::restore_input)),
                    )
                })
                .child(
                    command("submit", format!("{submit_key} {submit_label}"))
                        .selected(has_text && m.bubble.dirty)
                        .disabled(!has_text)
                        .on_click(action(&model, GlosynApp::submit)),
                );
            let suggestions = self.cached_suggestions(m, &m.bubble.source);
            if let Some(input) = &self.composer {
                let composer_focused = input.focus_handle(cx).is_focused(w);
                let well = v_flex()
                    .gap_1()
                    .px(px(12.))
                    .py(px(7.))
                    .rounded(px(8.))
                    .bg(cx.theme().muted)
                    .border_1()
                    .border_color(if composer_focused {
                        cx.theme().ring
                    } else {
                        cx.theme().border.opacity(0.)
                    })
                    .child(
                        Textarea::new(input)
                            .text_size(rems(15. / 14.))
                            .appearance(false)
                            .bordered(false),
                    )
                    .child(actions)
                    .when(show_naming(m, &m.bubble.source), |well| {
                        well.child(self.naming_buttons("source", &m.bubble.source, w, cx))
                    });
                let completions =
                    if m.bubble.dirty && has_text && !m.bubble.composing && !m.bubble.local_ocr {
                        slash_commands_bar(&model, slash_suggestions(m), self.slash_index, cx)
                            .or_else(|| prefix_completions_bar(&model, &suggestions.0, cx))
                    } else {
                        None
                    };
                let composer = v_flex()
                    .gap_1()
                    .child(well)
                    .when_some(completions, |c, bar| c.child(bar));
                top = top.child(composer);
            }
            if !m.local_only()
                && !has_text
                && m.bubble.cards.is_empty()
                && m.ocr_retry_label().is_none()
                && !m.bubble.show_history
                && !m.bubble.show_services
                && let Some(guide) = super::onboarding::empty_state_guide(&model, m, cx)
            {
                content = content.child(div().px(px(14.)).pb_2().child(guide));
            }
            let mut secondary = v_flex().gap_1();
            let mut secondary_used = false;
            if has_profiles && self.style_bar_expanded {
                secondary_used = true;
                let mut profiles = row().flex_wrap().gap_1().child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("翻译风格"),
                );
                for code in crate::translate::all_style_codes(&m.settings) {
                    let short = crate::translate::style_short_label(&code, &m.settings);
                    let desc = crate::translate::style_description(&code, &m.settings);
                    let active = m.active_llm_profile() == code;
                    let click_code = code.clone();
                    profiles = profiles.child(
                        command(format!("style-{code}"), short)
                            .ghost()
                            .h(rems(1.8))
                            .px_2()
                            .selected(active)
                            .tooltip(desc)
                            .on_click(action(&model, move |m| m.set_temp_llm_profile(&click_code))),
                    );
                }
                if m.bubble.llm_profile_override.is_some() {
                    profiles = profiles.child(
                        command("default", "恢复默认")
                            .ghost()
                            .on_click(action(&model, GlosynApp::reset_temp_llm_profile)),
                    );
                }
                secondary = secondary.child(profiles);
            }
            if let Some(chip) = scene_chip(&model, m, "bubble", cx) {
                secondary_used = true;
                secondary = secondary.child(chip);
            }
            if secondary_used {
                top = top.child(secondary);
            }
            if let Some(strip) = spelling_suggestions_bar(&model, m, "bubble", &suggestions.1, cx) {
                top = top.child(strip);
            }
            let mut memo = self.merged_dictionary.borrow_mut();
            let pair = cached_dictionary_pair(
                &m.bubble.cards,
                m.settings.merge_dictionary_cards && !m.replacing(),
                Some(&mut memo),
            );
            let visible = visible_cards(&m.bubble.cards, pair.as_ref())
                .map(|(anchor, merged)| merged.map_or(anchor, |pair| pair.online));
            let count = visible.clone().count();
            let finished = visible.filter(|card| card.is_terminal()).count();
            let show_progress = count > 1 && finished < count;
            if m.bubble.recognizing {
                content = content.child(style::paper(cx).p_3().child("正在识别截图文字…"));
            } else if m.ocr_retry_label().is_some()
                && let Some(error) = &m.minimal.error
            {
                content = content.child(
                    self.error_bar("ocr", error, None, Some(UiAction::RetryMinimal), cx)
                        .px_3(),
                );
            }
            content = content.children(self.processed_source_section(m, cx));
            if count > 0 || m.bubble.lexical.is_some() {
                content = content.child(div().px(px(14.)).py_1().child(self.result_cards(
                    pair.as_ref(),
                    w,
                    cx,
                )));
                if let Some(d) = &m.bubble.lexical
                    && !m.bubble.cards.iter().any(|c| c.dictionary.is_some())
                {
                    content = content.child(
                        style::paper(cx)
                            .mx(px(14.))
                            .p_3()
                            .child(self.dictionary("lexical", d, cx)),
                    );
                }
            } else if !m.bubble.dirty && !m.bubble.cards.is_empty() {
                content = content.child(div().px_3().py_2().child(crate::app::NO_TRANSLATION));
            }
            if let Some(term) = m.pending_result_term() {
                bottom = bottom.child(
                    row()
                        .px(px(14.))
                        .py_1()
                        .gap_2()
                        .text_sm()
                        .text_color(cx.theme().success)
                        .child(style::dot(cx.theme().success))
                        .child("已记术语")
                        .child(div().flex_1().min_w_0().truncate().child(term.to_owned()))
                        .child(
                            command("undo-term", "撤销")
                                .ghost()
                                .px_1()
                                .flex_shrink_0()
                                .accessibility_label("撤销本次记术语")
                                .on_click(action(&model, GlosynApp::undo_result_term)),
                        ),
                );
            }
            if show_progress
                || m.notice.is_some()
                || (has_text && m.last_snip_region.is_some())
                || (m.bubble.pinned && count > 0)
            {
                let mut status = row()
                    .px(px(14.))
                    .py_2()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground);
                if let Some(n) = &m.notice {
                    status = status.child(self.translation_notice(n, cx));
                }
                status = status
                    .flex_wrap()
                    .child(div().flex_1())
                    .when(show_progress, |status| {
                        status.child(format!("进度 {finished}/{count}"))
                    });
                if m.bubble.pinned && count > 0 {
                    status = status.child(follow_button(
                        &model,
                        m.settings.pin_follow_selection,
                        m.selection_paused,
                        cx,
                    ));
                }
                if has_text && let Some(label) = m.repeat_snip_label() {
                    status = status.child(
                        command("repeat-snip", label)
                            .ghost()
                            .on_click(action(&model, GlosynApp::repeat_last_snip)),
                    );
                }
                bottom = bottom.child(status);
            }
        }
        if let Some(message) = &model.read(cx).copy_notice {
            bottom = bottom.child(div().px_3().py_1().child(notice(message, cx)));
        }
        if let Some(controls) = self.clipboard_recovery_controls(cx) {
            bottom = bottom.child(controls.px_3().py_1());
        }
        if !compact && model.read(cx).can_show_snip_overlay() {
            bottom = bottom.child(self.snip_toolbar(false));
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
        let inset = if compact { 10. } else { 0. };
        let results = v_flex()
            .flex_1()
            .min_h_0()
            .when(compact, |results| {
                results
                    .mx(px(inset))
                    .mb(px(inset))
                    .rounded(px(10.))
                    .overflow_hidden()
                    .bg(cx.theme().popover)
            })
            .child({
                let scroll = self.translation_scroll.clone();
                if self.compare_run.is_none() {
                    self.pending_compare_scroll = false;
                }
                let pending = self.pending_compare_scroll;
                let panel = cx.weak_entity();
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("translation-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&scroll)
                            .child(
                                div()
                                    .w_full()
                                    .flex_shrink_0()
                                    .on_children_prepainted(measure(1))
                                    .child(content.flex_shrink_0()),
                            ),
                    )
                    .vertical_scrollbar(&scroll)
                    .on_children_prepainted(move |_, _, cx| {
                        if !pending {
                            return;
                        }
                        let Some(panel) = panel.upgrade() else {
                            return;
                        };
                        let waiting = panel
                            .read_with(cx, |this, cx| this.model.read(cx).has_deferred_services());
                        if waiting {
                            return;
                        }
                        let max = scroll.max_offset().y;
                        if max > px(0.) {
                            scroll.set_offset(point(px(0.), -max));
                            panel.update(cx, |this, _| this.pending_compare_scroll = false);
                        }
                    })
            })
            .child(
                div()
                    .flex_shrink_0()
                    .child(bottom)
                    .on_children_prepainted(measure(2)),
            );
        v_flex()
            .size_full()
            .when(compact, |panel| {
                panel
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, _, _| {
                            this.mini_drag_from_bar = drag_bar.contains(&event.position.y);
                        }),
                    )
                    .on_scroll(cx.listener(|panel, event, window, cx| {
                        if panel.translation_scroll.max_offset().y <= px(0.) {
                            panel.cycle_scroll(event, window, cx);
                        }
                    }))
            })
            .child(
                div()
                    .flex_shrink_0()
                    .child(top)
                    .on_children_prepainted(measure(0)),
            )
            .child(results)
            .on_children_prepainted(move |_, w, cx| {
                let wanted = (sizes.get().iter().sum::<f32>() + inset)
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
        let automatic = m.bubble.source_lang == "auto";
        let source = if !automatic {
            languages::short_name(&m.bubble.source_lang)
        } else if m.bubble.source_mixed {
            "混合"
        } else if m.bubble.detected.is_empty() {
            "自动检测"
        } else {
            languages::short_name(&m.bubble.detected)
        };
        let swappable = m.swappable_source().is_some();
        let swap_label = if swappable {
            "交换语言"
        } else if m.bubble.local_ocr {
            "仅提字模式"
        } else if !m.bubble.source.trim().is_empty()
            && languages::same_language(
                if automatic {
                    &m.bubble.detected
                } else {
                    &m.bubble.source_lang
                },
                &m.bubble.target_lang,
            )
        {
            "请选择不同的目标语"
        } else {
            "识别原文后可交换"
        };
        let route = row()
            .gap_0()
            .h(rems(2.1))
            .flex_shrink_0()
            .items_center()
            .child(choice(
                command("source-language", source)
                    .min_w(rems(3.6))
                    .px_1()
                    .when(automatic, |button| {
                        button.tooltip("自动检测 · 选择原文语言")
                    }),
                opts(true),
                m.bubble.source_lang.clone(),
                model,
                GlosynApp::set_source_language,
            ))
            .child(
                tool(
                    "swap",
                    if automatic {
                        "arrow-right"
                    } else {
                        "arrow-left-right"
                    },
                    swap_label,
                )
                .accessibility_label(swap_label)
                .disabled(!swappable)
                .on_click(action(model, |app| {
                    app.swap_languages();
                })),
            )
            .child(choice(
                command(
                    "target-language",
                    languages::short_name(&m.bubble.target_lang),
                )
                .min_w(rems(3.6))
                .px_1(),
                opts(false),
                m.bubble.target_lang.clone(),
                model,
                GlosynApp::set_target_language,
            ));
        let toolbar = row()
            .flex_shrink_0()
            .gap(px(4.))
            .ml_auto()
            .when(!m.local_only(), |bar| {
                bar.child(
                    tool("services", "sliders-horizontal", "选择翻译服务")
                        .size_6()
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
                    .on_click(action(model, GlosynApp::toggle_history)),
                )
            })
            .when(
                !m.bubble.dirty && m.bubble.cards.iter().any(|c| !c.is_suppressed()),
                |r| {
                    r.child(
                        tool("minimal", "minimize-2", "收起为极简浮窗")
                            .on_click(action(model, GlosynApp::collapse_bubble_to_minimal)),
                    )
                },
            )
            .when(
                m.bubble.pinned && m.bubble.cards.iter().all(CardState::is_suppressed),
                |bar| {
                    bar.child(follow_button(
                        model,
                        m.settings.pin_follow_selection,
                        m.selection_paused,
                        cx,
                    ))
                },
            )
            .child(self.cheatsheet_button(cx))
            .child(div().h(rems(1.)).w(px(1.)).mx_1().bg(cx.theme().border))
            .child(pin(m.bubble.pinned, cx).on_click(action(model, GlosynApp::toggle_pin)))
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
                    .child(self.update_entry(m, cx))
                    .child(route),
            )
            .child(drag_gap().min_w(px(8.)).on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    if event.click_count >= 2 {
                        this.model.update(cx, |m, _| {
                            m.reset_bubble_width();
                            m.request_ui_refresh();
                        });
                    }
                }),
            ))
            .child(toolbar)
    }

    fn update_entry(&self, model: &GlosynApp, cx: &App) -> Div {
        use crate::updater::UpdateState;
        let state = match model.update_state {
            _ if model.local_only() => None,
            UpdateState::Checking => Some("正在检查更新"),
            UpdateState::Available(_) => Some("有新版本，查看更新"),
            UpdateState::Downloading { .. } => Some("正在下载，查看进度"),
            UpdateState::ReadyToRestart { .. } => Some("已准备重启更新"),
            UpdateState::Failed {
                staged: Some(_), ..
            } => Some("安装失败，查看详情"),
            UpdateState::Failed { .. } => Some("更新失败，查看详情"),
            UpdateState::SavingHistory { .. }
            | UpdateState::Installing
            | UpdateState::Restarting => Some("正在安装更新"),
            _ => None,
        };
        let slot = div().w(rems(1.7)).flex_shrink_0();
        if let Some(label) = state {
            return slot.child(
                tool("update-details", "download", label)
                    .size_6()
                    .text_color(cx.theme().accent_foreground)
                    .on_click(action(&self.model, GlosynApp::open_settings_about)),
            );
        }
        if !model.local_only()
            && model
                .whats_new
                .as_ref()
                .is_some_and(|note| note.deferred_banner)
        {
            return slot.child(
                tool("open-whats-new", "info", "查看本版更新内容")
                    .size_6()
                    .text_color(cx.theme().accent_foreground)
                    .on_click(action(&self.model, GlosynApp::open_whats_new)),
            );
        }
        slot.child(style::logo(model.dark, 20.))
            .window_control_area(WindowControlArea::Drag)
    }

    fn toggle_refine_input(
        &mut self,
        service: Service,
        run_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = format!("refine-{}-{run_id}", service.name());
        if self.fields.remove(&key).is_some() {
            self.focus.focus(window, cx);
            cx.notify();
            return;
        }
        self.fields.retain(|name, _| !name.starts_with("refine-"));
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("输入微调指令，回车提交"));
        let submit_key = key.clone();
        let subscription = cx.subscribe_in(
            &input,
            window,
            move |this, input, event: &InputEvent, window, cx| {
                if !matches!(event, InputEvent::PressEnter { .. }) || composing(input, window, cx) {
                    return;
                }
                let instruction = input.read(cx).value().to_string();
                if instruction.trim().is_empty() {
                    return;
                }
                this.fields.remove(&submit_key);
                this.expanded_refine = None;
                this.model.update(cx, |app, _| {
                    if app
                        .bubble
                        .cards
                        .iter()
                        .any(|card| card.service == service && card.run_id == run_id)
                    {
                        app.refine_card(service, instruction);
                        app.request_ui_refresh();
                    }
                });
                this.focus.focus(window, cx);
                cx.notify();
            },
        );
        input.focus_handle(cx).focus(window, cx);
        self.fields.insert(key, (input, subscription, false));
        cx.notify();
    }

    fn refine_actions(&self, card: &CardState, cx: &Context<Self>) -> Div {
        let service = card.service;
        let run_id = card.run_id;
        let id = service.name();
        let field = self.fields.get(&format!("refine-{id}-{run_id}"));
        let mut actions = row().gap_1().flex_wrap();
        for instruction in ["更简洁", "更正式", "更地道", "解释难点"] {
            actions = actions.child(
                command(format!("refine-{id}-{instruction}"), instruction)
                    .secondary()
                    .text_xs()
                    .h(rems(1.65))
                    .px_2()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.expanded_refine = None;
                        this.fields.retain(|name, _| !name.starts_with("refine-"));
                        this.model.update(cx, |app, _| {
                            app.refine_card(service, instruction.to_owned());
                            app.request_ui_refresh();
                        });
                        cx.notify();
                    })),
            );
        }
        actions = actions.child(
            command(format!("refine-custom-{id}"), "自定义…")
                .ghost()
                .text_xs()
                .h(rems(1.65))
                .px_2()
                .selected(field.is_some())
                .aria_expanded(field.is_some())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.toggle_refine_input(service, run_id, window, cx);
                })),
        );
        v_flex()
            .gap_1()
            .pt_1()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(actions)
            .when_some(field, |body, (input, _, _)| {
                body.child(Input::new(input).small().w_full())
            })
    }

    fn edit_term(
        &mut self,
        service: Service,
        run_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.term_editor.is_some() {
            self.focus_term(window, cx);
            return;
        }
        let selected = TextSelection::selected_text(window, cx);
        let model = self.model.clone();
        let app = model.read(cx);
        let Some(card) = app
            .bubble
            .cards
            .iter()
            .find(|card| card.service == service && card.run_id == run_id && card.complete())
        else {
            return;
        };
        let prefill = |text: &str, limit: usize| {
            let text = text.trim();
            if text.chars().count() > limit || text.chars().any(char::is_control) {
                String::new()
            } else {
                text.to_owned()
            }
        };
        let plain = plain_text(&card.text);
        let selected = selected.trim();
        let partial = !selected.is_empty() && selected != plain.trim() && plain.contains(selected);
        let source = if partial {
            String::new()
        } else {
            prefill(&app.bubble.source, 80)
        };
        let target = prefill(if partial { selected } else { &plain }, 160);
        TextSelection::clear(window, cx);
        self.term_editor = Some(TermEditor {
            service,
            run_id,
            original: cx.new(|ctx| {
                InputState::new(window, ctx)
                    .placeholder("原词")
                    .default_value(source)
            }),
            translated: cx.new(|ctx| {
                InputState::new(window, ctx)
                    .placeholder("译法")
                    .default_value(target)
            }),
            existing: None,
            revealed: false,
        });
        self.focus_term(window, cx);
        self.model.read(cx).wake.send();
        cx.notify();
    }

    pub(crate) fn editing_term(&self) -> bool {
        self.term_editor.is_some()
    }

    fn focus_term(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = &self.term_editor {
            let input = if editor.original.read(cx).value().is_empty() {
                &editor.original
            } else {
                &editor.translated
            };
            input.focus_handle(cx).focus(window, cx);
        }
    }

    pub(super) fn term_key(
        &mut self,
        key: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(editor) = &self.term_editor else {
            return false;
        };
        let focused = editor.original.focus_handle(cx).is_focused(window)
            || editor.translated.focus_handle(cx).is_focused(window);
        if key.modifiers != Modifiers::default()
            || !(key.key == "escape" || (focused && key.key == "enter"))
        {
            return false;
        }
        if !composing(&editor.original, window, cx) && !composing(&editor.translated, window, cx) {
            self.finish_term(key.key == "enter", window, cx);
        }
        true
    }

    fn finish_term(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.term_editor else {
            return;
        };
        if save {
            if composing(&editor.original, window, cx) || composing(&editor.translated, window, cx)
            {
                return;
            }
            let source = editor.original.read(cx).value().to_string();
            let target = editor.translated.read(cx).value().to_string();
            let saved = self.model.update(cx, |app, _| {
                let saved = app.save_result_term(editor.service, editor.run_id, &source, &target);
                app.request_ui_refresh();
                saved
            });
            if !saved {
                editor.existing = self.model.read(cx).existing_term(&source, &target);
                editor.revealed = false;
                cx.notify();
                return;
            }
        }
        self.term_editor = None;
        self.focus.focus(window, cx);
        self.model.read(cx).wake.send();
        cx.notify();
    }

    fn term_fields(&self, editor: &TermEditor, cx: &Context<Self>) -> Div {
        let field = |input: &Entity<InputState>| {
            div()
                .flex_1()
                .min_w_0()
                .child(Input::new(input).small().w_full())
        };
        v_flex()
            .gap_1()
            .child(
                row()
                    .child(field(&editor.original))
                    .child("→")
                    .child(field(&editor.translated))
                    .child(
                        command("term-confirm", "保存")
                            .primary()
                            .accessibility_label("保存术语")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.finish_term(true, window, cx)
                            })),
                    )
                    .child(tool("term-cancel", "x", "取消记术语").on_click(
                        cx.listener(|this, _, window, cx| this.finish_term(false, window, cx)),
                    )),
            )
            .child(
                row()
                    .flex_wrap()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("命中时，术语可能随原文发给支持术语表的模型。")
                    .when_some(editor.existing.clone(), |row, existing| {
                        if editor.revealed {
                            row.child(div().text_color(cx.theme().foreground).child(existing))
                        } else {
                            row.child(command("term-existing", "查看已有译法").ghost().on_click(
                                cx.listener(|this, _, _, cx| {
                                    if let Some(editor) = &mut this.term_editor {
                                        editor.revealed = true;
                                        cx.notify();
                                    }
                                }),
                            ))
                        }
                    }),
            )
    }

    fn result_cards(
        &self,
        pair: Option<&DictionaryPair<'_>>,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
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
        for (anchor, merged) in visible_cards(&m.bubble.cards, pair) {
            let card = merged.map_or(anchor, |pair| pair.online);
            let source = merged.map_or(anchor, DictionaryPair::source);
            let dictionary = merged
                .map(|pair| pair.entry.as_ref())
                .or(card.dictionary.as_ref());
            let svc = card.service;
            let derived = self.result_text.get(source.service);
            let id = anchor.service.name();
            let label = match merged {
                Some(pair)
                    if pair.online.dictionary.is_some() && pair.offline.dictionary.is_some() =>
                {
                    "词典 · 离线 + 有道"
                }
                Some(pair) if pair.offline.dictionary.is_some() => "词典 · 离线",
                Some(_) => "词典 · 有道",
                None => svc.label(&m.settings.services),
            };
            let fold_service = anchor.service;
            let can_choose = multiple && card.complete() && svc != Service::Dictionary;
            let selected = primary == Some(svc);
            let speak_id = format!("speak-{}", source.service.name());
            let playing = crate::audio::is_playing(&speak_id);
            let card_focus = self.control_focus(format!("card-{id}"), cx);
            let focused = card_focus.contains_focused(window, cx)
                || self.selected_card == Some(fold_service)
                || (merged.is_some()
                    && matches!(
                        self.selected_card,
                        Some(Service::Dictionary | Service::YoudaoWeb)
                    ));
            let mut secondary =
                row()
                    .gap(px(2.))
                    .when(!playing && !focused && card.error.is_none(), |tools| {
                        tools
                            .opacity(0.68)
                            .group_hover("result-card", |style| style.opacity(1.))
                    });
            let can_refine = card.complete() && svc.supports_polish() && !m.bubble.dirty;
            let refine_open = can_refine && self.expanded_refine == Some((svc, card.run_id));
            if !m.local_only()
                && source.complete()
                && !anchor.collapsed
                && !m.bubble.dirty
                && !m.replacing()
            {
                let service = source.service;
                let run_id = source.run_id;
                let hits = source.glossary_matches;
                secondary = secondary.child(
                    div()
                        .relative()
                        .keep_text_selection(format!("keep-term-{id}"))
                        .child(
                            tool(
                                format!("remember-term-{id}"),
                                "book-open",
                                if hits == 0 {
                                    "记术语 · 可先选中部分译文"
                                } else {
                                    "本次提示词命中了术语 · 点击记术语"
                                },
                            )
                            .selected(
                                self.term_editor
                                    .as_ref()
                                    .is_some_and(|editor| editor.service == service),
                            )
                            .disabled(
                                self.term_editor
                                    .as_ref()
                                    .is_some_and(|editor| editor.service != service),
                            )
                            .when(hits > 0, |button| button.label(format!("术语 {hits}")))
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.edit_term(service, run_id, window, cx);
                                },
                            )),
                        ),
                );
            }
            let can_bilingual = card.complete()
                && !m.replacing()
                && !m.bubble.dirty
                && merged.is_none()
                && !matches!(svc, Service::Dictionary | Service::SavedResult)
                && derived.is_some_and(|value| has_multiple_segments(&m.bubble.source, &value.raw));
            if can_bilingual {
                let run_id = card.run_id;
                let bilingual_open = self.bilingual.is_active(run_id, svc);
                secondary = secondary.child(
                    command(format!("bilingual-toggle-{id}"), "双语对照")
                        .ghost()
                        .px_1()
                        .text_xs()
                        .selected(bilingual_open)
                        .aria_expanded(bilingual_open)
                        .tooltip("多段对齐双语视图")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.bilingual.toggle(run_id, svc);
                            this.fields
                                .retain(|name, _| !name.starts_with("bilingual-"));
                            if !this.bilingual.is_active(run_id, svc) {
                                this.focus.focus(window, cx);
                            }
                            cx.notify();
                        })),
                );
            }
            if can_refine {
                let run_id = card.run_id;
                secondary = secondary.child(
                    command(format!("refine-toggle-{id}"), "微调")
                        .ghost()
                        .px_1()
                        .text_xs()
                        .selected(refine_open)
                        .aria_expanded(refine_open)
                        .tooltip("微调当前译文")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if this.expanded_refine == Some((svc, run_id)) {
                                this.expanded_refine = None;
                                this.fields.retain(|name, _| !name.starts_with("refine-"));
                                this.focus.focus(window, cx);
                            } else {
                                this.expanded_refine = Some((svc, run_id));
                            }
                            cx.notify();
                        })),
                );
            }
            if let Some(value) = derived
                && !value.raw.is_empty()
                && !card.streaming
            {
                let plain = value.plain();
                if !plain.is_empty() {
                    let spoken = if let Some(pair) = merged {
                        SharedString::from(pair.entry.headword.clone())
                    } else {
                        plain
                    };
                    secondary =
                        secondary.child(speak_button(speak_id, spoken, VoiceAccent::Auto, m));
                }
            }
            if card.streaming || !card.finished {
                secondary = secondary.child(
                    tool(format!("stop-{id}"), "square", "停止")
                        .on_click(panel_action(&model, UiAction::Stop { service: svc })),
                );
            } else if svc != Service::SavedResult
                && !m.local_only()
                && (anchor.collapsed
                    || card.error.is_none()
                    || card.error.as_deref() == Some("已停止生成"))
            {
                let tip = if merged.is_some() {
                    "重试有道网页"
                } else if card.has_refinement() {
                    "重试微调"
                } else {
                    "重新翻译"
                };
                secondary = secondary.child(
                    tool(format!("retry-{id}"), "rotate-cw", tip)
                        .on_click(panel_action(&model, UiAction::Retry { service: svc })),
                );
            }
            let mut head = row()
                .flex_wrap()
                .gap_1()
                .child(
                    style::dot(style::service_color(fold_service)).when(!focused, |dot| {
                        dot.opacity(0.55)
                            .group_hover("result-card", |dot| dot.opacity(1.))
                    }),
                )
                .child(
                    command(format!("fold-{id}"), label.to_owned())
                        .ghost()
                        .px_1()
                        .max_w(rems(10.))
                        .text_color(if focused {
                            cx.theme().foreground
                        } else {
                            cx.theme().muted_foreground
                        })
                        .aria_expanded(!anchor.collapsed)
                        .when(anchor.collapsed, |button| {
                            button.icon(Icon::empty().path("icons/chevron-right.svg"))
                        })
                        .tooltip(card.elapsed.map_or_else(
                            || "展开或折叠".to_owned(),
                            |elapsed| format!("耗时 {} ms · 展开或折叠", elapsed.as_millis()),
                        ))
                        .on_click(panel_action(
                            &model,
                            UiAction::ToggleCard {
                                service: fold_service,
                            },
                        )),
                )
                .when(can_choose && selected, |head| {
                    head.child(
                        div()
                            .px_1()
                            .rounded(px(4.))
                            .text_xs()
                            .bg(cx.theme().accent)
                            .text_color(cx.theme().accent_foreground)
                            .child("首选"),
                    )
                })
                .when(can_choose && !selected, |head| {
                    head.child(
                        command(format!("primary-{id}"), "设为首选")
                            .ghost()
                            .px_1()
                            .on_click(panel_action(&model, UiAction::SetPrimary { service: svc })),
                    )
                })
                .child(div().flex_1())
                .child(secondary);
            if source.complete()
                && let Some(value) = derived
            {
                let service = source.service;
                let run_id = source.run_id;
                if !m.replacing()
                    && let Some(replacement) = m.selection_replacement_candidate(service, run_id)
                {
                    head = head.child(
                        tool(
                            format!("replace-selection-{id}"),
                            "replace",
                            "替换原应用中的选区",
                        )
                        .on_click(action(&model, move |app| {
                            app.replace_selection_candidate(service, run_id, replacement.clone());
                        })),
                    );
                }
                if !multiple && !value.is_markdown() {
                    let label = if source.service == Service::Dictionary {
                        "复制释义"
                    } else {
                        "复制译文"
                    };
                    head = head.child(
                        self.copy_label_button(
                            format!("copy-{id}"),
                            label,
                            move |app, _| copy_result_card(app, fold_service),
                            cx,
                        )
                        .primary(),
                    );
                } else {
                    head = head.child(self.result_copy_button(
                        &format!("copy-{id}"),
                        fold_service,
                        value.clone(),
                        true,
                        cx,
                    ));
                }
            }
            let mut body = style::paper(cx)
                .id(format!("result-card-{id}"))
                .group("result-card")
                .track_focus(&card_focus)
                .tab_stop(false)
                .border_1()
                .border_color(cx.theme().border.opacity(0.))
                .when(focused, |card| {
                    card.border_color(cx.theme().accent_foreground)
                })
                .flex()
                .flex_col()
                .px(px(18.))
                .gap(px(10.))
                .pt(px(12.))
                .pb(px(16.))
                .child(head);
            if let Some(editor) = self
                .term_editor
                .as_ref()
                .filter(|editor| editor.service == source.service && editor.run_id == source.run_id)
            {
                body = body.child(self.term_fields(editor, cx));
            }
            if !anchor.collapsed {
                if let Some(pair) = merged
                    && let Some(error) = &pair.offline.error
                {
                    body = body.child(
                        row()
                            .flex_wrap()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().danger)
                                    .child(error.clone()),
                            )
                            .child(command("retry-local-dictionary", "重试离线词典").on_click(
                                action(&model, |app| app.retry_card(Service::Dictionary)),
                            )),
                    );
                }
                if let Some(err) = &card.error {
                    body = body.child(self.error_bar(
                        &id,
                        err,
                        Some(svc),
                        Some(UiAction::Retry { service: svc }),
                        cx,
                    ));
                }
                if can_bilingual
                    && let Some(value) = derived
                    && let Some(section) = self.bilingual_panel(card, value, m, window, cx)
                {
                    body = body.child(section);
                } else if !card.text.is_empty()
                    && (svc != Service::Dictionary || dictionary.is_none())
                    && !merged.is_some_and(|pair| pair.covers_translation(&card.text))
                    && let Some(value) = self.result_text.get(svc)
                {
                    body = body.child(div().w_full().min_w_0().text_size(rems(15. / 14.)).child(
                        translation_body(
                            &format!("result-{id}"),
                            value,
                            &value.raw,
                            card.streaming,
                            m.local_only(),
                            cx,
                        ),
                    ));
                }
                if let Some(section) = thinking_section(&model, card, &id, m, cx) {
                    body = body.child(section);
                }
                if let Some(entry) = dictionary {
                    body = body.child(self.dictionary(&id, entry, cx));
                } else if card.text.is_empty() && !card.finished {
                    body = body.child(loading_lines(cx));
                }
                if card.complete()
                    && let Some(derived) = derived
                    && !m.settings.copy_formats.is_empty()
                {
                    let plain = derived.plain();
                    if show_naming(m, &plain) && !naming::same_words(&m.bubble.source, &plain) {
                        body = body.child(
                            div()
                                .pt_1()
                                .text_color(cx.theme().muted_foreground)
                                .child(self.naming_buttons(&id, &plain, window, cx)),
                        );
                    }
                }
                if refine_open {
                    body = body.child(self.refine_actions(card, cx));
                }
            }
            content = content.child(body);
        }
        content
    }

    fn bilingual_source_lang(m: &GlosynApp) -> &str {
        let detected = m.bubble.detected.trim();
        if !detected.is_empty() && detected != "unknown" && detected != "latin" {
            return detected;
        }
        if !m.bubble.source_lang.is_empty() && m.bubble.source_lang != "auto" {
            return m.bubble.source_lang.as_str();
        }
        ""
    }

    fn bilingual_panel(
        &self,
        card: &CardState,
        value: &markdown::ResultText,
        m: &GlosynApp,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let service = card.service;
        if !self.bilingual.is_active(card.run_id, service) {
            return None;
        }
        self.bilingual.ensure_doc(
            card.run_id,
            service,
            Self::bilingual_source_lang(m),
            &m.bubble.target_lang,
            &m.bubble.source,
            &value.raw,
        );
        let stamp = self.bilingual.stamp.get();
        let doc_ref = self.bilingual.doc.borrow();
        let doc = doc_ref.as_ref()?;
        let segment_count = doc.segments.len();
        let page = segment_page(segment_count, self.bilingual.page.get());
        self.bilingual.page.set(page.page);
        let can_refine_service = service.supports_polish();
        let mut header = row()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().foreground)
                    .child("双语对照"),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(if self.bilingual.changed.get() {
                        format!("{segment_count} 段 · 对照稿已修改")
                    } else {
                        format!("{segment_count} 段")
                    }),
            )
            .child(div().flex_1());
        if page.page_count > 1 {
            let prev_page = page.page.saturating_sub(1);
            let next_page = page.page + 1;
            header = header
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("第 {}/{} 页", page.page + 1, page.page_count)),
                )
                .child(
                    command(format!("bilingual-prev-{stamp}"), "上一页")
                        .ghost()
                        .text_xs()
                        .h(rems(1.65))
                        .px_1()
                        .disabled(page.page == 0)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.set_bilingual_page(stamp, prev_page, window, cx);
                        })),
                )
                .child(
                    command(format!("bilingual-next-{stamp}"), "下一页")
                        .ghost()
                        .text_xs()
                        .h(rems(1.65))
                        .px_1()
                        .disabled(page.page + 1 >= page.page_count)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.set_bilingual_page(stamp, next_page, window, cx);
                        })),
                );
        }
        let copy_id = "bilingual-copy-markdown";
        let copy_panel = cx.weak_entity();
        header = header.child(
            command(copy_id, "复制 Markdown")
                .ghost()
                .text_xs()
                .h(rems(1.65))
                .px_1()
                .tooltip("复制整篇双语 Markdown")
                .when(
                    self.model.read(cx).copy_feedback_active(copy_id),
                    |button| button.icon(copy_check(cx)).accessibility_label("已复制"),
                )
                .on_click(move |_, _, cx| {
                    let _ = copy_panel.update(cx, |panel, cx| {
                        let Some(markdown) = panel.bilingual.markdown() else {
                            return;
                        };
                        panel.model.update(cx, |app, _| {
                            app.copy_text(&markdown, Some(copy_id));
                            app.request_ui_refresh();
                        });
                    });
                }),
        );
        let mut list = v_flex().gap_2();
        for (offset, segment) in doc.segments[page.start..page.end].iter().enumerate() {
            let segment_focus = self.control_focus(format!("segment-{offset}"), cx);
            let seg_id = segment.id;
            let pending = self.bilingual.jobs.borrow().is_pending(seg_id);
            let error = self.bilingual.errors.borrow().get(&seg_id).cloned();
            let editing = self.bilingual.editing.get();
            let refine_active = editing == Some((seg_id, true));
            let edit_active = editing == Some((seg_id, false));
            let can_refine_seg = can_refine_service && !segment.source.trim().is_empty();
            let refine_tip = if !can_refine_service {
                "当前服务不支持微调，请切换支持润色的服务"
            } else if segment.source.trim().is_empty() {
                "该段没有原文，无法微调"
            } else {
                "微调该段译文"
            };
            let emphasized =
                refine_active || edit_active || segment_focus.contains_focused(window, cx);
            let mut actions = row().gap_1().items_center().when(
                !emphasized && !pending && error.is_none(),
                |tools| {
                    tools
                        .opacity(0.)
                        .group_hover("bilingual-segment", |style| style.opacity(1.))
                },
            );
            if pending {
                actions = actions.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("处理中…"),
                );
            }
            actions = actions.child(div().flex_1());
            actions = actions.child(
                command(format!("bilingual-retranslate-{stamp}-{seg_id}"), "重译")
                    .ghost()
                    .text_xs()
                    .h(rems(1.65))
                    .px_1()
                    .disabled(pending || segment.source.trim().is_empty())
                    .tooltip(if segment.source.trim().is_empty() {
                        "该段没有原文，无法重译"
                    } else {
                        "用当前服务重译该段"
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.start_bilingual_request_by_id(
                            stamp,
                            seg_id,
                            SegmentOperation::Retranslate,
                            cx,
                        );
                    })),
            );
            actions = actions.child(
                command(format!("bilingual-refine-{stamp}-{seg_id}"), "微调")
                    .ghost()
                    .text_xs()
                    .h(rems(1.65))
                    .px_1()
                    .selected(refine_active)
                    .aria_expanded(refine_active)
                    .disabled(pending || !can_refine_seg)
                    .tooltip(refine_tip)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.toggle_bilingual_input_by_id(stamp, seg_id, true, window, cx);
                    })),
            );
            actions = actions.child(
                command(format!("bilingual-edit-{stamp}-{seg_id}"), "编辑")
                    .ghost()
                    .text_xs()
                    .h(rems(1.65))
                    .px_1()
                    .selected(edit_active)
                    .aria_expanded(edit_active)
                    .disabled(pending)
                    .tooltip("仅修改该段本地译文")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.toggle_bilingual_input_by_id(stamp, seg_id, false, window, cx);
                    })),
            );
            let mut item = v_flex()
                .id(format!("segment-{stamp}-{seg_id}"))
                .group("bilingual-segment")
                .track_focus(&segment_focus)
                .tab_stop(false)
                .gap_1()
                .p_2()
                .rounded(px(8.))
                .bg(cx.theme().muted)
                .when(emphasized, |item| item.bg(cx.theme().accent))
                .child(actions)
                .child(
                    div()
                        .text_sm()
                        .line_height(relative(1.5))
                        .text_color(cx.theme().muted_foreground)
                        .child(text(
                            format!("segment-source-{seg_id}"),
                            if segment.source.is_empty() {
                                "（无原文）".to_owned()
                            } else {
                                segment.source.clone()
                            },
                        )),
                )
                .child(div().text_sm().line_height(relative(1.6)).child(text(
                    format!("segment-target-{seg_id}"),
                    if segment.translation.is_empty() {
                        "（尚未翻译）".to_owned()
                    } else {
                        segment.translation.clone()
                    },
                )));
            if refine_active || edit_active {
                let mode = if refine_active { "refine" } else { "edit" };
                let field_key = bilingual_field_key(mode, stamp, seg_id, service);
                if let Some((input, _, _)) = self.fields.get(&field_key) {
                    item = item.child(Input::new(input).small().w_full());
                }
            }
            if let Some(error) = error {
                item = item.child(div().text_xs().text_color(cx.theme().danger).child(error));
            }
            list = list.child(item);
        }
        let section = v_flex()
            .gap_2()
            .pt_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(header);
        Some(if segment_count == 0 {
            section.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("暂无可对照的段落。"),
            )
        } else {
            section.child(list)
        })
    }

    fn set_bilingual_page(
        &mut self,
        stamp: u64,
        requested: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.bilingual.stamp.get() != stamp || !self.bilingual.open.get() {
            return;
        }
        let count = self
            .bilingual
            .doc
            .borrow()
            .as_ref()
            .map_or(0, |doc| doc.segments.len());
        let page = segment_page(count, requested).page;
        if self.bilingual.page.get() == page {
            return;
        }
        self.bilingual.page.set(page);
        let had_editing = self.bilingual.editing.get().is_some();
        if had_editing {
            self.focus.focus(window, cx);
        }
        cx.notify();
    }

    fn start_bilingual_request_by_id(
        &mut self,
        stamp: u64,
        segment_id: usize,
        operation: SegmentOperation,
        cx: &mut Context<Self>,
    ) {
        let Some((key, segment)) = self.bilingual.current_segment(stamp, segment_id) else {
            return;
        };
        self.start_bilingual_request(&key, &segment, operation, cx);
    }

    fn toggle_bilingual_input_by_id(
        &mut self,
        stamp: u64,
        segment_id: usize,
        refine: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((key, segment)) = self.bilingual.current_segment(stamp, segment_id) else {
            return;
        };
        self.toggle_bilingual_input(&key, &segment, refine, window, cx);
    }

    fn start_bilingual_request(
        &mut self,
        key: &DocKey,
        segment: &BilingualSegment,
        operation: SegmentOperation,
        cx: &mut Context<Self>,
    ) {
        if !self.bilingual.open.get() || self.bilingual.jobs.borrow().is_pending(segment.id) {
            return;
        }
        let valid = {
            let doc = self.bilingual.doc.borrow();
            doc.as_ref().is_some_and(|doc| {
                doc.key == *key
                    && doc.segment(segment.id).is_some_and(|current| {
                        current.source == segment.source
                            && current.translation == segment.translation
                    })
            })
        };
        if !valid {
            return;
        }
        let Some(request) = self.bilingual.jobs.borrow_mut().begin(key, segment) else {
            return;
        };
        self.bilingual.errors.borrow_mut().remove(&segment.id);
        self.bilingual.close_segment_editor(segment.id);
        clear_bilingual_segment_fields(
            &mut self.fields,
            self.bilingual.stamp.get(),
            segment.id,
            key.service,
        );
        let request_segment = segment.clone();
        let key_for_app = key.clone();
        let Some(rx) = self.model.update(cx, |app, _| {
            app.request_bilingual_segment(&key_for_app, &request_segment, operation)
        }) else {
            self.bilingual.jobs.borrow_mut().cancel(request.segment_id);
            self.bilingual
                .errors
                .borrow_mut()
                .insert(segment.id, "异步运行时未初始化，无法处理该段。".into());
            return;
        };
        let request_for_finish = request.clone();
        cx.spawn(async move |panel, cx| {
            let result = match rx.await {
                Ok(result) => result,
                Err(_) => Err("该段请求已取消。".into()),
            };
            let _ = panel.update(cx, |panel, cx| {
                let live = {
                    let app = panel.model.read(cx);
                    !app.bubble.dirty
                        && !app.replacing()
                        && app.bubble.source == request_for_finish.key.source
                        && app.bubble.target_lang == request_for_finish.key.target_lang
                        && Self::bilingual_source_lang(app) == request_for_finish.key.source_lang
                        && app.bubble.cards.iter().any(|card| {
                            card.run_id == request_for_finish.key.run_id
                                && card.service == request_for_finish.key.service
                                && card.complete()
                                && card.text == request_for_finish.key.base_translation
                        })
                };
                panel.finish_bilingual_request(&request_for_finish, result, live);
                panel.model.update(cx, |app, _| app.request_ui_refresh());
                cx.notify();
            });
        })
        .detach();
    }

    fn finish_bilingual_request(
        &mut self,
        request: &SegmentRequest,
        result: Result<String, String>,
        live: bool,
    ) {
        if !self.bilingual.open.get()
            || self.bilingual.active.get() != Some((request.key.run_id, request.key.service))
        {
            return;
        }
        if !self.bilingual.jobs.borrow_mut().finish(request) {
            return;
        }
        if !live {
            return;
        }
        let mut doc_ref = self.bilingual.doc.borrow_mut();
        let Some(doc) = doc_ref.as_mut() else {
            return;
        };
        if !doc.matches_request(request) {
            return;
        }
        match result {
            Ok(text) if !text.trim().is_empty() => {
                if doc.apply_result(request, text.trim()) {
                    self.bilingual.changed.set(true);
                }
                self.bilingual
                    .errors
                    .borrow_mut()
                    .remove(&request.segment_id);
            }
            Ok(_) => {
                self.bilingual
                    .errors
                    .borrow_mut()
                    .insert(request.segment_id, "服务未返回该段的调整结果。".into());
            }
            Err(error) => {
                self.bilingual.errors.borrow_mut().insert(
                    request.segment_id,
                    if error.trim().is_empty() {
                        "该段处理失败，请重试。".into()
                    } else {
                        error
                    },
                );
            }
        }
    }

    fn apply_bilingual_edit(
        &mut self,
        key: &DocKey,
        segment_id: usize,
        source: &str,
        old_translation: &str,
        text: String,
    ) {
        let Some(text) = (!text.trim().is_empty()).then(|| text.trim().to_owned()) else {
            return;
        };
        let mut doc_ref = self.bilingual.doc.borrow_mut();
        let Some(doc) = doc_ref.as_mut() else {
            return;
        };
        if doc.key != *key {
            return;
        }
        let Some(current) = doc.segment(segment_id) else {
            return;
        };
        if current.source != source || current.translation != old_translation {
            return;
        }
        if text != old_translation && doc.update_translation(segment_id, text) {
            self.bilingual.changed.set(true);
        }
        drop(doc_ref);
        self.bilingual.jobs.borrow_mut().cancel(segment_id);
        self.bilingual.errors.borrow_mut().remove(&segment_id);
    }

    pub(crate) fn has_bilingual_work(&self, cx: &App) -> bool {
        let model = self.model.read(cx);
        self.bilingual.unfinished()
            && !model.bubble.dirty
            && model
                .bubble
                .cards
                .iter()
                .any(|card| self.bilingual.is_active(card.run_id, card.service))
    }

    fn toggle_bilingual_input(
        &mut self,
        key: &DocKey,
        segment: &BilingualSegment,
        refine: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let valid = {
            let doc = self.bilingual.doc.borrow();
            self.bilingual.open.get()
                && self.bilingual.active.get() == Some((key.run_id, key.service))
                && doc.as_ref().is_some_and(|doc| {
                    doc.key == *key
                        && doc.segment(segment.id).is_some_and(|current| {
                            current.source == segment.source
                                && current.translation == segment.translation
                        })
                })
        };
        if !valid {
            return;
        }
        if refine && !key.service.supports_polish() {
            return;
        }
        let stamp = self.bilingual.stamp.get();
        let mode = if refine { "refine" } else { "edit" };
        let field_key = bilingual_field_key(mode, stamp, segment.id, key.service);
        if self.bilingual.editing.get() == Some((segment.id, refine)) {
            self.fields.remove(&field_key);
            self.bilingual.close_segment_editor(segment.id);
            self.focus.focus(window, cx);
            cx.notify();
            return;
        }
        if let Some(input) = self
            .fields
            .get(&field_key)
            .map(|(input, _, _)| input.clone())
        {
            self.bilingual.editing.set(Some((segment.id, refine)));
            input.focus_handle(cx).focus(window, cx);
            cx.notify();
            return;
        }
        let initial = if refine {
            String::new()
        } else {
            segment.translation.clone()
        };
        let hint = if refine {
            "输入微调指令，回车提交"
        } else {
            "修改该段译文，回车保存"
        };
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(hint)
                .default_value(initial)
        });
        let key_for_sub = key.clone();
        let segment_for_sub = segment.clone();
        let field_key_for_sub = field_key.clone();
        let subscription = cx.subscribe_in(
            &input,
            window,
            move |this, input, event: &InputEvent, window, cx| {
                if !matches!(event, InputEvent::PressEnter { .. }) || composing(input, window, cx) {
                    return;
                }
                let value = input.read(cx).value().to_string();
                if value.trim().is_empty() {
                    return;
                }
                this.fields.remove(&field_key_for_sub);
                this.bilingual.editing.set(None);
                if refine {
                    this.start_bilingual_request(
                        &key_for_sub,
                        &segment_for_sub,
                        SegmentOperation::Refine { instruction: value },
                        cx,
                    );
                } else {
                    this.apply_bilingual_edit(
                        &key_for_sub,
                        segment_for_sub.id,
                        &segment_for_sub.source,
                        &segment_for_sub.translation,
                        value,
                    );
                }
                this.focus.focus(window, cx);
                cx.notify();
            },
        );
        input.focus_handle(cx).focus(window, cx);
        self.fields.insert(field_key, (input, subscription, false));
        self.bilingual.editing.set(Some((segment.id, refine)));
        cx.notify();
    }

    fn pronunciation(&self, mut head: Div, prefix: &str, entry: &DictionaryEntry, cx: &App) -> Div {
        let model = self.model.read(cx);
        let compact = self.mode == Mode::Minimal;
        let voice = |key: &str, accent, label: String| {
            let id = format!("{prefix}-{key}");
            let tip = if crate::audio::is_playing(&id) {
                "停止朗读"
            } else {
                match accent {
                    VoiceAccent::Us => "朗读原词（美式）",
                    VoiceAccent::Uk => "朗读原词（英式）",
                    _ => "朗读原词",
                }
            };
            speak_button(id, entry.headword.clone(), accent, model)
                .when(!label.is_empty(), |button| button.label(label))
                .when(compact, |button| button.ghost().px_1())
                .when(!compact, |button| button.secondary())
                .accessibility_label(tip)
                .tooltip(tip)
        };
        for (key, label, phonetic, accent) in [
            ("us", "美", &entry.us_phonetic, VoiceAccent::Us),
            ("uk", "英", &entry.uk_phonetic, VoiceAccent::Uk),
        ] {
            if !phonetic.is_empty() {
                head = head.child(voice(key, accent, format!("{label} /{phonetic}/")));
            }
        }
        if entry.uk_phonetic.is_empty() && entry.us_phonetic.is_empty() {
            if !entry.phonetic.is_empty() {
                head = head.child(voice(
                    "ipa",
                    VoiceAccent::Auto,
                    format!("/{}/", entry.phonetic),
                ));
            } else if compact {
                head = head.child(voice("word", VoiceAccent::Auto, String::new()));
            }
        }
        head
    }

    fn dictionary(&self, prefix: &str, d: &DictionaryEntry, cx: &Context<Self>) -> Div {
        let m = self.model.read(cx);
        let mut out = v_flex().gap(px(6.));
        let compact = self.mode == Mode::Minimal;
        let show_headword = !compact || !m.bubble.source.trim().eq_ignore_ascii_case(&d.headword);
        let mut head = row().flex_wrap();
        if show_headword {
            head = head.child(title(d.headword.clone()).text_size(rems(1.25)));
            head = self.pronunciation(head, prefix, d, cx);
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
        if show_headword || d.base_lemma.is_some() {
            out = out.child(head);
        }
        let tags = d.metadata.display_tags();
        if !compact && !tags.is_empty() {
            let mut tag_row = row().flex_wrap().gap_1();
            for tag in tags.iter().take(8) {
                tag_row = tag_row.child(
                    div()
                        .px_1()
                        .rounded(px(4.))
                        .text_xs()
                        .bg(cx.theme().secondary)
                        .text_color(cx.theme().muted_foreground)
                        .child(tag.clone()),
                );
            }
            out = out.child(tag_row);
        }
        for (i, p) in d
            .resolved_pos_items()
            .iter()
            .take(if compact { 5 } else { usize::MAX })
            .enumerate()
        {
            let id = format!("{prefix}-{}-{i}", d.headword);
            let entries = p.resolved_senses();
            let expanded = self.expanded_senses.contains(&id);
            if entries.len() > 1 && !p.pos.is_empty() {
                out = out.child(
                    row().child(pos_badge(&p.pos, cx)).child(
                        div()
                            .text_xs()
                            .text_color(style::pos_ink(&p.pos, cx.theme().is_dark()))
                            .child(crate::translate::pos_chinese_label(&p.pos)),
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
                if !sense.example_en.is_empty() || !sense.example_zh.is_empty() {
                    let tag = format!("{id}-ex-{j}");
                    let show = self.expanded_senses.contains(&tag);
                    line = line.child(
                        command(tag.clone(), if show { "收起例句" } else { "看例句" })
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
                        let example = format!("{}\n{}", sense.example_en, sense.example_zh)
                            .replace("<b>", "")
                            .replace("</b>", "");
                        out = out.child(
                            div()
                                .pl_3()
                                .py_1()
                                .border_l_2()
                                .border_color(cx.theme().border)
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(text(
                                    format!("example-{id}-{j}"),
                                    example.trim().to_owned(),
                                )),
                        );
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
        if compact {
            return out;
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
                self.copy_label_button(
                    format!("{prefix}-form-{i}"),
                    format!("{label} · {val}"),
                    move |app, button| app.copy_text(&val, Some(button)),
                    cx,
                )
                .tooltip("复制词形"),
            );
        }
        if !d.word_forms.is_empty() {
            out = out.child(forms.pt_1());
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
                                m.translate_in_place(word.clone())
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
        let (starred, query, store, row_height, max_height, ui_scale) = {
            let m = model.read(cx);
            (
                m.bubble.history_starred_only,
                m.bubble.history_query.clone(),
                Arc::clone(&m.history),
                44. * m.active_ui_scale(),
                m.max_bubble_height(),
                m.active_ui_scale(),
            )
        };
        self.history_list.filter(&store, &query, starred);
        let searching = !query.trim().is_empty();
        let now = Instant::now();
        if let Some(session) = self.flashcard.as_mut() {
            session.refresh_timeout(now);
        }
        let search = self.field(
            "history-filter".into(),
            query,
            FieldKind::Text("搜索原文或译文"),
            window,
            cx,
            |m, v| m.bubble.history_query = v,
        );
        let (context_vocab_enabled, anki_enabled, anki_syncing) = {
            let m = model.read(cx);
            (
                m.settings.context_vocab_enabled,
                m.settings.anki.enabled,
                m.anki_syncing,
            )
        };
        let header = row()
            .flex_wrap()
            .items_center()
            .gap_1()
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
            .when(
                context_vocab_enabled && self.history_list.starred_count > 0,
                |r| {
                    r.child(
                        command("flashcard-start", "闪卡")
                            .icon(Icon::empty().path("icons/book-open.svg"))
                            .ghost()
                            .tooltip("30秒闪卡抽查")
                            .on_click(cx.listener(|this, _, w, cx| {
                                let deck = this.model.read(cx).flashcard_deck(10);
                                if !deck.is_empty() {
                                    this.start_flashcard(deck, w, cx);
                                }
                            })),
                    )
                },
            )
            .child(div().flex_1())
            .when(anki_enabled && self.history_list.starred_count > 0, |r| {
                r.child(
                    command(
                        "sync-anki",
                        if anki_syncing {
                            "同步中…"
                        } else {
                            "同步到 Anki"
                        },
                    )
                    .ghost()
                    .disabled(anki_syncing)
                    .tooltip(format!(
                        "同步全部 {} 条收藏到本机 Anki",
                        self.history_list.starred_count
                    ))
                    .on_click(action(&model, GlosynApp::sync_vocabulary_anki)),
                )
            })
            .when(self.history_list.starred_count > 0, |row| {
                row.child({
                    let model = model.clone();
                    command("export", "导出")
                        .ghost()
                        .tooltip(format!(
                            "离线导出全部 {} 条收藏",
                            self.history_list.starred_count
                        ))
                        .dropdown_caret(true)
                        .dropdown_menu(move |menu, _, _| {
                            menu.item(
                                PopupMenuItem::new("Markdown")
                                    .on_click(action(&model, GlosynApp::export_vocabulary)),
                            )
                            .item(
                                PopupMenuItem::new("Anki TSV")
                                    .on_click(action(&model, GlosynApp::export_vocabulary_anki)),
                            )
                        })
                })
            })
            .when(
                store.entries.len() > self.history_list.starred_count,
                |row| {
                    row.child(self.history_purge_button(
                        tool("clear-history", "list-x", "清除未收藏历史及翻译缓存"),
                        cx,
                    ))
                },
            );
        let out = v_flex()
            .gap_1()
            .child(header)
            .children(self.history_purge_status(cx))
            .when_some(model.read(cx).pending_history_delete(), |list, source| {
                list.child(
                    row()
                        .text_sm()
                        .child("已删除")
                        .child(div().min_w_0().flex_1().truncate().child(source.to_owned()))
                        .child(
                            command("undo-history-delete", "撤销")
                                .ghost()
                                .accessibility_label("撤销删除历史记录")
                                .on_click(action(&model, GlosynApp::undo_history_delete)),
                        ),
                )
            });
        if let Some(session) = self.flashcard.as_ref() {
            return out.child(flashcard_view(model.read(cx), session, now, cx));
        }
        let out = out.child(search);
        let indices = Rc::clone(&self.history_list.indices);
        let selected = self.history_list.selected_position();
        let count = indices.len();
        if count == 0 {
            let empty = row()
                .py_2()
                .text_sm()
                .text_color(cx.theme().muted_foreground);
            return out.child(if searching {
                empty.child("没有匹配的记录").child(
                    command("clear-history-filter", "清空搜索")
                        .ghost()
                        .on_click(action(&model, |app| app.bubble.history_query.clear())),
                )
            } else if starred {
                empty
                    .child(Icon::empty().path("icons/star.svg"))
                    .child("收藏的词会出现在这里")
                    .when(!store.entries.is_empty(), |row| {
                        row.child(
                            command("back-to-history", "全部历史")
                                .ghost()
                                .on_click(action(&model, |app| {
                                    app.bubble.history_starred_only = false
                                })),
                        )
                    })
            } else {
                empty.child("暂无历史")
            });
        }
        // Leave scaled chrome (composer, route, status) so the result scroll is never clipped.
        let available = (max_height - 360. * ui_scale).max(row_height);
        let max_rows = (available / row_height).floor().max(1.) as usize;
        let rows = count.min(max_rows.clamp(1, 7));
        out.child(
            uniform_list("history-rows", count, move |range, _, cx| {
                range
                    .map(|i| {
                        history_row(
                            &model,
                            &store,
                            indices[i],
                            row_height,
                            selected == Some(i),
                            cx,
                        )
                    })
                    .collect()
            })
            .track_scroll(&self.history_list.scroll)
            .h(px(row_height * rows as f32))
            .w_full(),
        )
    }

    #[cfg(test)]
    pub(crate) fn history_scroll(&self) -> ScrollHandle {
        self.history_list.scroll.0.borrow().base_handle.clone()
    }
}

fn flashcard_view(
    m: &GlosynApp,
    session: &FlashcardSession,
    now: Instant,
    cx: &Context<Panel>,
) -> Div {
    let total = session.deck.len();
    let header = row()
        .gap_1()
        .items_center()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .when(!session.finished, |r| {
            r.child(format!(
                "{}/{}",
                (session.index + 1).min(total.max(1)),
                total
            ))
        })
        .when(session.finished, |r| r.child("闪卡完成"))
        .child(
            row()
                .gap_1()
                .child(style::dot(cx.theme().accent_foreground))
                .child(format!("{}s", session.remaining_secs(now))),
        )
        .child(div().flex_1())
        .child(
            command("flashcard-back", "返回列表")
                .ghost()
                .flex_shrink_0()
                .on_click(cx.listener(|this, _, _, cx| this.close_flashcard(cx))),
        );
    if session.finished {
        let rated = session.known + session.hard + session.again;
        return v_flex().gap_1().child(header).child(
            style::surface(cx)
                .p_3()
                .gap_2()
                .flex()
                .flex_col()
                .child(format!(
                    "本轮 30 秒闪卡完成 · 复习 {rated} 词（记牢 {} · 模糊 {} · 重来 {}）",
                    session.known, session.hard, session.again
                ))
                .child(
                    row().gap_2().justify_end().child(
                        command("flashcard-restart", "再来一轮")
                            .primary()
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.restart_flashcard(w, cx);
                            })),
                    ),
                ),
        );
    }
    let Some(entry) = session.current() else {
        return v_flex().gap_1().child(header);
    };
    let mut meta = row()
        .gap_1()
        .items_center()
        .flex_shrink_0()
        .text_xs()
        .text_color(cx.theme().muted_foreground);
    if entry.lookup_count >= 2 {
        meta = meta.child(format!("×{}", entry.lookup_count));
    }
    if !entry.source_app.is_empty() {
        meta = meta.child(
            div()
                .px_1()
                .rounded(px(4.))
                .bg(cx.theme().secondary)
                .child(source_app_label(&entry.source_app)),
        );
    }
    let head = row()
        .gap_1()
        .items_center()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(title(entry.source.clone()).text_size(rems(1.25)))
                .when(!entry.phonetic.trim().is_empty(), |v| {
                    v.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(entry.phonetic.clone()),
                    )
                }),
        )
        .child(speak_button(
            "flashcard".into(),
            plain_text(&entry.source),
            VoiceAccent::Auto,
            m,
        ))
        .child(meta);
    let mut card = style::surface(cx)
        .p_3()
        .flex()
        .flex_col()
        .gap_2()
        .child(head);
    if session.revealed {
        card = card
            .child(
                div()
                    .text_size(rems(15. / 14.))
                    .child(plain_text(&entry.translation)),
            )
            .when(
                m.settings.context_vocab_enabled && !entry.context_sentence.trim().is_empty(),
                |card| {
                    card.child(
                        div()
                            .pl_2()
                            .py_1()
                            .border_l_2()
                            .border_color(cx.theme().border)
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(entry.context_sentence.trim().to_owned()),
                    )
                },
            )
            .child(
                row()
                    .gap_2()
                    .justify_end()
                    .child(
                        command("flashcard-again", "重来 (1)")
                            .ghost()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.rate_flashcard(history::ReviewGrade::Again, cx);
                            })),
                    )
                    .child(
                        command("flashcard-hard", "模糊 (2)")
                            .ghost()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.rate_flashcard(history::ReviewGrade::Hard, cx);
                            })),
                    )
                    .child(
                        command("flashcard-known", "记牢 (3)")
                            .primary()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.rate_flashcard(history::ReviewGrade::Good, cx);
                            })),
                    ),
            );
    } else {
        card = card.child(
            command("flashcard-reveal", "点击或按空格显示释义")
                .ghost()
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(session) = this.flashcard.as_mut() {
                        session.reveal(Instant::now());
                    }
                    cx.notify();
                })),
        );
    }
    v_flex().gap_1().child(header).child(card)
}

fn follow_button(model: &Entity<GlosynApp>, enabled: bool, paused: bool, cx: &App) -> Button {
    let toggle_setting = action(model, |m| {
        let next = !m.settings.pin_follow_selection;
        m.apply_instant_setting(|settings| settings.pin_follow_selection = next);
    });
    if paused {
        command("pin-follow", "恢复划词")
            .ghost()
            .flex_shrink_0()
            .bg(cx.theme().secondary)
            .text_color(cx.theme().muted_foreground)
            .tooltip("恢复自动划词")
            .on_click(action(model, GlosynApp::toggle_pause_selection))
    } else if enabled {
        command("pin-follow", "跟随")
            .flex_shrink_0()
            .bg(cx.theme().accent)
            .text_color(cx.theme().accent_foreground)
            .tooltip("固定窗口时自动跟随划词（已开启，点击关闭）")
            .on_click(toggle_setting)
    } else {
        command("pin-follow", "跟随")
            .ghost()
            .flex_shrink_0()
            .tooltip("开启固定窗口时自动跟随划词")
            .on_click(toggle_setting)
    }
}

fn slash_commands_bar(
    model: &Entity<GlosynApp>,
    matches: Vec<crate::slash::SlashSuggestion>,
    selected: usize,
    cx: &App,
) -> Option<Div> {
    if matches.is_empty() {
        return None;
    }
    let mut bar = row().flex_wrap().gap_1();
    for (idx, item) in matches.into_iter().enumerate() {
        let trigger = item.trigger;
        let takes_text = item.takes_text;
        let click_trigger = trigger.clone();
        bar = bar.child(
            command(format!("slash-{idx}"), format!("{trigger} {}", item.label))
                .when(takes_text, |button| {
                    button.child(div().text_xs().child("补全"))
                })
                .when(!takes_text, |button| {
                    button
                        .child(Icon::empty().path("icons/play.svg").size_3())
                        .accessibility_label(format!("执行{}", item.label))
                })
                .ghost()
                .selected(selected == idx)
                .tooltip(if takes_text {
                    format!("Tab 补全 {trigger} 并继续输入文本")
                } else {
                    format!("执行{} · Tab 仅补全", item.label)
                })
                .on_click(action(model, move |m| {
                    m.apply_slash_suggestion(&click_trigger, takes_text);
                })),
        );
    }
    Some(
        div()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(bar),
    )
}

fn prefix_completions_bar(
    model: &Entity<GlosynApp>,
    matches: &[(String, String)],
    cx: &App,
) -> Option<Div> {
    if matches.is_empty() {
        return None;
    }
    let mut bar = row().flex_wrap().gap_1();
    for (idx, (word, meaning)) in matches.iter().take(4).enumerate() {
        let short_meaning: String = meaning.chars().take(18).collect();
        let label = if short_meaning.is_empty() {
            word.clone()
        } else {
            format!("{word} · {short_meaning}")
        };
        let pick = word.clone();
        bar = bar.child(
            div().max_w(px(190.)).child(
                command(format!("prefix-{idx}"), label)
                    .ghost()
                    .tooltip(format!("点击查词 {word}"))
                    .on_click(action(model, move |m| {
                        m.translate_in_place(pick.clone());
                    })),
            ),
        );
    }
    Some(
        div()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(bar),
    )
}

fn spelling_suggestions_bar(
    model: &Entity<GlosynApp>,
    m: &GlosynApp,
    prefix: &str,
    raw_suggestions: &[String],
    cx: &App,
) -> Option<Div> {
    if m.bubble.dirty
        || m.bubble.composing
        || m.bubble.cards.is_empty()
        || m.bubble.cards.iter().any(CardState::complete)
        || m.bubble.local_ocr
        || m.bubble.lexical.is_some()
        || m.minimal.dictionary.is_some()
        || m.bubble.cards.iter().any(|card| card.dictionary.is_some())
        || !m.bubble.cards.iter().all(|card| card.is_terminal())
    {
        return None;
    }
    let cleaned = crate::translate::dictionary::clean_lookup_word(&m.bubble.source);
    if !crate::translate::dictionary::is_english_word_query(cleaned) {
        return None;
    }
    // Exact dictionary match (edit distance 0) means the word is spelled correctly.
    if raw_suggestions
        .first()
        .is_some_and(|first| first.eq_ignore_ascii_case(cleaned))
    {
        return None;
    }
    let suggestions: Vec<_> = raw_suggestions
        .iter()
        .filter(|word| !word.eq_ignore_ascii_case(cleaned))
        .take(3)
        .cloned()
        .collect();
    if suggestions.is_empty() {
        return None;
    }
    let mut bar = row().flex_wrap().gap_1().child(
        div()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child("您是不是想查："),
    );
    for (idx, word) in suggestions.into_iter().enumerate() {
        let pick = word.clone();
        bar = bar.child(
            command(format!("{prefix}-spell-{idx}"), word).on_click(action(model, move |app| {
                app.translate_in_place(pick.clone());
            })),
        );
    }
    Some(bar)
}

fn scene_chip(model: &Entity<GlosynApp>, m: &GlosynApp, id: &str, cx: &App) -> Option<Div> {
    let label = m.active_scene_label()?;
    Some(
        row()
            .gap_1()
            .text_xs()
            .child(
                div()
                    .px_2()
                    .py(px(2.))
                    .rounded(px(6.))
                    .bg(cx.theme().accent)
                    .text_color(cx.theme().accent_foreground)
                    .child(label),
            )
            .child(
                tool(format!("clear-scene-{id}"), "x", "本次停用应用场景")
                    .on_click(action(model, GlosynApp::clear_active_scene)),
            ),
    )
}

impl Panel {
    pub(super) fn control_focus(&self, id: String, cx: &App) -> FocusHandle {
        self.control_focus
            .borrow_mut()
            .entry(id)
            .or_insert_with(|| cx.focus_handle())
            .clone()
    }

    fn naming_buttons(
        &self,
        prefix: &str,
        source: &str,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let app = self.model.read(cx);
        let hint = !app.settings.naming_hint_dismissed && !app.local_only();
        let mut items = row().w_full().gap_1();
        let mut focused = None;
        for (style, value) in naming::format_candidates(source, &app.settings.copy_formats) {
            let id = format!("{prefix}-name-{style}");
            let handle = self.control_focus(id.clone(), cx);
            let preview = if hint {
                format!("{value}\n点击复制 · Alt+N 切换命名")
            } else {
                value.clone()
            };
            if window.last_input_was_keyboard() && handle.is_focused(window) {
                focused = Some(preview.clone());
            }
            let accessible = format!("{} · {preview}", naming::label(&style));
            let feedback = app.copy_feedback_active(&id) || app.copy_failed(&id);
            items = items.child(
                div()
                    .id(format!("{prefix}-preview-{style}"))
                    .min_w_0()
                    .tooltip(move |window, cx| {
                        let width =
                            (window.viewport_size().width - px(24.)).clamp(px(1.), px(320.));
                        gpui_kit::component::tooltip::Tooltip::new(preview.clone())
                            .max_w(width)
                            .whitespace_normal()
                            .build(window, cx)
                    })
                    .child(
                        self.copy_label_button(
                            id,
                            naming::label(&style),
                            move |app, button| {
                                let copied = app.copy_text(&value, Some(button));
                                if copied
                                    && !app.local_only()
                                    && !app.settings.naming_hint_dismissed
                                {
                                    app.apply_instant_setting(|settings| {
                                        settings.naming_hint_dismissed = true
                                    });
                                }
                                copied
                            },
                            cx,
                        )
                        .px_1()
                        .track_focus(&handle)
                        .when(!feedback, |button| button.accessibility_label(accessible)),
                    ),
            );
        }
        #[cfg(test)]
        if matches!(prefix, "source" | "minimal") {
            let bounds = self.naming_bounds.clone();
            items = items.on_children_prepainted(move |buttons, _, _| {
                bounds.replace(buttons);
            });
        }
        let mut strip = v_flex().gap_1().min_w_0().child(items);
        if let Some(preview) = focused {
            strip = strip.child(
                div()
                    .w_full()
                    .whitespace_normal()
                    .text_sm()
                    .font_family(cx.theme().mono_font_family.clone())
                    .child(preview),
            );
        }
        strip
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AltFlags, BilingualView, FlashcardSession, HistoryList, alternative_card_included,
        bilingual_field_key, clear_bilingual_segment_fields, dictionary_pair, minimal_body,
        naming_input, show_compare_trigger, show_naming, source_app_label, thinking_expanded,
        thinking_text,
    };
    use crate::{
        app::CardState,
        history,
        translate::{DictionaryEntry, PosItem, SenseItem, Service},
    };

    use std::collections::HashMap;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    #[test]
    #[ignore = "requires a dedicated Windows GPUI process with a graphics device"]
    fn isolated_naming_keyboard_preview_copy_and_clear_keep_focus() {
        use crate::desktop::{draw_hidden_panel, press_hidden_key};
        use gpui_kit::{EntityInputHandler, Focusable};
        let clipboard = Arc::new(std::sync::Mutex::new(String::new()));
        let sink = clipboard.clone();
        crate::desktop::run_hidden_panel(
            move |app| {
                app.test_clipboard = Some(sink);
                app.settings.history_enabled = false;
                app.settings.auto_translate_ms = 0;
                app.settings.services.enabled = vec![Service::Dictionary.name()];
                app.bubble.source = "getUserName".into();
                app.bubble.focus_composer = true;
            },
            move |model, panel, handle, cx| {
                crate::ui::style::install(true, 1.35, crate::config::BackdropStyle::Solid, cx);
                let tree = draw_hidden_panel(handle, 400., 570., cx);
                assert!(tree.contains("复制原文") && tree.contains("Alt+N"));
                assert!(!tree.contains("知道了"));
                handle
                    .update(cx, |_, window, app| {
                        let input = panel.read(app).composer_for_test();
                        assert!(input.focus_handle(app).is_focused(window));
                        for style in crate::naming::styles() {
                            let id = format!("source-name-{style}");
                            let target = panel.read(app).control_focus(id.clone(), app);
                            for _ in 0..30 {
                                press_hidden_key("tab", window, app);
                                if target.is_focused(window) {
                                    break;
                                }
                            }
                            assert!(target.is_focused(window), "missing tab stop {style}");
                            let expected = crate::naming::format("getUserName", style);
                            assert!(window.debug_a11y_tree_json().unwrap().contains(&expected));
                            if style == "lowerCamel" {
                                let busy = clipboard.lock().unwrap();
                                press_hidden_key("enter", window, app);
                                assert!(busy.is_empty());
                                drop(busy);
                                assert!(model.read(app).copy_failed(&id));
                                assert!(!model.read(app).settings.naming_hint_dismissed);
                                assert!(
                                    window.debug_a11y_tree_json().unwrap().contains("复制失败")
                                );
                            }
                            press_hidden_key("enter", window, app);
                            assert_eq!(*clipboard.lock().unwrap(), expected);
                            assert!(model.read(app).copy_feedback_active(&id));
                            assert!(model.read(app).settings.naming_hint_dismissed);
                            assert!(target.is_focused(window));
                        }
                    })
                    .unwrap();
                model.update(cx, |app, cx| {
                    app.clear_bubble();
                    cx.notify();
                });
                handle
                    .update(cx, |_, window, app| {
                        window.draw(app).clear(app);
                        let input = panel.read(app).composer_for_test();
                        assert!(input.focus_handle(app).is_focused(window));
                        press_hidden_key("ctrl-z", window, app);
                        assert_eq!(model.read(app).bubble.source, "getUserName");
                        assert!(model.read(app).bubble.last_edit.is_none());
                    })
                    .unwrap();
                handle
                    .update(cx, |_, window, app| {
                        let input = panel.read(app).composer_for_test();
                        input.update(app, |input, cx| {
                            input.replace_and_mark_text_in_range(
                                Some(0..11),
                                "pinyin",
                                None,
                                window,
                                cx,
                            );
                        });
                    })
                    .unwrap();
                handle
                    .update(cx, |_, window, app| {
                        assert!(model.read(app).bubble.composing);
                        press_hidden_key("enter", window, app);
                        let state = model.read(app);
                        assert!(state.bubble.cards.is_empty());
                        assert_eq!(state.bubble.source, "getUserName");
                        assert_eq!(state.mode, crate::app::Mode::Bubble);
                    })
                    .unwrap();
            },
        );
    }

    #[test]
    #[ignore = "requires a dedicated Windows GPUI process with a graphics device"]
    fn isolated_bubble_completes_commands_and_keeps_local_edits_on_their_card() {
        use gpui_kit::{EntityInputHandler, Focusable, Keystroke};
        crate::desktop::run_hidden_panel(
            |app| {
                app.settings.history_enabled = false;
                app.settings.services.enabled = vec![Service::Dictionary.name()];
                app.show_bubble(None);
            },
            |model, panel, handle, cx| {
                handle
                    .update(cx, |_, window, app| {
                        window.draw(app).clear(app);
                        let input = panel.read(app).composer_for_test();
                        assert!(input.focus_handle(app).is_focused(window));
                        input.update(app, |editor, cx| {
                            editor.replace_text_in_range(None, "/ank", window, cx)
                        });
                    })
                    .unwrap();
                handle
                    .update(cx, |_, window, app| {
                        window.dispatch_keystroke(Keystroke::parse("tab").unwrap(), app);
                        let state = model.read(app);
                        assert_eq!(state.bubble.source, "/anki ");
                        assert!(!state.anki_syncing && state.settings_ui.is_none());
                        assert!(state.bubble.last_edit.is_none());
                    })
                    .unwrap();
                model.update(cx, |state, cx| {
                    state.bubble.source = "machine learning".into();
                    state.bubble.dirty = false;
                    state.bubble.focus_composer = false;
                    let mut card = CardState::new(Service::Google);
                    card.finished = true;
                    card.run_id = 7;
                    card.text = "机器学习".into();
                    let mut other = CardState::new(Service::Baidu);
                    other.finished = true;
                    other.run_id = 7;
                    other.text = "机器学习方法".into();
                    state.bubble.cards = vec![card, other];
                    state.choose_primary(Service::Baidu);
                    cx.notify();
                });
                handle
                    .update(cx, |_, window, app| {
                        window.refresh();
                        window.draw(app).clear(app);
                        panel.update(app, |view, cx| {
                            view.edit_term(Service::Google, 7, window, cx)
                        });
                        window.draw(app).clear(app);
                        let fields = panel.read(app).term_editor.as_ref().unwrap();
                        assert_eq!(fields.original.read(app).value(), "machine learning");
                        assert_eq!(fields.translated.read(app).value(), "机器学习");
                        assert!(fields.translated.focus_handle(app).is_focused(window));
                        window.dispatch_keystroke(Keystroke::parse("enter").unwrap(), app);
                        assert!(!panel.read(app).editing_term());
                        assert_eq!(
                            model.read(app).pending_result_term(),
                            Some("machine learning = 机器学习")
                        );
                        panel.update(app, |view, cx| {
                            view.edit_term(Service::Google, 7, window, cx)
                        });
                        window.draw(app).clear(app);
                        let field = panel
                            .read(app)
                            .term_editor
                            .as_ref()
                            .unwrap()
                            .translated
                            .clone();
                        field.update(app, |input, cx| input.set_value("不同译法", window, cx));
                        window.dispatch_keystroke(Keystroke::parse("enter").unwrap(), app);
                        let fields = panel.read(app).term_editor.as_ref().unwrap();
                        assert_eq!(
                            fields.existing.as_deref(),
                            Some("machine learning → 机器学习")
                        );
                        window.dispatch_keystroke(Keystroke::parse("escape").unwrap(), app);
                        assert!(!panel.read(app).editing_term());
                        assert_eq!(
                            model.read(app).settings.glossary,
                            "machine learning = 机器学习"
                        );
                        window.dispatch_keystroke(Keystroke::parse("down").unwrap(), app);
                        assert_eq!(panel.read(app).selected_card, Some(Service::Google));
                        assert_eq!(
                            super::primary_copy_service(model.read(app)),
                            Some(Service::Baidu)
                        );
                        window.dispatch_keystroke(Keystroke::parse("escape").unwrap(), app);
                        assert!(panel.read(app).selected_card.is_none());
                    })
                    .unwrap();

                let paragraphs = (1..=26)
                    .map(|number| format!("Paragraph {number}."))
                    .collect::<Vec<_>>()
                    .join("\n\n");
                let original = (1..=26)
                    .map(|number| format!("第 {number} 段。"))
                    .collect::<Vec<_>>()
                    .join("\n\n");
                model.update(cx, |state, cx| {
                    state.undo_result_term();
                    assert!(state.settings.glossary.is_empty());
                    state.bubble.source = paragraphs;
                    state.bubble.cards[0].text = original.clone();
                    state.bubble.cards[0].run_id = 8;
                    cx.notify();
                });
                let stamp = handle
                    .update(cx, |_, window, app| {
                        panel.update(app, |view, cx| {
                            view.bilingual.toggle(8, Service::Google);
                            cx.notify();
                        });
                        window.refresh();
                        window.draw(app).clear(app);
                        let stamp = panel.read(app).bilingual.stamp.get();
                        panel.update(app, |view, cx| {
                            view.toggle_bilingual_input_by_id(stamp, 1, false, window, cx)
                        });
                        window.draw(app).clear(app);
                        let key = format!("bilingual-edit-{stamp}-1-google");
                        let input = panel.read(app).fields[&key].0.clone();
                        input.update(app, |editor, cx| {
                            editor.set_value("第二段已改。", window, cx)
                        });
                        for page in [1, 0] {
                            panel.update(app, |view, cx| {
                                view.set_bilingual_page(stamp, page, window, cx)
                            });
                            window.refresh();
                            window.draw(app).clear(app);
                            assert_eq!(panel.read(app).bilingual.page.get(), page);
                        }
                        assert_eq!(input.read(app).value(), "第二段已改。");
                        input.focus_handle(app).focus(window, app);
                        window.dispatch_keystroke(Keystroke::parse("enter").unwrap(), app);
                        stamp
                    })
                    .unwrap();
                panel.update(cx, |view, _| {
                    assert_eq!(view.bilingual.editing.get(), None);
                    let (key, segment) = view.bilingual.current_segment(stamp, 1).unwrap();
                    assert_eq!(segment.translation, "第二段已改。");
                    let request = view
                        .bilingual
                        .jobs
                        .borrow_mut()
                        .begin(&key, &segment)
                        .unwrap();
                    view.finish_bilingual_request(&request, Err("测试超时".into()), true);
                    assert_eq!(view.bilingual.errors.borrow().len(), 1);
                    assert_eq!(view.bilingual.errors.borrow()[&1], "测试超时");
                    let document = view.bilingual.markdown().unwrap();
                    assert!(document.contains("第二段已改。") && document.contains("第 26 段。"));
                });
                assert_eq!(model.read(cx).bubble.cards[0].text, original);
            },
        );
    }

    #[test]
    fn bilingual_work_blocks_exit_only_until_the_view_is_closed() {
        let mut view = BilingualView::default();
        view.toggle(7, Service::Google);
        assert!(!view.unfinished());
        view.editing.set(Some((0, false)));
        assert!(view.unfinished());
        view.editing.set(None);
        view.changed.set(true);
        assert!(view.unfinished());
        view.toggle(7, Service::Google);
        assert!(!view.unfinished());
    }

    #[test]
    fn bilingual_requests_and_editors_preserve_other_segment_drafts() {
        let stamp = 12;
        let service = Service::Google;
        let first_edit = bilingual_field_key("edit", stamp, 1, service);
        let first_refine = bilingual_field_key("refine", stamp, 1, service);
        let second_edit = bilingual_field_key("edit", stamp, 2, service);
        let mut fields = HashMap::from([
            (first_edit.clone(), "discard this requested segment"),
            (first_refine.clone(), "discard this requested prompt"),
            (second_edit.clone(), "keep the other page draft"),
        ]);

        clear_bilingual_segment_fields(&mut fields, stamp, 1, service);

        assert!(!fields.contains_key(&first_edit));
        assert!(!fields.contains_key(&first_refine));
        assert_eq!(fields.get(&second_edit), Some(&"keep the other page draft"));
        let view = BilingualView::default();
        view.editing.set(Some((2, false)));
        assert!(!view.close_segment_editor(1));
        assert_eq!(view.editing.get(), Some((2, false)));
        assert!(view.close_segment_editor(2));
        assert_eq!(view.editing.get(), None);
    }

    #[test]
    fn bilingual_view_rejects_stale_click_stamps_and_exports_markdown_on_demand() {
        let mut view = BilingualView::default();
        view.toggle(7, Service::Google);
        assert!(view.ensure_doc(
            7,
            Service::Google,
            "en",
            "zh-Hans",
            "One.\n\nTwo.",
            "一。\n\n二。"
        ));
        assert!(!view.ensure_doc(
            7,
            Service::Google,
            "en",
            "zh-Hans",
            "One.\n\nTwo.",
            "一。\n\n二。"
        ));
        let stamp = view.stamp.get();
        let markdown = view.markdown().expect("bilingual markdown");
        assert_eq!(markdown.matches("**原文**").count(), 2);
        assert_eq!(markdown.matches("**译文**").count(), 2);
        let (key, segment) = view.current_segment(stamp, 1).expect("clicked segment");
        assert_eq!(key.run_id, 7);
        assert_eq!(segment.source, "Two.");
        assert!(view.current_segment(stamp.wrapping_add(1), 1).is_none());

        view.toggle(8, Service::Google);
        assert!(view.current_segment(stamp, 1).is_none());
        assert!(view.ensure_doc(
            8,
            Service::Google,
            "en",
            "zh-Hans",
            "One.\n\nTwo.",
            "一。\n\n二。"
        ));
        let new_stamp = view.stamp.get();
        assert_ne!(new_stamp, stamp);
        assert!(view.current_segment(new_stamp, 1).is_some());

        view.toggle(8, Service::Google);
        assert!(!view.open.get());
        assert!(view.current_segment(view.stamp.get(), 1).is_none());
    }

    #[test]
    fn repairs_follow_the_failure_and_only_offer_other_usable_engines() {
        use super::{GlosynApp, Repair, repair_for};
        use crate::translate::TranslateError;

        let mut model = GlosynApp::for_test();
        let failed = Some(Service::OpenAI);
        let timeout = TranslateError::GenerationTimeout.user_message();
        assert_eq!(
            repair_for("未安装 OCR 语言包 en-US。", None, &model),
            Some(Repair::LanguagePack)
        );
        assert_eq!(
            repair_for("目标窗口以管理员身份运行", None, &model),
            Some(Repair::Screenshot)
        );
        assert_eq!(repair_for("安装目录需要管理员权限", None, &model), None);
        assert_eq!(
            repair_for(&TranslateError::Auth.user_message(), failed, &model),
            Some(Repair::Configure(Service::OpenAI))
        );
        model.bubble.cards.push(CardState::new(Service::Google));
        assert_eq!(repair_for(&timeout, failed, &model), None);
        model.bubble.cards[0].error = Some(timeout.clone());
        assert_eq!(
            repair_for(&timeout, failed, &model),
            Some(Repair::RetryAlternate(Service::Google))
        );
        model.bubble.cards[0].error = None;
        model.bubble.cards[0].text = "ready".into();
        model.bubble.cards[0].finished = true;
        assert_eq!(
            repair_for(&timeout, failed, &model),
            Some(Repair::Switch(Service::Google))
        );
        model.bubble.dirty = true;
        assert_eq!(repair_for(&timeout, failed, &model), None);
    }

    #[test]
    fn dictionary_memo_refreshes_on_either_service_retry() {
        use super::{CardViewMemo, cached_dictionary_pair};

        let mut cards = [
            CardState::new(Service::Dictionary),
            CardState::new(Service::YoudaoWeb),
        ];
        for card in &mut cards {
            card.dictionary = Some(DictionaryEntry {
                headword: "run".into(),
                ..Default::default()
            });
        }
        let mut memo = CardViewMemo::default();
        for (index, expected) in [(0, "跑"), (0, "跑步"), (1, "经营")] {
            cards[index].run_id += 1;
            cards[index].dictionary.as_mut().unwrap().meanings = expected.into();
            let pair = cached_dictionary_pair(&cards, true, Some(&mut memo)).unwrap();
            assert_eq!(pair.entry.meanings, expected);
        }
    }

    #[test]
    fn minimal_body_deduplicates_only_the_dictionary_heading() {
        let entry = DictionaryEntry {
            headword: "ephemeral".into(),
            meanings: "短暂的".into(),
            ..Default::default()
        };
        for text in [
            "ephemeral",
            " EPHEMERAL ",
            "**ephemeral**",
            "## Ephemeral\r\n短暂的",
        ] {
            assert_eq!(minimal_body(text, Some(&entry)), "");
        }
        assert_eq!(
            minimal_body("ephemeral\n\n稍纵即逝的", Some(&entry)),
            "稍纵即逝的"
        );
        for text in ["ephemeral effects", "ephemerally", "短暂的\nephemeral"] {
            assert_eq!(minimal_body(text, Some(&entry)), text);
        }
        assert_eq!(minimal_body("ephemeral", None), "ephemeral");
    }

    #[test]
    fn thinking_visibility_requires_returned_text_and_follows_collapse_setting() {
        let mut card = CardState::new(Service::OpenAI);
        assert!(thinking_text(&card).is_none());
        card.thinking = Some(" \n\t ".into());
        assert!(thinking_text(&card).is_none());
        card.thinking = Some("  先分析语境  ".into());
        assert_eq!(thinking_text(&card), Some("先分析语境"));

        card.thinking_expanded = None;
        assert!(!thinking_expanded(&card, true));
        assert!(thinking_expanded(&card, false));
        card.thinking_expanded = Some(true);
        assert!(thinking_expanded(&card, true));
        assert!(thinking_expanded(&card, false));
        card.thinking_expanded = Some(false);
        assert!(!thinking_expanded(&card, true));
        assert!(!thinking_expanded(&card, false));
    }

    #[test]
    fn dictionary_pair_requires_both_services_an_entry_and_opt_in() {
        let mut cards = [
            CardState::new(Service::Dictionary),
            CardState::new(Service::YoudaoWeb),
        ];
        assert!(dictionary_pair(&cards, true).is_none());
        cards[0].dictionary = Some(DictionaryEntry {
            headword: "run".into(),
            meanings: "跑".into(),
            ..Default::default()
        });
        assert!(dictionary_pair(&cards, false).is_none());
        assert!(dictionary_pair(&cards[..1], true).is_none());
        cards[1].run_id = 2;
        cards[1].streaming = true;
        let pair = dictionary_pair(&cards, true).unwrap();
        assert_eq!(pair.entry.meanings, "跑");
        assert!(pair.covers_translation(" RUN "));
        assert!(pair.covers_translation("跑"));
        assert!(!pair.covers_translation("另一条译文"));
        assert_eq!(pair.anchor, Service::Dictionary);
        cards[1].service = Service::Youdao;
        assert!(dictionary_pair(&cards, true).is_none());
    }

    #[test]
    fn dictionary_pair_keeps_online_senses_and_fills_missing_related_words_once() {
        let mut local = CardState::new(Service::Dictionary);
        local.dictionary = Some(DictionaryEntry {
            headword: "run".into(),
            meanings: "跑".into(),
            word_forms: vec![
                ("过去式".into(), "ran".into()),
                ("进行时".into(), "running".into()),
            ],
            derivatives: vec![("n.".into(), "runner 跑者".into())],
            ..Default::default()
        });
        let mut online = CardState::new(Service::YoudaoWeb);
        online.dictionary = Some(DictionaryEntry {
            headword: "run".into(),
            meanings: "奔跑".into(),
            us_phonetic: "rʌn".into(),
            uk_phonetic: "rʌn".into(),
            pos_items: vec![PosItem {
                pos: "v.".into(),
                senses: vec![SenseItem {
                    meaning: "奔跑".into(),
                    example_en: "I run.".into(),
                    example_zh: "我跑步。".into(),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            word_forms: vec![("过去式".into(), "ran".into())],
            ..Default::default()
        });
        let cards = [online, local];
        let pair = dictionary_pair(&cards, true).unwrap();
        assert_eq!(pair.anchor, Service::YoudaoWeb);
        assert_eq!(pair.entry.meanings, "奔跑");
        assert_eq!(pair.entry.us_phonetic, "rʌn");
        assert_eq!(pair.entry.uk_phonetic, "rʌn");
        assert_eq!(pair.entry.pos_items[0].senses[0].example_zh, "我跑步。");
        assert_eq!(pair.entry.word_forms.len(), 2);
        assert_eq!(pair.entry.derivatives[0].1, "runner 跑者");
        assert_eq!(cards[0].dictionary.as_ref().unwrap().word_forms.len(), 1);
    }

    #[test]
    fn dictionary_pair_accepts_web_first_and_rejects_unrelated_headwords() {
        let mut cards = [
            CardState::new(Service::Dictionary),
            CardState::new(Service::YoudaoWeb),
        ];
        cards[1].dictionary = Some(DictionaryEntry {
            headword: "Run".into(),
            ..Default::default()
        });
        assert_eq!(dictionary_pair(&cards, true).unwrap().entry.headword, "Run");
        cards[0].dictionary = Some(DictionaryEntry {
            headword: "run".into(),
            ..Default::default()
        });
        assert!(dictionary_pair(&cards, true).is_some());
        cards[0].dictionary.as_mut().unwrap().headword = "jump".into();
        assert!(dictionary_pair(&cards, true).is_none());
    }

    #[test]
    fn minimal_ocr_naming_uses_extracted_text_without_starting_translation() {
        use crate::app::{GlosynApp, Mode};

        let mut app = GlosynApp::for_test();
        app.mode = Mode::Minimal;
        app.bubble.from_ocr = true;
        app.minimal.ocr_text = Some("retry_interval_ms".into());
        assert!(show_naming(&app, naming_input(&app)));
        app.minimal.ocr_text = Some("retry interval".into());
        assert!(!show_naming(&app, naming_input(&app)));
        app.bubble.naming_requested = true;
        assert!(show_naming(&app, naming_input(&app)));
        assert!(app.bubble.source.is_empty() && app.bubble.cards.is_empty());
        app.mode = Mode::Bubble;
        assert!(naming_input(&app).is_empty());
    }

    #[test]
    fn naming_follows_code_scene_or_explicit_intent_but_keeps_ocr_sentences_clear() {
        let mut app = crate::app::GlosynApp::for_test();
        assert!(!show_naming(&app, "Open this file"));
        assert!(!show_naming(&app, "ephemeral"));
        app.settings.app_scene_presets = true;
        app.bubble.active_scene = crate::translate::scene::detect_scene("Code.exe", None, &[]);
        assert!(show_naming(&app, "request timeout"));
        app.bubble.from_ocr = true;
        assert!(!show_naming(&app, "Open this file"));
        assert!(show_naming(&app, "retry_interval_ms"));
        app.bubble.naming_requested = true;
        assert!(show_naming(&app, "request timeout"));
        app.settings.copy_formats.clear();
        assert!(!show_naming(&app, "retry_interval_ms"));
    }

    fn entry(source: &str, translation: &str, starred: bool) -> history::HistoryEntry {
        history::HistoryEntry {
            source: source.into(),
            translation: translation.into(),
            starred,
            ..Default::default()
        }
    }

    #[test]
    fn failed_alternatives_stay_visible_and_empty_compare_hides() {
        assert!(alternative_card_included(&AltFlags {
            failed: true,
            ..AltFlags::default()
        }));
        assert!(alternative_card_included(&AltFlags {
            in_flight: true,
            ..AltFlags::default()
        }));
        assert!(alternative_card_included(&AltFlags {
            complete: true,
            ..AltFlags::default()
        }));
        assert!(!alternative_card_included(&AltFlags {
            primary: true,
            complete: true,
            failed: true,
            ..AltFlags::default()
        }));
        assert!(!alternative_card_included(&AltFlags {
            dictionary: true,
            failed: true,
            ..AltFlags::default()
        }));
        assert!(!alternative_card_included(&AltFlags {
            suppressed: true,
            failed: true,
            ..AltFlags::default()
        }));
        assert!(show_compare_trigger(
            true, 2, false, false, true, false, true
        ));
        assert!(!show_compare_trigger(
            true, 0, false, false, false, false, true
        ));
        assert!(show_compare_trigger(
            false, 0, false, false, false, true, true
        ));
    }

    #[test]
    fn history_selection_moves_clamps_and_clears() {
        let mut list = HistoryList {
            indices: Rc::from([4usize, 9, 12]),
            ..Default::default()
        };
        assert!(list.move_selection(1));
        assert_eq!(list.selected_position(), Some(0));
        assert_eq!(list.selected_index(), Some(4));
        assert!(list.move_selection(-1));
        assert_eq!(list.selected_index(), Some(4));
        assert!(list.move_selection(5));
        assert_eq!(list.selected_index(), Some(12));
        assert!(list.move_selection(-1));
        assert_eq!(list.selected_index(), Some(9));
        list.clear_selection();
        assert_eq!(list.selected_index(), None);
        assert!(list.move_selection(-1));
        assert_eq!(list.selected_index(), Some(12));

        let mut empty = HistoryList::default();
        assert!(!empty.move_selection(1));
        assert_eq!(empty.selected_index(), None);
    }

    #[test]
    fn history_filter_rebuild_resets_selection_and_unchanged_filter_keeps_it() {
        let mut store = history::HistoryStore::default();
        store
            .entries
            .push(Arc::new(entry("alpha", "阿尔法", false)));
        store.entries.push(Arc::new(entry("beta", "贝塔", true)));
        let store = Arc::new(store);
        let mut list = HistoryList::default();
        list.filter(&store, "", false);
        assert_eq!(list.indices.len(), 2);
        assert!(list.move_selection(1));
        assert_eq!(list.selected_index(), Some(0));

        list.filter(&store, "", false);
        assert_eq!(list.selected_index(), Some(0));

        list.filter(&store, "beta", false);
        assert_eq!(list.indices.len(), 1);
        assert_eq!(list.selected_index(), None);

        list.filter(&store, "", true);
        assert_eq!(list.indices.len(), 1);
        assert_eq!(list.selected_index(), None);
        list.move_selection(1);
        list.filter(&store, "", true);
        assert_eq!(list.selected_index(), Some(1));
    }

    #[test]
    fn history_filter_matches_source_app_case_insensitively() {
        let mut store = history::HistoryStore::default();
        let mut chrome = entry("alpha", "阿尔法", false);
        chrome.source_app = "C:\\Program Files\\Chrome\\chrome.exe".into();
        let mut code = entry("beta", "贝塔", true);
        code.source_app = "Code.exe".into();
        store.entries.push(Arc::new(chrome));
        store.entries.push(Arc::new(code));
        let store = Arc::new(store);
        let mut list = HistoryList::default();
        list.filter(&store, "chrome", false);
        assert_eq!(list.indices.iter().copied().collect::<Vec<_>>(), vec![0]);
        list.filter(&store, "CODE", false);
        assert_eq!(list.indices.iter().copied().collect::<Vec<_>>(), vec![1]);
        list.filter(&store, "chrome", true);
        assert!(list.indices.is_empty());
    }

    #[test]
    fn source_app_label_strips_path_executable_and_truncates() {
        assert_eq!(
            source_app_label("C:\\Program Files\\Google\\Chrome.EXE"),
            "chrome"
        );
        assert_eq!(
            source_app_label("C:/Apps/abcdefghijklmnop.exe"),
            "abcdefghijklmn"
        );
        assert_eq!(source_app_label("Code.exe"), "code");
    }

    #[test]
    fn flashcard_session_reveals_rates_finishes_and_restarts() {
        let start = Instant::now();
        let mut first = entry("apple", "苹果", true);
        first.target_lang = "zh-Hant".into();
        let mut session = FlashcardSession::start(vec![first, entry("beta", "贝塔", true)], start);
        assert_eq!(session.remaining_secs(start), 30);
        assert_eq!(session.current().map(|e| e.source.as_str()), Some("apple"));
        assert!(!session.rate(true, start));
        assert!(session.reveal(start));
        assert!(!session.reveal(start));
        assert!(session.rate(false, start + Duration::from_secs(1)));
        assert_eq!(session.known, 0);
        assert_eq!(session.again, 1);
        assert_eq!(session.index, 1);
        assert!(!session.revealed);
        assert_eq!(session.last_ratings.len(), 1);
        assert_eq!(session.last_ratings[0].source, "apple");
        assert_eq!(session.last_ratings[0].target_lang, "zh-Hant");
        assert_eq!(session.last_ratings[0].grade, history::ReviewGrade::Again);
        assert_eq!(session.remaining_secs(start + Duration::from_secs(1)), 29);
        assert!(session.reveal(start + Duration::from_secs(2)));
        assert!(session.rate_grade(history::ReviewGrade::Hard, start + Duration::from_secs(3)));
        assert!(session.finished);
        assert_eq!(session.known, 0);
        assert_eq!(session.hard, 1);
        assert_eq!(session.again, 1);
        assert!(session.current().is_none());
        assert_eq!(session.remaining_secs(start + Duration::from_secs(3)), 0);
        assert!(!session.rate(true, start + Duration::from_secs(3)));
        let restart = start + Duration::from_secs(10);
        session.restart(restart);
        assert!(!session.finished);
        assert_eq!(session.index, 0);
        assert_eq!(session.known, 0);
        assert_eq!(session.hard, 0);
        assert_eq!(session.again, 0);
        assert!(!session.revealed);
        assert!(session.last_ratings.is_empty());
        assert_eq!(session.remaining_secs(restart), 30);
        assert_eq!(session.current().map(|e| e.source.as_str()), Some("apple"));
    }

    #[test]
    fn flashcard_session_times_out_and_rejects_late_ratings() {
        let start = Instant::now();
        let mut session = FlashcardSession::start(vec![entry("a", "甲", true)], start);
        assert!(session.reveal(start));
        let deadline = start + Duration::from_secs(30);
        assert_eq!(
            session.remaining_secs(deadline - Duration::from_millis(1)),
            1
        );
        session.refresh_timeout(deadline);
        assert!(session.finished);
        assert!(!session.revealed);
        assert_eq!(session.known + session.again, 0);
        assert!(!session.rate(true, deadline));
        assert_eq!(session.remaining_secs(deadline), 0);
    }
}
