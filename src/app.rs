//! Application state, event loop, tray icon, global hotkeys and window modes.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, mpsc as std_mpsc};
use std::time::{Duration, Instant};

use crate::desktop::Wake;
use crossbeam_channel::{Receiver as CrossbeamReceiver, unbounded as crossbeam_unbounded};
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use gpui_kit::Point;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tray_icon::{TrayIcon, TrayIconBuilder};

use crate::audio;
use crate::config::{self, Settings};
use crate::diagnostics;
use crate::history::{HistoryEntry, HistoryStore, HistoryWriter, ReviewGrade};
use crate::ipc::{BadgeSelection, PipeConnection, ResidentToUi, UiToResident};
use crate::keys::Credentials;
use crate::langdetect;
use crate::languages;
use crate::platform;
use crate::screen;
use crate::selection;

use crate::translate::cache::{QueryKey, TranslationCache};
use crate::translate::{self, Request, RunEvent, Service, TranslateError, providers};
use crate::trigger::{self, TriggerConfig, TriggerEvent, TriggerHandle};
use crate::updater::UpdateState;
use crate::updater::session::{
    self, Event as UpdateEvent, InstallIntent, Request as UpdateRequest,
};

mod local;
pub(crate) use local::LOCAL_LOOKUP_MISS;
mod replacement;
mod snip;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Hidden,
    Badge,
    Bubble,
    Settings,
    Snip,
    Minimal,
    WhatsNew,
}

#[derive(Clone, Debug)]
pub struct WhatsNewState {
    pub from_version: Option<String>,
    pub version: String,
    pub notes: String,
    pub return_mode: Mode,
    pub deferred_banner: bool,
    pub show_dialog: bool,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LastSnipRegion {
    pub monitor_x: i32,
    pub monitor_y: i32,
    pub monitor_w: u32,
    pub monitor_h: u32,
    pub crop: (u32, u32, u32, u32),
    pub monitor_scale: f32,
    pub anchor_logical: (f32, f32),
    pub text_only: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReleaseStartup {
    FreshInstall,
    ShowNotes,
    DeferNotes,
    Current,
}

pub(crate) fn release_startup(
    existed: bool,
    updated_from: Option<&str>,
    last_seen: &str,
    current: &str,
    hidden: bool,
    start_settings: bool,
) -> ReleaseStartup {
    let from_differs = updated_from.is_some_and(|old| !same_version(old, current));
    let seen_differs = existed && !same_version(last_seen, current);
    if !existed && updated_from.is_none() {
        return ReleaseStartup::FreshInstall;
    }
    if !from_differs && !seen_differs {
        return ReleaseStartup::Current;
    }
    if hidden || start_settings {
        ReleaseStartup::DeferNotes
    } else {
        ReleaseStartup::ShowNotes
    }
}

fn same_version(left: &str, right: &str) -> bool {
    left.trim().trim_start_matches(['v', 'V']) == right.trim().trim_start_matches(['v', 'V'])
}

fn updated_from_arg() -> Option<String> {
    let mut args = std::env::args();
    while let Some(arg) = args.next() {
        if let Some(value) = arg.strip_prefix("--updated-from=") {
            let value = value.trim();
            return (!value.is_empty()).then(|| value.to_owned());
        }
        if arg == "--updated-from" {
            let value = args.next()?;
            let value = value.trim();
            return (!value.is_empty()).then(|| value.to_owned());
        }
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SettingsTab {
    General,
    Selection,
    Services,
    Hotkeys,
    About,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SettingsTarget {
    LanguagePair,
    Vocabulary,
    Anki,
    AnkiEndpoint,
    Service(Service),
    Hotkeys,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HotkeyAction {
    Panel,
    Ocr,
    Selection,
    Replace,
    Minimal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionIntent {
    Translate,
    Polish,
    Replace,
}

/// Width of the transient minimal translation window.
pub const MINIMAL_WIDTH: f32 = 420.0;
/// Keep the minimal window below this height; longer content scrolls.
pub const MINIMAL_MAX_HEIGHT: f32 = 560.0;
/// Logical size of the non-activating selection micro-badge.
pub const BADGE_SIZE: f32 = 30.0;
pub(crate) const BADGE_LIFETIME: Duration = Duration::from_millis(3600);
pub const NO_TRANSLATION: &str = "当前启用的服务未返回结果。";

// Coalesce fast edits locally without consuming the user's network debounce.
const LOCAL_PREVIEW_DELAY: Duration = Duration::from_millis(40);

#[derive(Clone, Copy, PartialEq, Eq)]
enum TranslationIntent {
    LocalPreview,
    Submit,
    Refresh,
    Reroute,
}

#[derive(Clone)]
pub struct CardState {
    query: Option<QueryKey>,
    refinement: Option<translate::RefineRequest>,
    reverse_lookup_pending: bool,
    pub service: Service,
    pub run_id: u64,
    pub glossary_matches: usize,
    pub text: String,
    pub streaming: bool,
    pub error: Option<String>,
    pub detected_lang: String,
    pub dictionary: Option<translate::DictionaryEntry>,
    /// Reasoning text returned alongside this result; never part of `text`.
    pub thinking: Option<String>,
    /// Manual user override; `None` follows `collapse_llm_thinking`.
    pub thinking_expanded: Option<bool>,
    pub collapsed: bool,
    pub finished: bool,
    pub started_at: Option<Instant>,
    pub elapsed: Option<Duration>,
}

impl CardState {
    pub fn new(service: Service) -> Self {
        Self {
            query: None,
            refinement: None,
            service,
            run_id: 0,
            glossary_matches: 0,
            text: String::new(),
            streaming: false,
            error: None,
            detected_lang: String::new(),
            reverse_lookup_pending: false,
            dictionary: None,
            thinking: None,
            thinking_expanded: None,
            collapsed: false,
            finished: false,
            started_at: None,
            elapsed: None,
        }
    }

    pub fn complete(&self) -> bool {
        self.finished && !self.streaming && self.error.is_none() && !self.text.trim().is_empty()
    }

    pub fn has_refinement(&self) -> bool {
        self.refinement.is_some()
    }

    fn primary(cards: &[Self], selected: Option<Service>) -> Option<&Self> {
        let mut translations = cards
            .iter()
            .filter(|c| c.service != Service::Dictionary && c.complete());
        translations
            .clone()
            .find(|c| Some(c.service) == selected)
            .or_else(|| translations.next())
            .or_else(|| {
                if cards.iter().all(Self::is_terminal) {
                    cards.iter().find(|c| c.complete())
                } else {
                    None
                }
            })
    }

    pub fn is_terminal(&self) -> bool {
        self.finished || (!self.streaming && (self.error.is_some() || !self.text.is_empty()))
    }

    /// Provider skipped this request (e.g. dictionary lookup with no entry).
    pub fn is_suppressed(&self) -> bool {
        self.finished && !self.streaming && self.text.is_empty() && self.error.is_none()
    }
}

struct ClearedInput {
    source: String,
    local_ocr: bool,
    from_ocr: bool,
    expires: Instant,
}

#[derive(Default)]
pub struct BubbleState {
    pub source: String,
    cleared_input: Option<ClearedInput>,
    use_original: bool,
    pub(crate) show_processed: bool,
    local_prepared: Option<String>,
    pub source_lang: String,
    pub target_lang: String,
    pub target_lang_manual: bool,
    pub detected: String,
    pub source_mixed: bool,
    auto_rerouted: bool,
    pub cards: Vec<CardState>,
    pub pinned: bool,
    pub last_edit: Option<Instant>,
    pub composing: bool,
    pub dirty: bool,
    pub show_services: bool,
    pub show_history: bool,
    pub pending_flashcard: bool,
    pub history_starred_only: bool,
    pub history_query: String,
    pub focus_composer: bool,
    pub recognizing: bool,
    pub local_ocr: bool,
    pub from_ocr: bool,
    pub naming_requested: bool,
    pub lexical: Option<translate::DictionaryEntry>,
    /// Temporary translation style override for the active Bubble session (`None` uses Settings default).
    pub llm_profile_override: Option<String>,
    /// Context-aware scene detected from the foreground app that initiated translation.
    pub active_scene: Option<translate::scene::AppScene>,
}

pub struct BadgeState {
    pub selection: BadgeSelection,
    pub frame: platform::NativeBadgeFrame,
    pub expires: Instant,
    pub anchor: (i32, i32),
    pub scale: f32,
}

impl BadgeState {
    pub(crate) fn place(
        selection: BadgeSelection,
        settings: &Settings,
        local_only: bool,
    ) -> Option<Self> {
        if !selection.is_current()
            || !trigger::window_allowed(&build_trigger_config(settings), selection.source_hwnd)
        {
            return None;
        }
        let anchor = selection.cursor?;
        let monitor = screen::monitor_at_point(anchor.0, anchor.1)?;
        let writable = selection.snapshot.is_some()
            && !translate::scene::for_window(selection.source_hwnd, settings).is_some_and(
                |scene| scene.replacement_policy == config::ReplacementPolicy::CopyOnly,
            );
        let frame = platform::NativeBadgeFrame::layout(
            &monitor,
            anchor,
            selection.drag_start.unwrap_or(anchor),
            settings,
            writable,
            local_only,
        );
        Some(Self {
            selection,
            frame,
            expires: Instant::now() + BADGE_LIFETIME,
            anchor,
            scale: monitor.scale,
        })
    }

    pub(crate) fn should_dismiss(
        &self,
        now: Instant,
        cursor: Option<(i32, i32)>,
        busy: bool,
    ) -> bool {
        if busy {
            return false;
        }
        let Some(position) = cursor else {
            return now >= self.expires;
        };
        if self
            .frame
            .hit(position.0 - self.frame.left, position.1 - self.frame.top)
            .is_some()
        {
            return false;
        }
        now >= self.expires
            || badge_cursor_drifted(position, self.anchor, self.frame.rect(), self.scale)
    }
}

#[derive(Default)]
pub struct MinimalState {
    pub ocr_text: Option<String>,
    pub source_expanded: bool,
    back_translation: Option<replacement::BackTranslation>,
    saved_polish: Option<replacement::SelectionVariant>,
    pub error: Option<String>,
    retry: MinimalRetry,
    pub loading: bool,
    pub recognizing: bool,
    pub streaming: bool,
    pub pinned: bool,
    pub dictionary: Option<translate::DictionaryEntry>,
    pub service: Option<Service>,
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
enum MinimalRetry {
    #[default]
    Translate,
    Selection,
    Reselect,
    Recovery,
    Snip,
    ClipboardImage,
}

#[derive(Default)]
pub struct SnipState {
    pub(crate) pins: Vec<(gpui_kit::AnyWindowHandle, usize)>,
    overlay: Option<snip::Overlay>,
    origin: (i32, i32),
    pending_capture: Option<(u64, bool)>,
    pending_repeat: Option<(u64, LastSnipRegion, bool)>,
    repeat_pending_result: bool,
    pub text_only: bool,
    pub screenshot: Option<screen::Screenshot>,
    pub start: Option<Point<f32>>,
    pub current: Option<Point<f32>>,
    pub busy: bool,
    pub return_mode: Mode,
    pub anchor_in_place: bool,
}

#[derive(Clone)]
pub struct TestState {
    pub request_id: u64,
    pub running: bool,
    pub ok: bool,
    pub message: String,
}

#[derive(Clone)]
pub enum ModelList {
    Loading(u64),
    Ready(std::sync::Arc<[String]>),
    Failed(String),
}

#[derive(Clone)]
pub struct SettingsUi {
    session: Arc<()>,
    pub tab: SettingsTab,
    pub return_mode: Mode,
    pub draft: Settings,
    original_draft: Settings,
    pub storage_draft: config::StoragePaths,
    pub original_storage: config::StoragePaths,
    pub creds: HashMap<String, String>,
    pub cleared: HashSet<String>,
    pub(crate) removed_services: HashSet<uuid::Uuid>,
    pub expanded: Option<Service>,
    pub(crate) target: Option<SettingsTarget>,
    pub tests: HashMap<Service, TestState>,
    pub model_lists: HashMap<Service, ModelList>,
    pub error: Option<String>,
    pub recording: Option<String>,
    pub configured: HashSet<String>,
    pub saved_at: Option<Instant>,
    /// `true` after an explicit Save, `false` after an instant toggle.
    pub manual_save: bool,
    pub proxy_status: String,
    pub ocr_languages: Vec<(String, String)>,
    pub confirm_discard: bool,
    pub visible_secrets: HashSet<String>,
    pub(crate) startup_disabled: Result<bool, String>,
}

impl SettingsUi {
    pub(crate) fn locate(&mut self, target: SettingsTarget) {
        self.target = Some(target);
        self.recording = None;
        self.tab = match target {
            SettingsTarget::Service(service) => {
                self.expanded = Some(service);
                SettingsTab::Services
            }
            SettingsTarget::Hotkeys => SettingsTab::Hotkeys,
            _ => SettingsTab::General,
        };
    }

    pub(crate) fn invalidate_service_connection(&mut self, service: Service) {
        self.tests.remove(&service);
        self.model_lists.remove(&service);
    }

    fn new(settings: &Settings, credentials: &Credentials, return_mode: Mode) -> Self {
        let cur_storage = config::storage_paths();
        Self {
            session: Arc::new(()),
            tab: SettingsTab::General,
            return_mode,
            draft: settings.clone(),
            original_draft: settings.clone(),
            storage_draft: cur_storage.clone(),
            original_storage: cur_storage,
            creds: HashMap::new(),
            cleared: HashSet::new(),
            removed_services: HashSet::new(),
            expanded: None,
            target: None,
            tests: HashMap::new(),
            model_lists: HashMap::new(),
            error: None,
            recording: None,
            configured: credentials.configured(),
            saved_at: None,
            manual_save: false,
            proxy_status: crate::ui::settings_proxy_status(),
            ocr_languages: ocr_language_options(),
            confirm_discard: false,
            visible_secrets: HashSet::new(),
            startup_disabled: platform::windows_startup_disabled(),
        }
    }

    pub(crate) fn original(&self) -> &Settings {
        &self.original_draft
    }

    pub(crate) fn toggle_secret_clear(&mut self, service: Service, key: &str) {
        self.invalidate_service_connection(service);
        self.visible_secrets.remove(key);
        if !self.cleared.remove(key) {
            self.cleared.insert(key.to_owned());
        }
    }

    pub(crate) fn toggle_service_removal(&mut self, id: uuid::Uuid) {
        let service = Service::Custom(id);
        self.invalidate_service_connection(service);
        self.visible_secrets.remove(&service.name());
        if self.removed_services.remove(&id) {
            self.expanded = Some(service);
        } else {
            self.removed_services.insert(id);
            self.expanded = None;
        }
    }

    fn draft_for_save(&self) -> Settings {
        let mut draft = self.draft.clone();
        for id in &self.removed_services {
            draft.services.remove_custom(*id);
        }
        draft.normalize();
        draft
    }

    fn credential_changes(&self) -> (HashMap<String, String>, HashSet<String>) {
        let mut cleared = self.cleared.clone();
        cleared.extend(
            self.removed_services
                .iter()
                .map(|id| Service::Custom(*id).name()),
        );
        let edits = self
            .creds
            .iter()
            .filter(|(key, value)| !cleared.contains(*key) && !value.trim().is_empty())
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        cleared.retain(|key| self.configured.contains(key));
        (edits, cleared)
    }

    fn edited_credentials(&self, saved: &Credentials) -> Credentials {
        let (edits, cleared) = self.credential_changes();
        saved.with_edits(&edits, &cleared)
    }

    pub fn has_unsaved_changes(&self) -> bool {
        let draft_changed = self.draft != self.original_draft;
        let storage_changed = self.storage_draft.normalized() != self.original_storage;
        let creds_changed = self.creds.values().any(|v| !v.trim().is_empty());
        draft_changed
            || storage_changed
            || creds_changed
            || !self.cleared.is_empty()
            || !self.removed_services.is_empty()
    }
}

enum PendingSettings {
    Hotkeys(Box<SettingsSave>),
    History {
        save: Box<SettingsSave>,
        prepared: bool,
    },
}

struct SettingsSave {
    session: Arc<()>,
    draft: Settings,
    storage: config::StoragePaths,
    creds: HashMap<String, String>,
    cleared: HashSet<String>,
    removed_services: HashSet<uuid::Uuid>,
}

impl SettingsSave {
    fn new(ui: &SettingsUi) -> Self {
        Self {
            session: ui.session.clone(),
            draft: ui.draft.clone(),
            storage: ui.storage_draft.clone(),
            creds: ui.creds.clone(),
            cleared: ui.cleared.clone(),
            removed_services: ui.removed_services.clone(),
        }
    }

    fn is_current(&self, ui: &SettingsUi) -> bool {
        // A reopened editor is a new session even if its values happen to match.
        Arc::ptr_eq(&self.session, &ui.session)
            && self.draft == ui.draft
            && self.storage == ui.storage_draft
            && self.creds == ui.creds
            && self.cleared == ui.cleared
            && self.removed_services == ui.removed_services
    }
}

pub struct Hotkeys {
    manager: GlobalHotKeyManager,
    registered: Vec<HotKey>,
    released: Vec<HotKey>,
    suspended: bool,
    map: HashMap<u32, HotkeyAction>,
    pub effective: HashMap<HotkeyAction, String>,
    pub errors: Vec<String>,
}

impl Hotkeys {
    pub(crate) fn suspend(&mut self) {
        if self.suspended {
            return;
        }
        for hotkey in &self.registered {
            match self.manager.unregister(*hotkey) {
                Ok(()) => self.released.push(*hotkey),
                Err(e) => self.errors.push(format!("无法暂停快捷键：{e}")),
            }
        }
        self.suspended = true;
    }

    pub(crate) fn resume(&mut self) {
        if !self.suspended {
            return;
        }
        for key in self.released.drain(..) {
            if self.manager.register(key).is_ok() {
                continue;
            }
            self.registered.retain(|registered| *registered != key);
            if let Some(action) = self.map.remove(&key.id())
                && let Some(text) = self.effective.remove(&action)
            {
                self.errors
                    .push(format!("快捷键 {text} 无法恢复注册，请在设置中修改。"));
            }
        }
        self.suspended = false;
    }
}

impl Hotkeys {
    pub(crate) fn action(&self, id: u32) -> Option<HotkeyAction> {
        self.map.get(&id).copied()
    }
}

pub struct Notice {
    pub text: String,
    pub error: bool,
    pub expires: Instant,
}

struct TermUndo {
    expires: Instant,
    saved: (String, usize),
    draft: Option<(Arc<()>, String, usize)>,
}

struct DeletedHistory {
    index: usize,
    entry: Arc<HistoryEntry>,
    path: std::path::PathBuf,
    expires: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HistoryPurgeScope {
    pub remove: usize,
    pub keep: usize,
}

impl HistoryPurgeScope {
    fn from_store(store: &HistoryStore) -> Self {
        let keep = store.starred_count();
        Self {
            remove: store.entries.len() - keep,
            keep,
        }
    }

    pub fn confirmation(self) -> String {
        format!(
            "清除全部历史中的 {} 条未收藏记录，保留 {} 条收藏。同时清除内存和磁盘翻译缓存。此操作无法撤销。",
            self.remove, self.keep
        )
    }
}

pub(crate) enum HistoryPurge {
    Running { scope: HistoryPurgeScope },
    Finished(Notice),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DrainDirty {
    pub ui: bool,
    pub geometry: bool,
    pub theme: bool,
}

pub enum HistoryTaskOutcome {
    Edited,
    Deleted {
        index: usize,
        entry: Arc<HistoryEntry>,
        path: std::path::PathBuf,
        cleanup: Result<(), String>,
    },
    Restored(Result<(), String>),
    Starred(bool),
    Exported(std::path::PathBuf),
    Exit,
    Settings,
}
pub enum AppEvent {
    HistoryFinished {
        history: Arc<HistoryStore>,
        writer: Option<HistoryWriter>,
        removed_run: Option<u64>,
        result: Result<HistoryTaskOutcome, String>,
    },
    ClipboardRestored(Result<(), String>),
    ModelsLoaded {
        service: Service,
        request_id: u64,
        result: Result<Vec<String>, String>,
    },
    Selection {
        seq: u64,
        result: Result<selection::CaptureResult, selection::CaptureError>,
        target: Option<selection::replacement::Target>,
    },
    FollowCaptured {
        seq: u64,
        source_hwnd: isize,
        result: Result<selection::CaptureResult, selection::CaptureError>,
    },
    ReplacementCaptured {
        seq: u64,
        intent: SelectionIntent,
        result: Result<selection::replacement::Captured, selection::CaptureError>,
    },
    ReplacementFinished {
        seq: u64,
        result: Result<selection::replacement::WriteResult, &'static str>,
    },
    BackTranslation {
        seq: u64,
        request_id: u64,
        result: Result<String, String>,
    },
    Ocr {
        seq: u64,
        result: Result<String, String>,
    },
    SnipRecognized {
        seq: u64,
        frame: Arc<gpui_kit::RenderImage>,
        recognized: crate::ocr::Recognition,
    },
    SnipComposed {
        run_id: u64,
        service: Service,
        text: String,
        result: Result<Arc<gpui_kit::RenderImage>, String>,
    },
    SnipReady {
        seq: u64,
        result: Result<screen::Screenshot, String>,
    },
    TestConnection {
        service: Service,
        request_id: u64,
        result: Result<String, TranslateError>,
    },
    Lexical {
        run_id: u64,
        card: Option<Service>,
        result: Result<Option<translate::DictionaryEntry>, String>,
    },
    Update(UpdateEvent),
    WindowProbeCountdown(u8),
    WindowProbeFinished(Result<String, String>),
    AnkiTested {
        generation: u64,
        endpoint: String,
        result: Result<crate::anki::AnkiConnectionInfo, String>,
    },
    AnkiSynced {
        generation: u64,
        result: Result<crate::anki::AnkiSyncSummary, String>,
    },
    Wakeup {
        open_settings: bool,
    },
    BadgeClicked(platform::BadgeClick),
    ResidentCommand(ResidentToUi),
    LocalCommand(uuid::Uuid, ResidentToUi),
}

enum TrayEvent {
    Action(platform::TrayMenuAction),
    /// Left-click the tray icon. The menu item "打开翻译面板" stays `Action(Open)`.
    TogglePanel,
}

struct TranslationRun {
    id: u64,
    history_removed: bool,
    source: String,
    source_lang: String,
    target_lang: String,
    deferred_services: Vec<Service>,
    request: Request,
    scene_target_changed: bool,
    scene_source_changed: bool,
    settings: Settings,
    hedge: Option<ActiveHedge>,
}

struct ActiveHedge {
    primary: Service,
    backup: Service,
    control: Arc<translate::HedgeControl>,
}

impl ActiveHedge {
    fn other(&self, service: Service) -> Option<Service> {
        if service == self.primary {
            Some(self.backup)
        } else if service == self.backup {
            Some(self.primary)
        } else {
            None
        }
    }
}

impl TranslationRun {
    #[cfg(test)]
    fn fixture(id: u64, source: &str, source_lang: &str, target_lang: &str) -> Self {
        Self {
            id,
            history_removed: false,
            source: source.into(),
            source_lang: source_lang.into(),
            target_lang: target_lang.into(),
            deferred_services: Vec::new(),
            request: Request {
                text: source.into(),
                source_lang: source_lang.into(),
                target_lang: target_lang.into(),
                translation_only: false,
                polish: false,
            },
            settings: Settings::default(),
            scene_target_changed: false,
            scene_source_changed: false,
            hedge: None,
        }
    }
}

struct SelectionWriteTarget {
    capture_seq: u64,
    run_id: u64,
    source: String,
    target: Option<selection::replacement::Target>,
    writing: bool,
}

pub struct GlosynApp {
    pub settings: Settings,
    pub credentials: Credentials,
    pub history: Arc<HistoryStore>,
    history_loaded: bool,
    history_dirty: bool,
    history_writer: Option<HistoryWriter>,
    deferred_flashcard_reviews: Vec<(String, String, ReviewGrade)>,
    history_busy: bool,
    pub(crate) history_purge: Option<HistoryPurge>,
    deleted_history: Option<DeletedHistory>,
    history_exit_ready: bool,
    history_exit_requested: bool,
    close_settings_after_save: bool,
    pending_settings: Option<PendingSettings>,
    update_history_flush: Option<std_mpsc::Receiver<Result<(), String>>>,
    pub mode: Mode,
    pub badge: Option<BadgeState>,
    pub bubble: BubbleState,
    pub minimal: MinimalState,
    pub snip: SnipState,
    pub settings_ui: Option<SettingsUi>,
    pub update_state: crate::updater::UpdateState,
    pub notice: Option<Notice>,
    term_undo: Option<Box<TermUndo>>,
    pub(crate) copy_notice: Option<Notice>,
    failed_copy_button: Option<String>,
    copied_until: HashMap<String, Instant>,
    pub dark: bool,
    pub hotkey_errors: Vec<String>,
    pub(crate) autostart_error: Option<String>,
    pub runtime: Option<tokio::runtime::Runtime>,
    lazy_runtime: bool,
    pub wake: Wake,
    ui_host: Option<Arc<PipeConnection>>,
    foreground_watch: Option<trigger::ForegroundWatch>,
    last_tray_sync: Option<UiToResident>,
    pub window_revision: u64,
    pub window_position: Option<(i32, i32)>,
    pub restore_focus: bool,
    ui_dirty_pending: bool,
    run_tx: UnboundedSender<RunEvent>,
    run_rx: UnboundedReceiver<RunEvent>,
    event_tx: std_mpsc::Sender<AppEvent>,
    event_rx: std_mpsc::Receiver<AppEvent>,
    hotkeys: Option<Hotkeys>,
    hotkey_recording: bool,
    trigger_handle: Option<TriggerHandle>,
    trigger_rx: CrossbeamReceiver<TriggerEvent>,
    _tray: Option<TrayIcon>,
    tray_dark: bool,
    tray_popup_hwnd: isize,
    pub clipboard_restoring: bool,
    tray_menu_state: Arc<Mutex<platform::TrayMenuState>>,
    tray_rx: CrossbeamReceiver<TrayEvent>,
    hotkey_rx: CrossbeamReceiver<GlobalHotKeyEvent>,
    next_run_id: u64,
    capture_seq: u64,
    badge_capture: Option<BadgeSelection>,
    selection_cancel: Option<selection::CaptureCancellation>,
    replacement: Option<replacement::Replacement>,
    selection_write_target: Option<SelectionWriteTarget>,
    back_translation_handle: Option<tokio::task::JoinHandle<()>>,
    active_run: Option<TranslationRun>,
    translation_cache: TranslationCache,
    translation_cache_loaded: bool,
    pub quitting: bool,
    translation_handles: HashMap<Service, tokio::task::JoinHandle<()>>,
    lexical_handle: Option<tokio::task::JoinHandle<()>>,
    prewarm_handle: Option<tokio::task::JoinHandle<()>>,
    auxiliary_requests: Vec<tokio::task::JoinHandle<()>>,
    local_session: Option<uuid::Uuid>,
    history_before_local: Option<Box<HistoryEntry>>,
    updates: Option<session::Session>,
    pub(crate) panel_blocker: Option<&'static str>,
    pub(crate) probe_countdown: Option<u8>,
    pub(crate) probe_status: Option<Result<String, String>>,
    anki_generation: u64,
    pub anki_testing: bool,
    pub anki_syncing: bool,
    pub anki_status: Option<(bool, String)>,
    pub anki_connection: Option<crate::anki::AnkiConnectionInfo>,
    pub bubble_height: f32,
    pub minimal_height: f32,
    pub bubble_resizing: bool,
    suppress_focus_restore_once: bool,
    last_focused: bool,
    last_focused_at: Option<Instant>,
    pub previous_foreground: isize,
    /// Runtime do-not-disturb toggle; intentionally not persisted across restarts.
    pub selection_paused: bool,
    pub whats_new: Option<WhatsNewState>,
    pub last_snip_region: Option<LastSnipRegion>,
    previous_snip_region: Option<LastSnipRegion>,
    ocr_prefer_minimal: Option<bool>,
    ocr_from_clipboard: bool,
    ocr_languages_cache: std::cell::RefCell<Option<Vec<(String, String)>>>,
}

impl Drop for GlosynApp {
    fn drop(&mut self) {
        self.clear_replacement_back_translation();
        if let Some(cancel) = self.selection_cancel.take() {
            cancel.cancel();
        }
        // The desktop exit gate completes persistence before the model is dropped.
        platform::destroy_window(self.tray_popup_hwnd);
        if self.ui_host.is_none() {
            platform::hide_native_badge();
            platform::clear_badge_click_handler();
        }
    }
}

fn build_app_runtime() -> Option<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .ok()
}

impl GlosynApp {
    pub(crate) fn ensure_history_loaded(&mut self) {
        if self.history_loaded {
            return;
        }
        self.history = Arc::new(HistoryStore::load());
        self.history_loaded = true;
        if let Some(error) = self.history.load_error() {
            self.notify(error.to_owned(), true);
        }
    }

    pub fn new(wake: Wake, settings: Settings, settings_existed: bool) -> Self {
        Self::new_inner(wake, settings, settings_existed, None)
    }

    pub(crate) fn startup_integrations(&self) -> Result<(), String> {
        check_startup_integrations(
            &self.settings,
            self.hotkeys.as_ref(),
            self._tray.is_some() && self.tray_popup_hwnd != 0,
        )
    }

    pub(crate) fn new_ui_host(
        wake: Wake,
        settings: Settings,
        settings_existed: bool,
        connection: Arc<PipeConnection>,
        hidden: bool,
        local_session: Option<uuid::Uuid>,
    ) -> Self {
        let mut app = Self::new_inner(wake, settings, settings_existed, Some((connection, hidden)));
        app.set_local_session(local_session);
        app.listen_to_resident();
        if app.mode == Mode::Bubble {
            app.show_bubble(None);
        }
        app
    }

    fn new_inner(
        wake: Wake,
        settings: Settings,
        settings_existed: bool,
        ui_host: Option<(Arc<PipeConnection>, bool)>,
    ) -> Self {
        let dark = settings.dark_mode.unwrap_or_else(platform::is_dark_mode);
        diagnostics::set_file_logging(settings.diagnostics_logging);
        diagnostics::info(
            diagnostics::Category::System,
            "app_started",
            serde_json::json!({
                "version": env!("CARGO_PKG_VERSION"),
                "elevated": platform::is_current_process_elevated(),
            }),
        );
        let credentials = Credentials::load(&settings.services);
        let hidden = ui_host.as_ref().map_or_else(
            || std::env::args_os().any(|arg| arg == "--hidden" || arg == "--hidden-prewarm"),
            |(_, hidden)| *hidden,
        );
        let start_settings = std::env::args().any(|arg| arg == "--settings");
        let (run_tx, run_rx) = unbounded_channel();
        let (event_tx, event_rx) = std_mpsc::channel();
        let (tray_tx, tray_rx) = crossbeam_unbounded();
        let (hotkey_tx, hotkey_rx) = crossbeam_unbounded();
        if ui_host.is_none() {
            let wake_tx = event_tx.clone();
            let wake_ctx = wake.clone();
            platform::spawn_wakeup_listener(move |restart, open_settings| {
                let event = if restart {
                    AppEvent::ResidentCommand(ResidentToUi::Shutdown)
                } else {
                    AppEvent::Wakeup { open_settings }
                };
                let _ = wake_tx.send(event);
                wake_ctx.send();
            });
        }
        if ui_host.is_none() {
            let hotkey_ctx = wake.clone();
            std::thread::spawn(move || {
                let receiver = GlobalHotKeyEvent::receiver();
                while let Ok(event) = receiver.recv() {
                    let _ = hotkey_tx.send(event);
                    hotkey_ctx.send();
                }
            });
        }
        let (trigger_handle, trigger_rx) = if ui_host.is_none() {
            let trig_ctx = wake.clone();
            let (handle, receiver) = trigger::spawn(
                build_trigger_config(&settings),
                Arc::new(move || trig_ctx.send()),
            );
            (Some(handle), receiver)
        } else {
            let (_trigger_tx, trigger_rx) = crossbeam_unbounded();
            (None, trigger_rx)
        };
        let hotkeys = ui_host
            .is_none()
            .then(|| build_hotkeys(&settings))
            .flatten();
        let mut hotkey_errors = hotkeys
            .as_ref()
            .map(|h| h.errors.clone())
            .unwrap_or_default();
        let tray_menu_state = Arc::new(Mutex::new(build_tray_menu_state(
            hotkeys.as_ref(),
            &hotkey_errors,
            &crate::updater::UpdateState::Idle,
            settings.minimal_translation,
            false,
            settings.pin_follow_selection,
        )));
        let tray_popup_hwnd = if ui_host.is_none() {
            platform::create_tray_popup_host()
        } else {
            0
        };
        if ui_host.is_none() {
            use std::sync::atomic::{AtomicBool, Ordering};
            let icon_ctx = wake.clone();
            let menu_state_ref = tray_menu_state.clone();
            let menu_open = Arc::new(AtomicBool::new(false));
            tray_icon::TrayIconEvent::set_event_handler(Some(
                move |event: tray_icon::TrayIconEvent| match event {
                    tray_icon::TrayIconEvent::Click {
                        button: tray_icon::MouseButton::Left,
                        button_state: tray_icon::MouseButtonState::Up,
                        ..
                    } => {
                        let _ = tray_tx.send(TrayEvent::TogglePanel);
                        icon_ctx.send();
                    }
                    tray_icon::TrayIconEvent::Click {
                        button: tray_icon::MouseButton::Right,
                        button_state: tray_icon::MouseButtonState::Up,
                        ..
                    } if menu_open
                        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok() =>
                    {
                        let state = menu_state_ref
                            .lock()
                            .ok()
                            .map(|g| g.clone())
                            .unwrap_or_default();
                        let selected = platform::show_tray_menu(tray_popup_hwnd, &state);
                        menu_open.store(false, Ordering::SeqCst);
                        if let Some(action) = selected {
                            let _ = tray_tx.send(TrayEvent::Action(action));
                            icon_ctx.send();
                        }
                    }
                    _ => {}
                },
            ));
        }
        let tray_dark = platform::is_system_dark_mode();
        let tray = ui_host
            .is_none()
            .then(|| build_tray(&hotkey_errors, tray_dark))
            .flatten();
        if ui_host.is_none() && (tray.is_none() || tray_popup_hwnd == 0) {
            hotkey_errors.push(TRAY_UNAVAILABLE.into());
        }
        let autostart_error = (ui_host.is_none() || start_settings)
            .then(|| platform::check_autostart(settings.login_mode).err())
            .flatten();

        let updates = ui_host.is_none().then(|| {
            let sender = event_tx.clone();
            let wake = wake.clone();
            session::Session::new(&settings.update, move |event| {
                let _ = sender.send(AppEvent::Update(event));
                wake.send();
            })
        });
        let mut app = Self {
            settings,
            credentials,
            history: Arc::default(),
            history_loaded: false,
            history_dirty: false,
            history_writer: None,
            deferred_flashcard_reviews: Vec::new(),
            history_busy: false,
            history_purge: None,
            deleted_history: None,
            history_exit_ready: false,
            history_exit_requested: false,
            close_settings_after_save: false,
            pending_settings: None,
            update_history_flush: None,
            mode: if hidden {
                Mode::Hidden
            } else if start_settings {
                Mode::Settings
            } else {
                Mode::Bubble
            },
            badge: None,
            bubble: BubbleState {
                source_lang: "auto".into(),
                target_lang: String::new(),
                ..Default::default()
            },
            minimal: MinimalState::default(),
            snip: SnipState::default(),
            settings_ui: None,
            update_state: crate::updater::UpdateState::Idle,
            notice: None,
            term_undo: None,
            copy_notice: None,
            copied_until: HashMap::new(),
            failed_copy_button: None,
            dark,
            hotkey_errors,
            autostart_error,
            runtime: None,
            lazy_runtime: true,
            wake,
            ui_host: ui_host.map(|(connection, _)| connection),
            foreground_watch: None,
            last_tray_sync: None,
            window_revision: 0,
            window_position: None,
            restore_focus: false,
            ui_dirty_pending: false,
            run_tx,
            run_rx,
            event_tx,
            event_rx,
            hotkeys,
            hotkey_recording: false,
            trigger_handle,
            trigger_rx,
            _tray: tray,
            tray_dark,
            tray_popup_hwnd,
            clipboard_restoring: false,
            tray_menu_state,
            tray_rx,
            hotkey_rx,
            next_run_id: 1,
            capture_seq: 0,
            badge_capture: None,
            selection_cancel: None,
            replacement: None,
            selection_write_target: None,
            back_translation_handle: None,
            active_run: None,
            translation_cache: TranslationCache::default(),
            translation_cache_loaded: false,
            quitting: false,
            translation_handles: HashMap::new(),
            lexical_handle: None,
            prewarm_handle: None,
            auxiliary_requests: Vec::new(),
            local_session: None,
            history_before_local: None,
            updates,
            panel_blocker: None,
            probe_countdown: None,
            probe_status: None,
            anki_generation: 0,
            anki_testing: false,
            anki_syncing: false,
            anki_status: None,
            anki_connection: None,
            bubble_height: 156.0,
            minimal_height: 112.0,
            bubble_resizing: false,
            suppress_focus_restore_once: false,
            last_focused: false,
            last_focused_at: None,
            previous_foreground: 0,
            selection_paused: false,
            whats_new: None,
            last_snip_region: None,
            previous_snip_region: None,
            ocr_prefer_minimal: None,
            ocr_from_clipboard: false,
            ocr_languages_cache: std::cell::RefCell::new(None),
        };
        app.bubble.target_lang = app.settings.reading_language().into();
        app.bubble.focus_composer = !hidden && !start_settings;
        app.bootstrap_release_notes(settings_existed, hidden, start_settings);
        if let Some(error) = &app.autostart_error {
            app.notify(error.clone(), true);
        } else if let Some(warning) = app.hotkey_errors.first() {
            app.notify(warning.clone(), true);
        }
        if start_settings {
            app.ensure_history_loaded();
            let ui = SettingsUi::new(&app.settings, &app.credentials, Mode::Hidden);
            let languages = ui.ocr_languages.clone();
            *app.ocr_languages_cache.borrow_mut() = Some(languages);
            app.settings_ui = Some(ui);
        }
        app.install_badge_click_handler();
        app
    }

    fn listen_to_resident(&mut self) {
        let Some(connection) = self.ui_host.clone() else {
            return;
        };
        self.foreground_watch = Some(trigger::watch_foreground());
        self.tray_popup_hwnd = platform::create_tray_popup_host();
        if self.tray_popup_hwnd == 0 {
            self.notify(
                "剪贴板辅助窗口创建失败，部分取词和替换操作不可用。".into(),
                true,
            );
        }
        let event_tx = self.event_tx.clone();
        let wake = self.wake.clone();
        let mut session = self.local_session;
        std::thread::spawn(move || {
            while let Ok((Some(mut command), _)) = connection.receive() {
                if let Some(selection) = command.selection_mut() {
                    selection.local_foreground_epoch = trigger::foreground_epoch();
                }
                if let ResidentToUi::LocalSession(next) = &command {
                    session = *next;
                }
                let event = match session {
                    Some(id) if command.carries_query() => AppEvent::LocalCommand(id, command),
                    _ => AppEvent::ResidentCommand(command),
                };
                if event_tx.send(event).is_err() {
                    break;
                }
                wake.send();
            }
        });
    }

    pub(crate) fn ensure_runtime(&mut self) -> Option<tokio::runtime::Handle> {
        if let Some(rt) = &self.runtime {
            return Some(rt.handle().clone());
        }
        if self.lazy_runtime {
            if let Some(rt) = build_app_runtime() {
                let handle = rt.handle().clone();
                audio::set_runtime_handle(handle.clone());
                self.runtime = Some(rt);
                return Some(handle);
            }
            self.lazy_runtime = false;
        }
        None
    }

    pub(crate) fn install_badge_click_handler(&self) {
        if self.ui_host.is_some() {
            return;
        }
        let badge_tx = self.event_tx.clone();
        let badge_wake = self.wake.clone();
        platform::set_badge_click_handler(move |click| {
            let _ = badge_tx.send(AppEvent::BadgeClicked(click));
            badge_wake.send();
        });
    }

    pub(crate) fn prewarm_engines(&mut self) {
        if self.local_only()
            || self
                .prewarm_handle
                .as_ref()
                .is_some_and(|task| !task.is_finished())
        {
            return;
        }
        let Some(service) = providers::prewarm_target(&self.settings, &self.credentials) else {
            return;
        };
        let Some(runtime) = self.ensure_runtime() else {
            return;
        };
        if !providers::should_prewarm_now(service, providers::PREWARM_COOLDOWN) {
            return;
        }
        let settings = self.settings.clone();
        let creds = self.credentials.clone();
        self.prewarm_handle = Some(runtime.spawn(async move {
            providers::prewarm_engine(service, &settings, &creds).await;
        }));
    }

    pub(crate) fn is_ui_host(&self) -> bool {
        self.ui_host.is_some()
    }

    pub(crate) fn send_resident(&self, message: UiToResident) {
        if let Some(connection) = &self.ui_host
            && let Err(error) = connection.send_ui(message)
        {
            diagnostics::warn(
                diagnostics::Category::System,
                "resident_send_failed",
                serde_json::json!({ "reason": error }),
            );
        }
    }

    pub(crate) fn notify_ui_host_exit(&self, idle: bool) {
        let message = if idle {
            UiToResident::IdleExit
        } else {
            UiToResident::QuitAll
        };
        self.send_resident(message);
    }

    #[cfg(test)]
    pub(crate) fn attach_test_resident(&mut self) -> PipeConnection {
        use std::sync::atomic::{AtomicU32, Ordering};
        static NEXT_TEST_ID: AtomicU32 = AtomicU32::new(1_000_000);
        let name = crate::ipc::pipe_name_for_current_user(
            std::process::id() + NEXT_TEST_ID.fetch_add(1, Ordering::Relaxed),
        )
        .unwrap();
        let server = crate::ipc::PipeServer::new(&name).unwrap();
        self.ui_host = Some(Arc::new(crate::ipc::connect(&name).unwrap()));
        self.updates = None;
        let resident = server.accept().unwrap();
        self.listen_to_resident();
        resident
    }

    #[cfg(test)]
    pub(crate) fn for_test() -> Self {
        audio::set_local_only(false);
        config::isolate_data_dir();
        let settings = Settings::default();
        let (run_tx, run_rx) = unbounded_channel();
        let (event_tx, event_rx) = std_mpsc::channel();
        let (_tray_tx, tray_rx) = crossbeam_unbounded();
        let (_hotkey_tx, hotkey_rx) = crossbeam_unbounded();
        let (_trigger_tx, trigger_rx) = crossbeam_unbounded();
        let sender = event_tx.clone();
        let updates = Some(session::Session::new(&settings.update, move |event| {
            let _ = sender.send(AppEvent::Update(event));
        }));
        let mut app = Self {
            settings,
            credentials: Credentials::default(),
            history: Arc::default(),
            history_loaded: true,
            history_dirty: false,
            history_writer: None,
            deferred_flashcard_reviews: Vec::new(),
            history_busy: false,
            history_purge: None,
            deleted_history: None,
            history_exit_ready: false,
            history_exit_requested: false,
            close_settings_after_save: false,
            pending_settings: None,
            update_history_flush: None,
            mode: Mode::Bubble,
            badge: None,
            bubble: BubbleState {
                source_lang: "auto".into(),
                target_lang: "zh-HANS".into(),
                ..Default::default()
            },
            minimal: MinimalState::default(),
            snip: SnipState::default(),
            settings_ui: None,
            update_state: crate::updater::UpdateState::Idle,
            notice: None,
            term_undo: None,
            copy_notice: None,
            copied_until: HashMap::new(),
            failed_copy_button: None,
            dark: true,
            hotkey_errors: Vec::new(),
            autostart_error: None,
            runtime: None,
            lazy_runtime: false,
            wake: Wake::channel().0,
            ui_host: None,
            foreground_watch: None,
            last_tray_sync: None,
            window_revision: 0,
            window_position: None,
            restore_focus: false,
            ui_dirty_pending: false,
            run_tx,
            run_rx,
            event_tx,
            event_rx,
            hotkeys: None,
            hotkey_recording: false,
            trigger_handle: None,
            trigger_rx,
            _tray: None,
            tray_dark: true,
            tray_popup_hwnd: 0,
            clipboard_restoring: false,
            tray_menu_state: Arc::new(Mutex::new(platform::TrayMenuState::default())),
            tray_rx,
            hotkey_rx,
            next_run_id: 1,
            capture_seq: 0,
            badge_capture: None,
            selection_cancel: None,
            replacement: None,
            selection_write_target: None,
            back_translation_handle: None,
            active_run: None,
            translation_cache: TranslationCache::default(),
            translation_cache_loaded: false,
            quitting: false,
            translation_handles: HashMap::new(),
            lexical_handle: None,
            prewarm_handle: None,
            auxiliary_requests: Vec::new(),
            local_session: None,
            history_before_local: None,
            updates,
            panel_blocker: None,
            probe_countdown: None,
            probe_status: None,
            anki_generation: 0,
            anki_testing: false,
            anki_syncing: false,
            anki_status: None,
            anki_connection: None,
            bubble_height: 156.0,
            minimal_height: 112.0,
            bubble_resizing: false,
            suppress_focus_restore_once: false,
            last_focused: true,
            last_focused_at: Some(Instant::now()),
            previous_foreground: 0,
            selection_paused: false,
            whats_new: None,
            last_snip_region: None,
            previous_snip_region: None,
            ocr_prefer_minimal: None,
            ocr_from_clipboard: false,
            ocr_languages_cache: std::cell::RefCell::new(None),
        };
        app.bubble.target_lang = app.settings.reading_language().into();
        app
    }

    pub fn active_ui_scale(&self) -> f32 {
        let raw = self
            .visible_settings()
            .map(|s| s.draft.ui_scale)
            .unwrap_or(self.settings.ui_scale);
        crate::config::clamp_ui_scale(raw)
    }

    pub fn bubble_width(&self) -> f32 {
        (config::clamp_bubble_width(self.settings.bubble_width) * self.active_ui_scale()).round()
    }

    /// Update the bubble width without leaving a stale width in an open settings
    /// draft. Non-persisted updates are used for live drag resizing.
    pub fn set_bubble_width(&mut self, logical_width: f32, persist: bool) {
        let width = config::clamp_bubble_width(logical_width);
        if persist {
            self.apply_instant_setting(|settings| settings.bubble_width = width);
            // The desktop loop reconciles the native window with the persisted
            // width and keeps the current position after a drag.
            self.window_revision = self.window_revision.wrapping_add(1);
            self.wake.send();
        } else {
            self.settings.bubble_width = width;
            if let Some(ui) = &mut self.settings_ui {
                ui.draft.bubble_width = width;
                ui.original_draft.bubble_width = width;
            }
        }
    }

    pub fn reset_bubble_width(&mut self) {
        // Keep the current top-left corner and height when restoring the default
        // width, otherwise the desktop loop would reposition from stale geometry.
        let hwnd = platform::main_window();
        if let Some((left, top, right, bottom)) = platform::window_rect(hwnd)
            && let Some(mon) = screen::monitor_at_point((left + right) / 2, top)
        {
            self.window_position = Some((left, top));
            self.bubble_height = ((bottom - top) as f32 / mon.scale.max(0.1)).max(1.0);
        }
        self.set_bubble_width(config::DEFAULT_BUBBLE_WIDTH, true);
    }

    /// Flip runtime selection do-not-disturb without persisting it, so a restart
    /// always restores automatic selection translation.
    pub fn toggle_pause_selection(&mut self) {
        self.selection_paused = !self.selection_paused;
        self.send_resident(UiToResident::SelectionPaused(self.selection_paused));
        if self.mode == Mode::Badge {
            self.request_hide();
        }
        if let Some(trig) = &self.trigger_handle {
            trig.update_config(self.trigger_config());
        }
        self.refresh_tray_state();
        let status = if self.selection_paused {
            "自动划词已暂停（免打扰）"
        } else {
            "自动划词已恢复"
        };
        self.notify(status.into(), false);
        self.wake.send();
    }

    fn toggle_pin_follow_selection(&mut self) {
        let was_enabled = self.settings.pin_follow_selection;
        self.apply_instant_setting(|settings| {
            settings.pin_follow_selection = !was_enabled;
        });
        if self.settings.pin_follow_selection == was_enabled {
            return;
        }
        let status = if self.settings.pin_follow_selection && self.selection_paused {
            "已开启固定窗口跟随划词（当前自动划词已暂停，可在托盘恢复）"
        } else if self.settings.pin_follow_selection {
            "已开启固定窗口跟随划词"
        } else {
            "已关闭固定窗口跟随划词"
        };
        self.notify(status.into(), false);
        self.wake.send();
    }

    /// Persist and apply a setting immediately while preserving every unsaved
    /// draft edit (credentials, URLs, paths, hotkeys, glossary) in the settings UI.
    fn instant_setting_blocked(&mut self) -> bool {
        if self.history_busy || self.history_exit_ready || self.update_state.blocks_work() {
            self.notify("正在保存历史或安装更新，请稍候。".into(), true);
            true
        } else {
            false
        }
    }

    pub fn apply_instant_setting(&mut self, change: impl Fn(&mut Settings)) {
        self.request_ui_refresh();
        self.save_quick_setting(change);
    }

    pub fn repair_autostart(&mut self) {
        if self.instant_setting_blocked() {
            return;
        }
        let mode = self.settings.login_mode;
        match platform::save_with_autostart(Some(mode), || {
            config::save_login_change(&self.settings)
        }) {
            Ok(()) => {
                self.autostart_error = None;
                self.send_resident(UiToResident::ConfigChanged);
                self.notify("登录启动项已修复。".into(), false);
            }
            Err(error) => {
                self.autostart_error = Some(error.clone());
                self.notify(error, true);
            }
        }
        self.request_ui_refresh();
    }

    fn apply_instant_side_effects(&mut self, previous: &Settings) {
        diagnostics::set_file_logging(self.settings.diagnostics_logging);
        self.send_resident(UiToResident::ConfigChanged);
        if self.bubble.active_scene.is_none()
            && self.bubble.llm_profile_override.as_ref() == Some(&self.settings.llm_profile)
        {
            self.bubble.llm_profile_override = None;
        }
        if !self.settings.app_scene_presets {
            self.bubble.active_scene = None;
        } else if !previous.app_scene_presets
            || previous.app_scene_rules != self.settings.app_scene_rules
        {
            self.refresh_active_scene();
        }
        if self.settings.ui_scale != previous.ui_scale {
            self.window_revision = self.window_revision.wrapping_add(1);
        }
        if translation_settings_changed(previous, &self.settings)
            || previous.history_enabled != self.settings.history_enabled
            || previous.disk_cache_enabled != self.settings.disk_cache_enabled
        {
            self.reset_translation_cache(&[]);
        }
        self.refresh_active_run_settings();
        if self.settings.service_enabled("dictionary") {
            translate::dictionary::warm_up({
                let wake = self.wake.clone();
                move || wake.send()
            });
        }
        self.reconfigure_updates();
        if self.bubble.source.trim().is_empty() && !self.bubble.target_lang_manual {
            self.bubble.target_lang = self.settings.reading_language().into();
        }
        self.dark = self
            .settings
            .dark_mode
            .unwrap_or_else(platform::is_dark_mode);
        if let Some(trig) = &self.trigger_handle {
            trig.update_config(self.trigger_config());
        }
        self.refresh_tray_state();
    }

    fn refresh_active_run_settings(&mut self) {
        let active_profile = self.active_llm_profile().to_owned();
        let settings = &self.settings;
        if let Some(run) = &mut self.active_run {
            run.deferred_services
                .retain(|service| settings.service_enabled(&service.name()));
            if let Some(hedge) = &run.hedge
                && (!settings.hedged_minimal_enabled
                    || !settings.service_enabled(&hedge.backup.name()))
                && !self
                    .bubble
                    .cards
                    .iter()
                    .any(|card| card.service == hedge.backup && card.run_id == run.id)
                && hedge.control.cancel_backup()
            {
                if settings.service_enabled(&hedge.backup.name()) {
                    run.deferred_services.insert(0, hedge.backup);
                }
                run.hedge = None;
            }
            let history_enabled = run.settings.history_enabled && settings.history_enabled;
            self.history_dirty &= history_enabled;
            run.settings = settings.clone();
            run.settings.history_enabled = history_enabled;
            run.settings.llm_profile = active_profile;
        }
    }

    fn pinned_for_follow(&self) -> bool {
        (self.mode == Mode::Bubble && self.bubble.pinned)
            || (self.mode == Mode::Minimal && self.minimal.pinned && self.replacement.is_none())
    }

    fn pin_follow_active(&self) -> bool {
        self.settings.pin_follow_selection && !self.selection_paused && self.pinned_for_follow()
    }

    fn can_follow_selection(&self) -> bool {
        self.pin_follow_active()
            && self.panel_blocker.is_none()
            && !self.bubble.dirty
            && !self.bubble.composing
            && !self.bubble.local_ocr
            && !self.replacing()
            && !self.clipboard_restoring
            && !selection::has_backup()
    }

    fn trigger_config(&self) -> TriggerConfig {
        let mut cfg = build_trigger_config(&self.settings);
        cfg.paused = self.selection_paused;
        cfg.follow_selection = self.pin_follow_active();
        cfg
    }

    fn sync_trigger_config(&self) {
        if let Some(trig) = &self.trigger_handle {
            trig.update_config(self.trigger_config());
        }
    }

    pub fn toggle_pin(&mut self) {
        if self.mode == Mode::Minimal {
            self.minimal.pinned = !self.minimal.pinned;
        } else {
            self.bubble.pinned = !self.bubble.pinned;
        }
        self.sync_trigger_config();
    }

    fn refresh_active_scene(&mut self) {
        self.bubble.active_scene =
            translate::scene::for_window(self.previous_foreground, &self.settings);
    }

    fn scene_changes(&self) -> Vec<String> {
        let mut changes = Vec::new();
        let Some(scene) = &self.bubble.active_scene else {
            return changes;
        };
        if self.bubble.llm_profile_override.is_none()
            && let Some(profile) = &scene.llm_profile
            && *profile != self.settings.llm_profile
        {
            changes.push(translate::style_short_label(profile, &self.settings));
        }
        if let Some(run) = &self.active_run {
            if run.scene_target_changed {
                changes.push(format!("→ {}", languages::short_name(&run.target_lang)));
            }
            if run.scene_source_changed {
                changes.push("原文预处理".into());
            }
        }
        changes
    }

    pub(crate) fn active_scene_label(&self) -> Option<String> {
        if !self.settings.app_scene_presets {
            return None;
        }
        let scene = self.bubble.active_scene.as_ref()?;
        let mut changes = self.scene_changes();
        if changes.is_empty() {
            return None;
        }
        if !scene.label.is_empty() {
            changes.insert(0, scene.label.clone());
        }
        Some(changes.join(" · "))
    }

    pub fn clear_active_scene(&mut self) {
        if self.replacement_writing() || self.bubble.active_scene.is_none() {
            return;
        }
        let refresh = !self.scene_changes().is_empty()
            && matches!(self.mode, Mode::Bubble | Mode::Minimal)
            && !self.bubble.dirty
            && !self.bubble.composing
            && self.active_run.is_some()
            && self.can_resubmit_source();
        if refresh && !self.begin_translation() {
            return;
        }
        self.bubble.active_scene = None;
        if refresh {
            self.resubmit_translation(self.replacement_polishing(), TranslationIntent::Submit);
        }
    }

    fn cached_ocr_languages(&self) -> Vec<(String, String)> {
        if let Some(cached) = self.ocr_languages_cache.borrow().clone() {
            return cached;
        }
        let options = ocr_language_options();
        *self.ocr_languages_cache.borrow_mut() = Some(options.clone());
        options
    }

    fn ocr_language_cycle_options(&self) -> Vec<(String, String)> {
        if let Some(cached) = self.ocr_languages_cache.borrow().clone() {
            return cached;
        }
        let mut out = vec![(String::new(), "自动".to_owned())];
        for (code, label) in config::OCR_LANGUAGE_PRESETS.iter().skip(1) {
            out.push(((*code).to_owned(), (*label).to_owned()));
        }
        out
    }

    pub fn cycle_ocr_language(&mut self) {
        let options = self.ocr_language_cycle_options();
        if options.len() <= 1 {
            return;
        }
        let current = self.settings.ocr_language.trim();
        let next_idx = options
            .iter()
            .position(|(code, _)| code.eq_ignore_ascii_case(current))
            .map(|idx| (idx + 1) % options.len())
            .unwrap_or(0);
        let next_code = options[next_idx].0.clone();
        self.apply_instant_setting(|settings| settings.ocr_language.clone_from(&next_code));
    }

    pub fn ocr_language_display(&self) -> String {
        let code = self.settings.ocr_language.trim();
        if code.is_empty() {
            return "自动".into();
        }
        if let Some((_, label)) = self
            .cached_ocr_languages()
            .iter()
            .find(|(tag, _)| tag.eq_ignore_ascii_case(code))
        {
            return label.clone();
        }
        config::ocr_language_label(code)
    }

    pub fn minimal_width(&self) -> f32 {
        (MINIMAL_WIDTH * self.active_ui_scale()).round()
    }

    pub(crate) fn has_minimal_source(&self) -> bool {
        self.mode == Mode::Minimal
            && !self.bubble.source.is_empty()
            && self.minimal.ocr_text.is_none()
            && !self.minimal.recognizing
    }

    pub fn max_bubble_height(&self) -> f32 {
        let scale = self.active_ui_scale();
        let cap = 760.0 * scale;
        let available = active_monitor_work_height()
            .map(|h| (h - 28.0).max(120.0))
            .unwrap_or(cap);
        available.min(cap)
    }

    pub fn max_minimal_height(&self) -> f32 {
        let cap = (MINIMAL_MAX_HEIGHT * self.active_ui_scale().max(1.0)).round();
        active_monitor_work_height()
            .map(|h| (h - 28.0).clamp(180.0, cap))
            .unwrap_or(cap)
    }

    fn visible_settings(&self) -> Option<&SettingsUi> {
        self.settings_ui
            .as_ref()
            .filter(|_| self.mode == Mode::Settings)
    }

    fn suspend_settings(&mut self) {
        if self.mode == Mode::Settings
            && let Some(ui) = &mut self.settings_ui
        {
            ui.recording = None;
            ui.confirm_discard = false;
            if !ui.has_unsaved_changes() {
                self.settings_ui = None;
            }
            self.dark = self
                .settings
                .dark_mode
                .unwrap_or_else(platform::is_dark_mode);
        }
    }

    /// Active translation style for the Bubble panel: temporary session override
    /// when set, then foreground app scene preset when enabled, otherwise Settings default.
    pub fn active_llm_profile(&self) -> &str {
        self.bubble
            .llm_profile_override
            .as_deref()
            .or_else(|| {
                self.settings
                    .app_scene_presets
                    .then_some(self.bubble.active_scene.as_ref())
                    .flatten()
                    .and_then(|scene| scene.llm_profile.as_deref())
            })
            .unwrap_or(self.settings.llm_profile.as_str())
    }

    /// Temporarily adjust the translation style for the active Bubble session
    /// without mutating or overwriting the saved default in `settings.json`.
    pub fn set_temp_llm_profile(&mut self, code: &str) {
        let profile = (self.bubble.active_scene.is_some() || code != self.settings.llm_profile)
            .then(|| code.to_owned());
        self.change_temp_llm_profile(profile);
    }

    pub fn reset_temp_llm_profile(&mut self) {
        self.change_temp_llm_profile(None);
    }

    fn change_temp_llm_profile(&mut self, profile: Option<String>) {
        if self.bubble.llm_profile_override == profile {
            return;
        }
        let translate = (self.mode == Mode::Bubble
            || (self.mode == Mode::Minimal
                && !self.replacing()
                && self.minimal.ocr_text.is_none()))
            && self.can_resubmit_source();
        if !self.translation_change_allowed() || (translate && !self.abort_translations()) {
            return;
        }
        self.bubble.llm_profile_override = profile;
        if translate {
            self.submit();
        }
    }

    pub fn can_resubmit_source(&self) -> bool {
        !self.bubble.local_ocr && !self.bubble.source.trim().is_empty()
    }

    fn can_retranslate_capture(&self) -> bool {
        !self.replacing()
            && !self.local_only()
            && !self.bubble.dirty
            && !self.bubble.composing
            && self.can_resubmit_source()
            && (self.has_minimal_source()
                || self.has_selection_write_target()
                || (self.mode == Mode::Bubble
                    && self.bubble.from_ocr
                    && self.snip.overlay.is_some()))
    }

    fn retranslate_capture(&mut self, source: String, target: String, manual_target: bool) -> bool {
        if !self.begin_translation() {
            return false;
        }
        self.bubble.source_lang = source;
        self.bubble.target_lang_manual = manual_target;
        if self.bubble.from_ocr {
            self.change_snip_target(&target);
        } else {
            self.change_translation_direction(target, TranslationIntent::Submit);
        }
        true
    }

    pub fn set_source_language(&mut self, language: &str) {
        if self.can_retranslate_capture() {
            self.retranslate_capture(
                language.into(),
                self.bubble.target_lang.clone(),
                self.bubble.target_lang_manual,
            );
            return;
        }
        if !self.prepare_translation_change() {
            return;
        }
        self.bubble.source_lang = language.into();
        if self.can_resubmit_source() {
            self.submit();
        }
    }

    pub fn set_target_language(&mut self, language: &str) {
        if self.replacement_writing() {
            return;
        }
        if self.can_retranslate_capture() {
            self.retranslate_capture(self.bubble.source_lang.clone(), language.into(), true);
            return;
        }
        if !self.prepare_translation_change() {
            return;
        }
        self.bubble.target_lang = language.into();
        self.bubble.target_lang_manual = true;
        self.sync_replacement_polish_with_target();
        if self.can_resubmit_source() {
            self.submit();
        }
    }

    pub fn swappable_source(&self) -> Option<&str> {
        if !self.can_resubmit_source() || self.bubble.composing || self.replacement_writing() {
            return None;
        }
        let source = if self.bubble.source_lang == "auto" {
            if self.bubble.source_mixed {
                return None;
            }
            languages::canonical(&self.bubble.detected)
        } else {
            &self.bubble.source_lang
        };
        let target = &self.bubble.target_lang;
        let languages = languages::list();
        (languages.iter().any(|code| code == source)
            && languages.contains(target)
            && !languages::same_language(source, target))
        .then_some(source)
    }

    pub fn swap_languages(&mut self) -> bool {
        let Some(target) = self.swappable_source().map(str::to_owned) else {
            return false;
        };
        if self.can_retranslate_capture() {
            return self.retranslate_capture(self.bubble.target_lang.clone(), target, true);
        }
        if !self.prepare_translation_change() {
            return false;
        }
        self.bubble.target_lang_manual = true;
        self.start_translation(
            self.bubble.source.clone(),
            self.bubble.target_lang.clone(),
            target,
        );
        true
    }

    pub(crate) fn toggle_history(&mut self) {
        if self.local_only() || self.replacement_writing() {
            return;
        }
        self.ensure_history_loaded();
        self.bubble.show_services = false;
        if self.mode == Mode::Minimal {
            self.expand_minimal_to_bubble();
        }
        self.bubble.show_history = !self.bubble.show_history;
    }

    pub fn load_history_entry(&mut self, entry: HistoryEntry) {
        if self.local_only() {
            return;
        }
        self.ensure_history_loaded();
        if !self.abort_translations() {
            return;
        }
        audio::stop(Some(&self.wake));
        self.next_capture_seq();
        let service = self
            .settings
            .services
            .resolve(&entry.service)
            .unwrap_or(Service::SavedResult);
        let mut card = CardState::new(service);
        card.text = entry.translation;
        card.finished = true;
        self.bubble.cards = vec![card];
        self.bubble.source = entry.source;
        self.bubble.local_ocr = false;
        self.bubble.from_ocr = false;
        self.bubble.naming_requested = false;
        self.bubble.detected.clear();
        self.bubble.source_mixed = langdetect::is_mixed_language(&self.bubble.source);
        self.bubble.auto_rerouted = false;
        self.bubble.lexical = None;
        self.bubble.dirty = false;
        self.bubble.last_edit = None;
        self.bubble.recognizing = false;
        self.bubble.active_scene = None;
        self.minimal = MinimalState::default();
        self.bubble.show_history = false;
        self.bubble.source_lang = entry.source_lang;
        self.bubble.target_lang = entry.target_lang;
        self.bubble.target_lang_manual = true;
        self.bubble.focus_composer = true;
    }

    pub fn viewing_saved_translation(&self) -> bool {
        self.active_run.is_none()
            && self
                .bubble
                .cards
                .first()
                .is_some_and(|card| card.finished && card.run_id == 0)
    }

    pub fn toggle_current_star(&mut self) {
        if self.local_only() {
            self.notify("本次仅本机，已暂停收藏。".into(), false);
            return;
        }
        self.ensure_history_loaded();
        let src = self.bubble.source.trim().to_owned();
        if src.is_empty() {
            return;
        }
        let target = self.bubble.target_lang.clone();
        let fallback = self.current_entry(&src, &self.bubble.source_lang, &target);
        if fallback.is_none()
            && !self.history.is_starred(&src, &target)
            && self.history.lookup(&src, &target).is_none()
        {
            self.notify(self.unavailable_result().into(), false);
            return;
        }
        let path = crate::history::history_path();
        self.begin_history_task(move |history| {
            let starred =
                Arc::make_mut(history).edit(&path, |h| h.toggle_star(&src, &target, fallback))?;
            Ok(HistoryTaskOutcome::Starred(starred))
        });
    }

    pub fn flashcard_deck(&self, limit: usize) -> Vec<crate::history::HistoryEntry> {
        self.history.flashcard_deck(limit)
    }

    pub fn record_flashcard_review_grade(
        &mut self,
        source: &str,
        target_lang: &str,
        grade: ReviewGrade,
    ) {
        self.ensure_history_loaded();
        if self.history_busy
            || matches!(
                self.update_state,
                crate::updater::UpdateState::SavingHistory { .. }
            )
        {
            self.deferred_flashcard_reviews.push((
                source.to_owned(),
                target_lang.to_owned(),
                grade,
            ));
            return;
        }
        if self.history_exit_ready || self.update_state.blocks_work() {
            self.notify("正在退出或安装更新，本次闪卡评分未保存。".into(), true);
            return;
        }
        if let Err(error) = self
            .ensure_history_writer()
            .and_then(|writer| writer.save_review_grade(source, target_lang, grade))
        {
            self.notify(error, true);
        }
    }

    fn enqueue_deferred_flashcard_reviews(&mut self) -> Result<bool, String> {
        let reviews = std::mem::take(&mut self.deferred_flashcard_reviews);
        if reviews.is_empty() {
            return Ok(false);
        }
        let writer = self
            .ensure_history_writer()
            .map_err(|error| format!("有闪卡评分未能保存：{error}"))?;
        let mut failure = None;
        for (source, target_lang, grade) in reviews {
            if let Err(error) = writer.save_review_grade(&source, &target_lang, grade) {
                failure.get_or_insert(error);
            }
        }
        failure.map_or(Ok(true), |error| {
            Err(format!("有闪卡评分未能保存：{error}"))
        })
    }

    #[cfg(test)]
    pub fn record_flashcard_review(&mut self, source: &str, target_lang: &str, known: bool) {
        self.record_flashcard_review_grade(
            source,
            target_lang,
            crate::history::ReviewGrade::from_bool(known),
        );
    }

    #[cfg(test)]
    pub fn show_selection_badge(
        &mut self,
        text: String,
        cursor_phys: (i32, i32),
        source_hwnd: isize,
    ) {
        self.place_selection_badge(BadgeSelection::at_point(
            source_hwnd,
            Some(text),
            cursor_phys,
            cursor_phys,
        ));
    }

    fn badge_blocked(&self) -> bool {
        !matches!(self.mode, Mode::Hidden | Mode::Badge)
            || self.replacing()
            || self.selection_cancel.is_some()
            || self.clipboard_restoring
            || selection::has_backup()
    }

    fn place_selection_badge(&mut self, selection: BadgeSelection) {
        if self.badge_blocked() || platform::badge_menu_active() {
            return;
        }
        let Some(badge) = BadgeState::place(selection, &self.settings, self.local_only()) else {
            return;
        };
        self.previous_foreground = badge.selection.source_hwnd;
        let same_frame = self
            .badge
            .as_ref()
            .is_some_and(|previous| previous.frame == badge.frame);
        self.window_position = Some((badge.frame.left, badge.frame.top));
        self.badge = Some(badge);
        if self.mode == Mode::Badge && same_frame {
            self.wake.send();
            return;
        }
        self.set_mode(Mode::Badge);
    }

    fn handle_badge_click(&mut self, click: platform::BadgeClick) {
        let Some(badge) = self.badge.take() else {
            return;
        };
        if let Some(trig) = &self.trigger_handle {
            trig.set_badge_visible(false);
        }
        let action = platform::resolve_badge_click(click);
        self.set_mode(Mode::Hidden);
        if self.selection_paused {
            return;
        }
        let action = match action {
            Ok(Some(action)) => action,
            Ok(None) => return,
            Err(error) => {
                platform::show_error(&error);
                return;
            }
        };
        if let Some(command) = crate::resident::dispatch_badge_action(
            action,
            badge.selection,
            self.tray_popup_hwnd,
            &self.settings,
            self.local_only(),
            &self.wake,
        ) {
            self.handle_app_event(AppEvent::ResidentCommand(command));
        }
    }

    fn handle_badge_selection(&mut self, selection: BadgeSelection, intent: SelectionIntent) {
        if self.selection_paused
            || (selection.cursor.is_some()
                && (self.badge_blocked() || !self.settings.hotkeys.selection_badge))
            || self.replacement_writing()
            || !selection.is_current()
            || !trigger::window_allowed(&self.trigger_config(), selection.source_hwnd)
        {
            return;
        }
        self.start_selection_capture(selection.source_hwnd, Some(selection), intent);
    }

    pub fn clear_bubble(&mut self) {
        let cleared = (self.mode == Mode::Bubble
            && !self.local_only()
            && !self.replacing()
            && !self.bubble.source.is_empty())
        .then(|| ClearedInput {
            source: self.bubble.source.clone(),
            local_ocr: self.bubble.local_ocr,
            from_ocr: self.bubble.from_ocr,
            expires: Instant::now() + Duration::from_secs(5),
        });
        if self.try_clear_bubble() {
            self.bubble.cleared_input = cleared;
        }
    }

    pub(crate) fn can_restore_input(&self) -> bool {
        self.mode == Mode::Bubble
            && !self.local_only()
            && !self.bubble.composing
            && self.bubble.source.is_empty()
            && self
                .bubble
                .cleared_input
                .as_ref()
                .is_some_and(|input| input.expires > Instant::now())
    }

    pub(crate) fn restore_input(&mut self) {
        if !self.can_restore_input() {
            return;
        }
        let input = self
            .bubble
            .cleared_input
            .take()
            .expect("checked cleared input");
        self.bubble.source = input.source;
        self.bubble.local_ocr = input.local_ocr;
        self.bubble.from_ocr = input.from_ocr;
        self.bubble.dirty = !self.bubble.local_ocr;
        self.bubble.last_edit = None;
        self.bubble.focus_composer = true;
    }

    fn try_clear_bubble(&mut self) -> bool {
        self.invalidate_capture();
        audio::stop(Some(&self.wake));
        if !self.abort_translations() {
            return false;
        }
        self.minimal = MinimalState::default();
        self.bubble.source.clear();
        self.bubble.local_ocr = false;
        self.bubble.from_ocr = false;
        self.bubble.naming_requested = false;
        self.bubble.cards.clear();
        self.bubble.lexical = None;
        self.bubble.dirty = false;
        self.bubble.last_edit = None;
        self.bubble.recognizing = false;
        self.bubble.detected.clear();
        self.bubble.source_mixed = false;
        self.bubble.auto_rerouted = false;
        self.bubble.active_scene = None;
        self.bubble.target_lang_manual = false;
        self.bubble.target_lang = self.settings.reading_language().into();
        self.bubble_height = 156.0;
        self.bubble.focus_composer = true;
        true
    }

    pub fn on_source_edited(&mut self, text: String) {
        if !self.prepare_translation_change() {
            return;
        }
        self.invalidate_capture();
        self.bubble.source = text;
        self.bubble.naming_requested = false;
        self.bubble.from_ocr = self.bubble.local_ocr;
        self.bubble.cards.clear();
        self.bubble.lexical = None;
        self.bubble.detected.clear();
        self.bubble.source_mixed = false;
        self.bubble.auto_rerouted = false;
        self.minimal = MinimalState::default();
        self.bubble.recognizing = false;
        if self.bubble.source.trim().is_empty() {
            audio::stop(Some(&self.wake));
            self.bubble.dirty = false;
            self.bubble.last_edit = None;
            self.bubble.target_lang_manual = false;
            self.bubble.target_lang = self.settings.reading_language().into();
            self.bubble_height = 156.0;
        } else {
            self.bubble.dirty = true;
            self.bubble.last_edit = Some(Instant::now());
        }
    }

    pub fn paste_and_translate(&mut self) {
        let pasted = arboard::Clipboard::new()
            .ok()
            .and_then(|mut cb| cb.get_text().ok())
            .map(|s| s.trim().to_owned())
            .unwrap_or_default();
        if pasted.is_empty() {
            match selection::read_clipboard_image() {
                Ok(Some(image)) => self.start_ocr_from_image(image),
                Ok(None) => self.notify("剪贴板中没有可用的文本或图片内容。".into(), true),
                Err(err) => self.notify(err, true),
            }
            return;
        }
        self.bubble.focus_composer = true;
        let source = self.bubble.source_lang.clone();
        let target = if source == "auto" && !self.bubble.target_lang_manual {
            String::new()
        } else {
            self.bubble.target_lang.clone()
        };
        self.start_translation(pasted, source, target);
        self.wake.send();
    }

    pub fn translate_clipboard(&mut self) {
        let hidden = !matches!(self.mode, Mode::Bubble | Mode::Minimal);
        if hidden {
            self.suspend_settings();
            self.sync_system_theme();
            self.remember_foreground();
        }
        let pasted = arboard::Clipboard::new()
            .ok()
            .and_then(|mut clipboard| clipboard.get_text().ok())
            .map(|text| text.trim().to_owned())
            .unwrap_or_default();
        if !pasted.is_empty() {
            if hidden {
                self.open_with_text(pasted, self.settings.minimal_translation);
            } else {
                if self.mode == Mode::Minimal {
                    self.bubble.source_lang = "auto".into();
                    self.bubble.target_lang_manual = false;
                    self.bubble.target_lang = String::new();
                }
                self.paste_and_translate();
            }
            return;
        }
        match selection::read_clipboard_image() {
            Ok(Some(image)) => self.start_ocr_from_image(image),
            Ok(None) => {
                if hidden {
                    self.show_bubble(None);
                }
                self.notify("剪贴板中没有可用的文本或图片内容。".into(), true);
            }
            Err(err) => {
                if hidden {
                    self.show_bubble(None);
                }
                self.notify(err, true);
            }
        }
    }

    pub fn toggle_snip_capture_mode(&mut self) {
        if self.mode == Mode::Snip {
            self.snip.text_only = !self.snip.text_only;
        }
    }

    fn remember_foreground(&mut self) {
        let hwnd = platform::foreground_window();
        if hwnd != 0 && platform::window_process_id(hwnd) != std::process::id() {
            self.previous_foreground = hwnd;
        }
    }

    fn wake_callback(&self) -> std::sync::Arc<dyn Fn() + Send + Sync> {
        let ctx = self.wake.clone();
        std::sync::Arc::new(move || ctx.send())
    }

    fn next_capture_seq(&mut self) -> u64 {
        self.clear_snip_overlay();
        if self
            .selection_write_target
            .as_ref()
            .is_some_and(|pending| !pending.writing)
        {
            self.selection_write_target = None;
        }
        self.badge_capture = None;
        self.take_preview();
        if let Some(cancel) = self.selection_cancel.take() {
            cancel.cancel();
        }
        self.snip.pending_capture = None;
        self.snip.pending_repeat = None;
        self.snip.repeat_pending_result = false;
        self.capture_seq = self.capture_seq.wrapping_add(1);
        self.capture_seq
    }

    fn invalidate_capture(&mut self) {
        self.next_capture_seq();
        self.snip.busy = false;
        self.snip.anchor_in_place = false;
        self.bubble.recognizing = false;
        if self.minimal.recognizing {
            self.minimal.loading = false;
        }
        self.minimal.recognizing = false;
    }

    fn sync_system_theme(&mut self) {
        if self.settings.dark_mode.is_none() {
            let system_dark = platform::is_dark_mode();
            if system_dark != self.dark {
                self.dark = system_dark;
            }
        }
        let system_tray_dark = platform::is_system_dark_mode();
        if system_tray_dark != self.tray_dark {
            self.tray_dark = system_tray_dark;
            if let (Some(tray), Some(icon)) = (&self._tray, load_tray_icon(system_tray_dark)) {
                let _ = tray.set_icon(Some(icon));
            }
        }
    }

    pub fn event_sender(&self) -> std_mpsc::Sender<AppEvent> {
        self.event_tx.clone()
    }

    pub fn cancel_snip(&mut self) {
        self.next_capture_seq();
        let return_mode = self.snip.return_mode;
        self.snip.busy = false;
        self.snip.anchor_in_place = false;
        if return_mode == Mode::Bubble {
            let w = self.bubble_width();
            let max_h = self.max_bubble_height();
            self.window_position = position_bubble(w, self.bubble_height.clamp(110.0, max_h));
            self.set_mode(Mode::Bubble);
        } else {
            self.end_local_session();
            self.set_mode(Mode::Hidden);
        }
    }

    #[cfg(test)]
    pub fn start_ocr_from_snip(
        &mut self,
        crop: image::RgbaImage,
        anchor_logical: Point<f32>,
        monitor: &screen::MonitorInfo,
    ) {
        self.start_ocr_frame(
            crate::ocr::rgba_frame(crop),
            (monitor.x, monitor.y),
            anchor_logical,
            monitor,
        );
    }

    pub(crate) fn start_ocr_frame(
        &mut self,
        frame: Arc<gpui_kit::RenderImage>,
        origin: (i32, i32),
        anchor_logical: Point<f32>,
        monitor: &screen::MonitorInfo,
    ) {
        let use_minimal = self.snip.text_only || self.settings.screenshot_minimal();
        self.ocr_from_clipboard = false;
        self.ocr_prefer_minimal = Some(use_minimal);
        if !self.try_clear_bubble() {
            self.show_bubble(None);
            return;
        }
        self.notice = None;
        let seq = self.capture_seq;
        self.snip.busy = true;
        self.snip.anchor_in_place = true;
        self.snip.origin = origin;
        self.bubble.source_lang = "auto".into();

        if use_minimal {
            self.minimal_height = 108.0;
            self.minimal = MinimalState {
                loading: true,
                recognizing: true,
                ..Default::default()
            };
            let min_w = self.minimal_width();
            self.window_position = Some(position_in_monitor(
                monitor,
                anchor_logical.x,
                anchor_logical.y,
                min_w,
                self.minimal_height,
            ));
            self.set_mode(Mode::Minimal);
        } else {
            self.bubble.recognizing = true;
            self.bubble.show_services = false;
            self.bubble.focus_composer = false;
            self.bubble_height = 228.0;
            let bub_w = self.bubble_width();
            self.window_position = Some(position_in_monitor(
                monitor,
                anchor_logical.x,
                anchor_logical.y,
                bub_w,
                self.bubble_height,
            ));
            self.set_mode(Mode::Bubble);
        }

        let tx = self.event_sender();
        let wake_ctx = self.wake.clone();
        let ocr_lang = self.settings.ocr_language.clone();
        std::thread::spawn(move || {
            let _ = tx.send(snip::recognize(seq, frame, &ocr_lang));
            wake_ctx.send();
        });
    }

    pub fn start_ocr_from_image(&mut self, image: image::RgbaImage) {
        self.ocr_from_clipboard = true;
        self.ocr_prefer_minimal = None;
        let use_minimal = match self.mode {
            Mode::Minimal => true,
            Mode::Bubble => false,
            _ => self.settings.screenshot_minimal(),
        };
        if !self.try_clear_bubble() {
            self.show_bubble(None);
            return;
        }
        self.notice = None;
        self.snip.text_only = false;
        let seq = self.capture_seq;
        self.snip.busy = true;
        self.bubble.source_lang = "auto".into();
        if use_minimal {
            self.minimal_height = 108.0;
            self.minimal = MinimalState {
                loading: true,
                recognizing: true,
                ..Default::default()
            };
            if self.mode != Mode::Minimal {
                let min_w = self.minimal_width();
                self.window_position = position_bubble(min_w, self.minimal_height);
                self.set_mode(Mode::Minimal);
            }
        } else {
            self.bubble.recognizing = true;
            self.bubble.show_services = false;
            self.bubble.focus_composer = false;
            self.bubble_height = 228.0;
            if self.mode != Mode::Bubble {
                let bub_w = self.bubble_width();
                self.window_position = position_bubble(bub_w, self.bubble_height);
                self.set_mode(Mode::Bubble);
            }
        }
        let tx = self.event_sender();
        let wake_ctx = self.wake.clone();
        let ocr_lang = self.settings.ocr_language.clone();
        std::thread::spawn(move || {
            let _ = tx.send(AppEvent::Ocr {
                seq,
                result: crate::ocr::recognize(&crate::ocr::rgba_frame(image), &ocr_lang)
                    .map(|recognized| recognized.text),
            });
            wake_ctx.send();
        });
    }

    pub fn remember_last_snip(
        &mut self,
        monitor: &screen::MonitorInfo,
        crop: (u32, u32, u32, u32),
        anchor_logical: Point<f32>,
    ) {
        let region = LastSnipRegion {
            monitor_x: monitor.x,
            monitor_y: monitor.y,
            monitor_w: monitor.width,
            monitor_h: monitor.height,
            monitor_scale: monitor.scale,
            crop,
            anchor_logical: (anchor_logical.x, anchor_logical.y),
            text_only: self.snip.text_only,
        };
        if !self.local_only() {
            self.send_resident(UiToResident::RememberSnip(region.clone()));
        }
        self.last_snip_region = Some(region);
    }

    fn repeat_text_only(&self, region: &LastSnipRegion) -> bool {
        region.text_only
            || self.bubble.local_ocr
            || self.minimal.ocr_text.is_some()
            || (self.mode == Mode::Snip && self.snip.text_only)
    }

    pub(crate) fn repeat_snip_label(&self) -> Option<&'static str> {
        let region = self.last_snip_region.as_ref()?;
        Some(if self.repeat_text_only(region) {
            "上次区域提字"
        } else if self.local_only() {
            "上次区域查词"
        } else {
            "上次区域重译"
        })
    }

    pub fn repeat_last_snip(&mut self) {
        let Some(mut region) = self.last_snip_region.clone() else {
            self.notify("没有上次截图区域。".into(), true);
            return;
        };
        if self.update_state.blocks_work() || self.history_busy || self.history_exit_ready {
            self.notify("正在处理其他任务，请稍后再试。".into(), true);
            return;
        }
        let text_only = self.repeat_text_only(&region);
        let use_minimal = match self.mode {
            Mode::Bubble => false,
            Mode::Minimal => true,
            _ => text_only || self.settings.screenshot_minimal(),
        };
        if !self.try_clear_bubble() {
            return;
        }
        region.text_only = text_only;
        self.last_snip_region = Some(region.clone());
        if !self.local_only() {
            self.send_resident(UiToResident::RememberSnip(region.clone()));
        }
        self.ocr_from_clipboard = false;
        self.ocr_prefer_minimal = Some(use_minimal);
        self.snip.text_only = text_only;
        let was_visible = self.mode != Mode::Hidden;
        if was_visible {
            self.suppress_focus_restore_once = true;
            self.hide_for_snip();
        }
        let seq = self.next_capture_seq();
        self.snip.busy = true;
        self.snip.pending_repeat = Some((seq, region, was_visible));
        self.wake.send();
    }

    fn bootstrap_release_notes(&mut self, existed: bool, hidden: bool, start_settings: bool) {
        let current = crate::updater::current_version();
        let pending = crate::updater::take_pending_whats_new(current)
            .ok()
            .flatten();
        let start_settings =
            start_settings || pending.as_ref().is_some_and(|item| item.open_in_settings);
        let updated_from = updated_from_arg().or_else(|| {
            pending
                .as_ref()
                .map(|item| item.from_version.trim().to_owned())
                .filter(|v| !v.is_empty())
        });
        let decision = release_startup(
            existed,
            updated_from.as_deref(),
            &self.settings.update.last_seen_version,
            current,
            hidden,
            start_settings,
        );
        match decision {
            ReleaseStartup::FreshInstall => self.mark_release_seen(false),
            ReleaseStartup::Current => {}
            ReleaseStartup::ShowNotes | ReleaseStartup::DeferNotes => {
                let from = release_from_version(
                    updated_from.as_deref(),
                    &self.settings.update.last_seen_version,
                    current,
                );
                let mut notes = crate::ui::whats_new::changelog_since(from.as_deref(), current);
                if crate::ui::whats_new::changelog_for_version(current).is_none()
                    && let Some(item) = pending.as_ref()
                    && !item.notes.trim().is_empty()
                {
                    notes = item.notes.trim().to_owned();
                }
                let return_mode = if start_settings {
                    Mode::Settings
                } else if hidden {
                    Mode::Hidden
                } else {
                    Mode::Bubble
                };
                let show_dialog = decision == ReleaseStartup::ShowNotes;
                self.whats_new = Some(WhatsNewState {
                    from_version: from,
                    version: current.trim_start_matches(['v', 'V']).to_owned(),
                    notes,
                    return_mode,
                    deferred_banner: decision == ReleaseStartup::DeferNotes,
                    show_dialog,
                });
                if show_dialog {
                    self.bubble.focus_composer = false;
                    self.open_settings_about();
                }
            }
        }
    }

    pub fn open_whats_new(&mut self) {
        let current = crate::updater::current_version();
        let version = current.trim_start_matches(['v', 'V']).to_owned();
        let (from, notes) = match self.whats_new.clone() {
            Some(state) if same_version(&state.version, current) => {
                (state.from_version, state.notes)
            }
            _ => {
                let from =
                    release_from_version(None, &self.settings.update.last_seen_version, current);
                let notes = crate::ui::whats_new::changelog_since(from.as_deref(), current);
                (from, notes)
            }
        };
        let return_mode = match self.mode {
            Mode::WhatsNew => self
                .whats_new
                .as_ref()
                .map(|state| state.return_mode)
                .unwrap_or(Mode::Bubble),
            Mode::Hidden | Mode::Badge | Mode::Snip => Mode::Bubble,
            other => other,
        };
        self.whats_new = Some(WhatsNewState {
            from_version: from,
            version,
            notes,
            return_mode,
            deferred_banner: false,
            show_dialog: true,
        });
        self.open_settings_about();
    }

    pub fn dismiss_whats_new(&mut self) {
        if self.mode == Mode::Settings
            && self
                .whats_new
                .as_ref()
                .is_some_and(|state| state.show_dialog)
        {
            self.mark_release_seen(true);
            self.whats_new = None;
            return;
        }
        self.mark_release_seen(true);
        let return_mode = self
            .whats_new
            .take()
            .map(|state| state.return_mode)
            .unwrap_or(Mode::Bubble);
        match return_mode {
            Mode::Hidden => self.request_hide(),
            Mode::Snip | Mode::Badge | Mode::WhatsNew => self.show_bubble(None),
            Mode::Bubble => {
                self.bubble.focus_composer = true;
                self.set_mode(Mode::Bubble);
            }
            other => self.set_mode(other),
        }
    }

    pub fn last_external_app_name(&self) -> Option<String> {
        (self.previous_foreground != 0)
            .then(|| platform::process_executable_name(self.previous_foreground))
            .flatten()
    }

    pub fn start_whats_new(&mut self) {
        let dialog_return = self
            .whats_new
            .as_ref()
            .filter(|state| state.show_dialog)
            .map(|state| state.return_mode);
        if self.mode == Mode::Settings && dialog_return.is_some() {
            self.mark_release_seen(true);
            self.whats_new = None;
            if self
                .settings_ui
                .as_ref()
                .is_none_or(|ui| !ui.has_unsaved_changes())
            {
                self.settings_ui = None;
                self.show_bubble(None);
            }
            return;
        }
        self.dismiss_whats_new();
    }

    pub fn dismiss_whats_new_banner(&mut self) {
        self.mark_release_seen(false);
        if let Some(state) = &mut self.whats_new {
            state.deferred_banner = false;
        }
    }

    fn mark_release_seen(&mut self, notify_on_error: bool) {
        let current = crate::updater::current_version().to_owned();
        if same_version(&self.settings.update.last_seen_version, &current) {
            return;
        }
        let mut next = self.settings.clone();
        next.update.last_seen_version = current.clone();
        if let Err(error) = config::save(&next) {
            if notify_on_error {
                self.notify(error, true);
            } else {
                diagnostics::warn(
                    diagnostics::Category::System,
                    "release_seen_save_failed",
                    serde_json::json!({ "reason": error }),
                );
            }
            return;
        }
        self.settings = next;
        self.send_resident(UiToResident::ConfigChanged);
        if let Some(ui) = &mut self.settings_ui {
            ui.draft.update.last_seen_version.clone_from(&current);
            ui.original_draft.update.last_seen_version = current;
        }
    }

    pub(crate) fn minimal_source_copy_id(&self) -> Option<&'static str> {
        if self.mode == Mode::Minimal && self.minimal.ocr_text.is_some() {
            return Some("ocr-copy");
        }
        (self.has_minimal_source()
            && (self.local_only() || self.bubble.from_ocr)
            && self.primary_card().is_none())
        .then_some("minimal-source-copy")
    }

    pub(crate) fn copy_minimal_source(&mut self) -> bool {
        let Some(button) = self.minimal_source_copy_id() else {
            return false;
        };
        let text = self
            .minimal
            .ocr_text
            .as_ref()
            .unwrap_or(&self.bubble.source)
            .clone();
        self.copy_text(&text, Some(button))
    }

    pub fn translate_ocr_text(&mut self) {
        if let Some(text) = self.minimal.ocr_text.clone() {
            self.start_translation(text, "auto".into(), String::new());
        }
    }

    pub(crate) fn set_mode(&mut self, mode: Mode) {
        if !matches!(mode, Mode::Bubble | Mode::Minimal) {
            self.clear_snip_overlay();
        }
        if mode == Mode::Settings {
            self.ensure_history_loaded();
        }
        self.bubble.composing = false;
        if self.mode != mode {
            self.bubble.cleared_input = None;
            if self.mode == Mode::Badge {
                self.badge = None;
            }
            self.clear_copy_feedback();
            if self.mode == Mode::Snip {
                self.snip.screenshot = None;
                self.snip.start = None;
                self.snip.current = None;
            }
            self.last_focused = false;
        }
        self.mode = mode;
        if mode == Mode::Hidden {
            self.send_resident(UiToResident::HideToResident);
        }
        self.bubble_resizing = false;
        self.window_revision = self.window_revision.wrapping_add(1);
        if let Some(trigger) = &self.trigger_handle {
            trigger.set_badge_visible(mode == Mode::Badge);
            trigger.update_config(self.trigger_config());
        }
        self.wake.send();
    }

    /// Hide the panel for a screenshot without installing a staged update or
    /// dropping the temporary translation style.
    fn place_near_last_snip(&self, width: f32, height: f32) -> Option<(i32, i32)> {
        let region = self.last_snip_region.as_ref()?;
        let monitor = screen::monitor_at_point(
            region.monitor_x.saturating_add(region.monitor_w as i32 / 2),
            region.monitor_y.saturating_add(region.monitor_h as i32 / 2),
        )?;
        Some(position_in_monitor(
            &monitor,
            region.anchor_logical.0,
            region.anchor_logical.1,
            width,
            height,
        ))
    }

    pub(crate) fn hide_for_snip(&mut self) {
        if self.mode == Mode::Hidden {
            return;
        }
        audio::stop(None);
        self.restore_focus = false;
        self.suppress_focus_restore_once = false;
        self.set_mode(Mode::Hidden);
    }

    pub(crate) fn request_hide(&mut self) {
        if let Some(reason) = self.panel_blocker {
            self.notify(reason.into(), true);
            return;
        }
        self.invalidate_capture();
        if self.mode == Mode::Hidden {
            return;
        }
        audio::stop(None);
        self.restore_focus = self.mode != Mode::Badge && !self.suppress_focus_restore_once;
        self.suppress_focus_restore_once = false;
        self.bubble.llm_profile_override = None;
        if self.local_only() && matches!(self.mode, Mode::Bubble | Mode::Minimal) {
            self.end_local_session();
            return;
        }
        self.set_mode(Mode::Hidden);
    }

    pub fn show_bubble(&mut self, text: Option<String>) {
        self.suspend_settings();
        self.sync_system_theme();
        self.remember_foreground();
        self.invalidate_capture();
        self.bubble.pinned = false;
        self.bubble.show_services = false;
        self.bubble.show_history = false;
        self.bubble.recognizing = false;
        self.bubble.active_scene = None;
        self.bubble.focus_composer = true;
        if let Some(text) = text {
            if !self.abort_translations() {
                return;
            }
            self.bubble.detected.clear();
            self.bubble.source_mixed = false;
            self.bubble.auto_rerouted = false;
            self.bubble.lexical = None;
            self.minimal = MinimalState::default();
            self.bubble.source = text;
            self.bubble.local_ocr = false;
            self.bubble.from_ocr = false;
            self.bubble.naming_requested = false;
            self.bubble.cards.clear();
            self.bubble_height = 156.0;
            if self.bubble.source.trim().is_empty() {
                self.bubble.dirty = false;
                self.bubble.last_edit = None;
                self.bubble.target_lang_manual = false;
            } else {
                self.bubble.dirty = true;
                self.bubble.last_edit = Some(Instant::now());
            }
        } else if self.bubble.cards.is_empty() && self.bubble.source.trim().is_empty() {
            self.bubble_height = 156.0;
        }
        let w = self.bubble_width();
        let max_h = self.max_bubble_height();
        self.window_position = position_bubble(w, self.bubble_height.clamp(110.0, max_h));
        self.set_mode(Mode::Bubble);
    }

    pub fn expand_minimal_to_bubble(&mut self) {
        if self.replacement_writing() {
            return;
        }
        if self.replacement.is_some() {
            self.invalidate_capture();
        }
        if let Some(run) = &mut self.active_run {
            run.request.translation_only = false;
            run.request.polish = false;
        }
        self.dispatch_deferred_services();
        if let Some(text) = self.minimal.ocr_text.take() {
            self.bubble.source = text;
            self.bubble.local_ocr = true;
            self.bubble.from_ocr = true;
        }
        self.bubble.pinned = self.minimal.pinned;
        self.bubble.recognizing = self.minimal.recognizing;
        if self.bubble.lexical.is_none() && self.minimal.dictionary.is_some() {
            self.bubble.lexical = self.minimal.dictionary.clone();
        }
        self.bubble.show_services = false;
        self.bubble.show_history = false;
        self.bubble.focus_composer = true;
        let max_h = self.max_bubble_height();
        self.bubble_height = if self.bubble.cards.is_empty() {
            156.0
        } else {
            340.0_f32.min(max_h)
        };
        let w = self.bubble_width();
        if let Some((info, origin)) = current_window_logical_origin() {
            self.window_position = Some(position_in_monitor(
                &info,
                origin.x,
                origin.y,
                w,
                self.bubble_height,
            ));
        } else {
            self.window_position = position_bubble(w, self.bubble_height);
        }
        self.set_mode(Mode::Bubble);
    }

    pub fn collapse_bubble_to_minimal(&mut self) {
        // A local preview still needs the full panel's scheduled submission.
        if self.bubble.dirty {
            return;
        }
        let dict_from_cards = self
            .bubble
            .cards
            .iter()
            .find_map(|c| c.dictionary.clone())
            .or_else(|| self.bubble.lexical.clone());
        let mut min_state = MinimalState {
            service: self.minimal.service,
            pinned: self.bubble.pinned,
            recognizing: self.bubble.recognizing,
            dictionary: dict_from_cards,
            ..Default::default()
        };
        min_state.select_result(&self.bubble.cards);
        self.minimal_height = 112.0;
        self.minimal = min_state;
        let min_w = self.minimal_width();
        if let Some((info, origin)) = current_window_logical_origin() {
            self.window_position = Some(position_in_monitor(
                &info,
                origin.x,
                origin.y,
                min_w,
                self.minimal_height,
            ));
        } else {
            self.window_position = position_bubble(min_w, self.minimal_height);
        }
        self.set_mode(Mode::Minimal);
    }

    pub fn open_with_text(&mut self, text: String, minimal: bool) {
        let trimmed = text.trim().to_owned();
        if trimmed.is_empty() || !self.begin_translation() {
            return;
        }
        self.suspend_settings();
        self.sync_system_theme();
        self.remember_foreground();
        self.refresh_active_scene();
        self.bubble.use_original = false;
        self.bubble.from_ocr = false;
        self.bubble.naming_requested = false;
        let in_place = std::mem::take(&mut self.snip.anchor_in_place);
        self.bubble.recognizing = false;
        self.minimal.recognizing = false;
        self.bubble.source_lang = "auto".into();
        self.bubble.target_lang_manual = false;

        if minimal {
            self.minimal = MinimalState {
                loading: true,
                pinned: if in_place { self.minimal.pinned } else { false },
                ..Default::default()
            };
            if !in_place || self.mode != Mode::Minimal {
                self.minimal_height = 108.0;
                let min_w = self.minimal_width();
                self.window_position = position_bubble(min_w, self.minimal_height);
                self.set_mode(Mode::Minimal);
            }
        } else {
            self.bubble.source = trimmed.clone();
            self.bubble.target_lang = self.settings.reading_language().into();
            self.bubble.focus_composer = true;
            if !in_place || self.mode != Mode::Bubble {
                self.bubble_height = 280.0_f32.min(self.max_bubble_height());
                let bub_w = self.bubble_width();
                self.window_position = position_bubble(bub_w, self.bubble_height);
                self.set_mode(Mode::Bubble);
            }
        }
        if self.replacement_polishing() {
            self.bubble.source.clone_from(&trimmed);
            self.bubble.detected.clear();
            self.bubble.target_lang = self.settings.reading_language().into();
            self.bubble.target_lang_manual = true;
            self.translate_text(
                trimmed,
                "auto".into(),
                self.polish_language(),
                TranslationIntent::Submit,
                true,
                true,
            );
        } else {
            self.start_translation(trimmed, "auto".into(), String::new());
        }
    }

    pub fn follow_selected_text(&mut self, text: String, source_hwnd: isize) {
        let trimmed = text.trim().to_owned();
        if trimmed.is_empty() || !self.can_follow_selection() {
            return;
        }
        if source_hwnd != 0
            && (platform::foreground_window() != source_hwnd
                || !trigger::window_allowed(&self.trigger_config(), source_hwnd)
                || platform::window_integrity_relation(source_hwnd)
                    == platform::IntegrityRelation::ElevatedTarget)
        {
            return;
        }
        let existing_results_are_clean = self.bubble.cards.iter().any(CardState::complete)
            && self
                .bubble
                .cards
                .iter()
                .all(|card| card.complete() || card.is_suppressed());
        let pending = self
            .active_run
            .as_ref()
            .is_some_and(|run| run.source == trimmed)
            && self.bubble.cards.iter().any(|card| !card.is_terminal());
        if trimmed == self.bubble.source.trim()
            && (source_hwnd == 0 || source_hwnd == self.previous_foreground)
            && (pending || existing_results_are_clean)
        {
            return;
        }
        if !self.prepare_translation_change() {
            return;
        }
        if source_hwnd != 0 && platform::window_process_id(source_hwnd) != std::process::id() {
            self.previous_foreground = source_hwnd;
        }
        self.sync_system_theme();
        self.refresh_active_scene();
        self.bubble.recognizing = false;
        self.minimal.recognizing = false;
        self.bubble.source_lang = "auto".into();
        self.bubble.target_lang_manual = false;
        self.bubble.source.clone_from(&trimmed);
        self.bubble.from_ocr = false;
        self.bubble.naming_requested = false;
        if self.mode == Mode::Minimal {
            self.minimal.pinned = true;
            self.minimal.loading = true;
            self.minimal.recognizing = false;
            self.minimal.error = None;
            self.minimal.ocr_text = None;
        } else {
            self.bubble.target_lang = self.settings.reading_language().into();
        }
        self.start_translation(trimmed, "auto".into(), String::new());
        self.wake.send();
    }

    pub fn start_translation(
        &mut self,
        raw_text: String,
        source_lang: String,
        target_lang: String,
    ) {
        self.translate_text(
            raw_text,
            source_lang,
            target_lang,
            TranslationIntent::Submit,
            false,
            self.replacing(),
        );
    }

    fn begin_translation(&mut self) -> bool {
        if !self.translation_change_allowed() {
            return false;
        }
        if let Err(error) = self.enqueue_history() {
            self.notify(error, true);
            return false;
        }
        true
    }

    fn source_settings(&self, polish: bool) -> std::borrow::Cow<'_, Settings> {
        let mut settings = std::borrow::Cow::Borrowed(&self.settings);
        if !polish
            && self.settings.app_scene_presets
            && let Some(scene) = &self.bubble.active_scene
        {
            if let Some(strip_code_comments) = scene.strip_code_comments {
                settings.to_mut().identifier.strip_code_comments = strip_code_comments;
            }
            if let Some(flatten_newlines) = scene.flatten_newlines {
                settings.to_mut().identifier.flatten_newlines = flatten_newlines;
            }
        }
        settings
    }

    fn prepare_source_with_scene(
        &self,
        raw_text: &str,
        polish: bool,
    ) -> Result<String, TranslateError> {
        if self.bubble.use_original {
            translate::validate_input(raw_text)?;
            return Ok(raw_text.to_owned());
        }
        translate::prepare_source(raw_text, &self.source_settings(polish))
    }

    pub(crate) fn processed_source(&self) -> Option<&str> {
        if self.bubble.dirty || self.bubble.local_ocr {
            return None;
        }
        let prepared = if self.local_only() {
            self.bubble.local_prepared.as_deref()?
        } else {
            let run = self.active_run.as_ref()?;
            if run.source != self.bubble.source {
                return None;
            }
            &run.request.text
        };
        (prepared != self.bubble.source).then_some(prepared)
    }

    pub(crate) fn use_original_for_query(&mut self) {
        if self.processed_source().is_none() || self.replacement_writing() {
            return;
        }
        if let Err(error) = translate::validate_input(&self.bubble.source) {
            self.notify(error.user_message(), true);
            return;
        }
        if !self.begin_translation() {
            return;
        }
        let polish = self.replacement_polishing()
            || self
                .active_run
                .as_ref()
                .is_some_and(|run| run.request.polish);
        self.bubble.use_original = true;
        self.resubmit_translation(polish, TranslationIntent::Submit);
    }

    fn refinement_source(&self) -> Result<String, TranslateError> {
        if let Some(run) = &self.active_run
            && run.source == self.bubble.source
        {
            return Ok(run.request.text.clone());
        }
        self.prepare_source_with_scene(&self.bubble.source, self.replacement_polishing())
    }

    pub fn translate_in_place(&mut self, text: String) {
        let trimmed = text.trim().to_owned();
        if trimmed.is_empty() || !self.prepare_translation_change() {
            return;
        }
        self.bubble.recognizing = false;
        self.minimal.recognizing = false;
        self.bubble.source_lang = "auto".into();
        self.bubble.target_lang_manual = false;
        self.start_translation(trimmed, "auto".into(), String::new());
    }

    fn translate_text(
        &mut self,
        raw_text: String,
        source_lang: String,
        target_lang: String,
        intent: TranslationIntent,
        polish: bool,
        replacing: bool,
    ) {
        let preview = intent == TranslationIntent::LocalPreview;
        let force = intent == TranslationIntent::Refresh;
        let explicit_target = intent == TranslationIntent::Reroute;
        let previous_source = self.bubble.source.clone();
        let previous_detected = self.bubble.detected.clone();
        let preserve_polish_detection =
            polish && previous_source == raw_text && !previous_detected.is_empty();
        if !self.begin_translation() {
            return;
        }
        if !preview {
            // A replacement preview starts before its marker is finalized; keep it
            // across capture invalidation so cached reroutes stay translation-only.
            let replacement = if replacing { self.take_preview() } else { None };
            self.invalidate_capture();
            if let Some(replacement) = replacement {
                self.replacement = Some(replacement);
            }
            self.bubble.local_ocr = false;
            audio::stop(Some(&self.wake));
        }
        let minimal = self.mode == Mode::Minimal;
        let committing_preview = self.bubble.dirty
            && intent == TranslationIntent::Submit
            && self
                .active_run
                .as_ref()
                .is_some_and(|run| run.source == raw_text);
        let mut selected = self.minimal.service.filter(|_| committing_preview);
        self.bubble.cleared_input = None;
        self.bubble.show_processed = false;
        if previous_source != raw_text {
            self.bubble.use_original = false;
        }
        self.bubble.source.clone_from(&raw_text);
        self.bubble.source_lang.clone_from(&source_lang);
        self.bubble.auto_rerouted = explicit_target;
        self.minimal = MinimalState {
            pinned: self.minimal.pinned,
            ..Default::default()
        };
        let prepared = match self.prepare_source_with_scene(&raw_text, polish) {
            Ok(prepared) => prepared,
            Err(err) => {
                self.reject_translation(err.user_message());
                return;
            }
        };
        let source_mixed = langdetect::is_mixed_language(&prepared);
        let detected = langdetect::detect(&prepared);
        let display_detected = if source_mixed || detected == "latin" || detected == "unknown" {
            String::new()
        } else {
            languages::canonical(&detected).to_string()
        };
        let direction = if source_lang == "auto" {
            &detected
        } else {
            &source_lang
        };
        let scene_target = (!explicit_target && !self.bubble.target_lang_manual)
            .then(|| {
                self.settings
                    .app_scene_presets
                    .then_some(self.bubble.active_scene.as_ref())
                    .flatten()
                    .and_then(|scene| scene.target_language.as_deref())
            })
            .flatten()
            .filter(|target| {
                !languages::same_language(direction, target)
                    && !self
                        .settings
                        .language_pair
                        .as_ref()
                        .is_some_and(|pair| languages::same_language(direction, &pair.native))
            });
        let effective_requested = if explicit_target {
            target_lang.as_str()
        } else if let Some(scene_target) = scene_target {
            scene_target
        } else if !self.bubble.target_lang_manual
            && (source_lang == "auto" || self.settings.language_pair.is_some())
        {
            ""
        } else {
            target_lang.as_str()
        };
        let resolved_target = self
            .settings
            .translation_target(direction, effective_requested);
        let scene_target_changed = scene_target.is_some()
            && resolved_target != self.settings.translation_target(direction, "");
        let scene_source_changed = !self.bubble.use_original
            && !polish
            && self.settings.app_scene_presets
            && self.bubble.active_scene.as_ref().is_some_and(|scene| {
                scene
                    .strip_code_comments
                    .is_some_and(|value| value != self.settings.identifier.strip_code_comments)
                    || scene
                        .flatten_newlines
                        .is_some_and(|value| value != self.settings.identifier.flatten_newlines)
            })
            && translate::prepare_source(&raw_text, &self.settings)
                .is_ok_and(|original| original != prepared);
        if self.local_only() {
            self.lookup_local(prepared, resolved_target, display_detected, source_mixed);
            return;
        }
        self.ensure_history_loaded();
        if !preview {
            diagnostics::info(
                diagnostics::Category::Translate,
                "translation_started",
                serde_json::json!({
                    "source": diagnostics::text_summary(&prepared),
                    "source_mixed": source_mixed,
                    "local_detected": detected,
                    "source_lang": source_lang,
                    "target_lang": resolved_target,
                    "manual_target": self.bubble.target_lang_manual,
                    "minimal": minimal,
                    "rerouted": explicit_target,
                }),
            );
        }
        let req = Request {
            text: prepared,
            source_lang,
            target_lang: resolved_target.clone(),
            translation_only: minimal && replacing,
            polish,
        };

        let mut cards: Vec<_> = self
            .settings
            .services
            .active()
            .map(CardState::new)
            .collect();
        if cards.is_empty() {
            self.reject_translation("请先在设置中启用至少一个翻译服务。".into());
            return;
        }
        let Some(runtime) = self.ensure_runtime() else {
            self.reject_translation("异步运行时初始化失败，无法翻译。".into());
            return;
        };
        if self.settings.history_enabled {
            self.ensure_translation_cache_loaded();
        }
        let mut run_settings = self.settings.clone();
        run_settings.llm_profile = self.active_llm_profile().to_owned();
        let snapshot_settings = run_settings.clone();
        let run_id = self.next_run_id;
        self.next_run_id += 1;
        let mut cached = Vec::new();
        let mut deferred_services = Vec::new();
        let mut online_cache_hit = false;
        let mut dispatched_online = 0usize;
        let mut online_misses = Vec::new();
        let mut hedge = None;
        let previous_hedge = self.active_run.as_ref().and_then(|run| run.hedge.as_ref());
        let mut previous = std::mem::take(&mut self.translation_handles);
        if let Some(handle) = self.lexical_handle.take() {
            handle.abort();
        }
        run_settings.services.enabled.clear();
        cards.retain_mut(|card| {
            let service = card.service;
            let key = QueryKey::new(&req, service, &run_settings);
            if !force
                && replacing
                && let Some((restored, was_selected)) = self
                    .replacement
                    .as_mut()
                    .and_then(|preview| preview.restore_variant(key, run_id))
            {
                if was_selected {
                    selected = Some(service);
                }
                *card = restored;
                online_cache_hit = true;
                dispatched_online += 1;
                return true;
            }
            // Keep the event id of matching work, including a completed offline preview.
            if !force
                && previous_hedge.is_none_or(|pair| pair.other(service).is_none())
                && let Some(old) = self
                    .bubble
                    .cards
                    .iter_mut()
                    .find(|c| c.service == service && c.query == Some(key))
            {
                if committing_preview && old.is_terminal() {
                    std::mem::swap(old, card);
                    self.history_dirty |= card.complete() && self.settings.history_enabled;
                    if service != Service::Dictionary {
                        dispatched_online += 1;
                    }
                    return true;
                }
                if !old.is_terminal()
                    && let Some(handle) = previous.remove(&service)
                {
                    std::mem::swap(old, card);
                    self.translation_handles.insert(service, handle);
                    if service != Service::Dictionary {
                        dispatched_online += 1;
                    }
                    return true;
                }
            }
            card.run_id = run_id;
            card.glossary_matches = service.glossary_matches(&req.text, &run_settings.glossary);
            card.streaming = true;
            card.started_at = Some(Instant::now());
            if force {
                self.translation_cache.remove(key);
            } else if self.settings.history_enabled
                && let Some(result) = self.translation_cache.get(key)
            {
                if service != Service::Dictionary {
                    online_cache_hit = true;
                    dispatched_online += 1;
                }
                cached.push(RunEvent::Done {
                    run_id,
                    service,
                    result: Box::new(result),
                });
                return true;
            }
            if polish && !service.supports_polish() {
                return false;
            }
            if preview
                && (service != Service::Dictionary
                    || !(translate::dictionary::allows_english_lookup(&req)
                        || translate::dictionary::is_short_cjk_word_query(&req.text)))
            {
                return false;
            }
            let cascade = minimal && !preview && service != Service::Dictionary;
            if cascade {
                online_misses.push(service);
                return false;
            }
            card.query = Some(key);
            run_settings.services.enabled.push(service.name());
            true
        });
        if minimal && !preview {
            if online_cache_hit {
                deferred_services.extend(online_misses);
            } else if dispatched_online == 0
                && let Some((first, rest)) = online_misses
                    .split_first()
                    .map(|(first, rest)| (*first, rest.to_vec()))
            {
                let mut card = CardState::new(first);
                card.run_id = run_id;
                card.glossary_matches = first.glossary_matches(&req.text, &run_settings.glossary);
                card.streaming = true;
                card.started_at = Some(Instant::now());
                card.query = Some(QueryKey::new(&req, first, &run_settings));
                let insert_at = cards
                    .iter()
                    .position(|existing| {
                        service_rank(&self.settings, existing.service)
                            > service_rank(&self.settings, first)
                    })
                    .unwrap_or(cards.len());
                cards.insert(insert_at, card);
                run_settings.services.enabled.push(first.name());
                if minimal
                    && !preview
                    && !req.translation_only
                    && !req.polish
                    && !self.replacing()
                    && self.settings.hedged_minimal_enabled
                {
                    hedge = rest
                        .iter()
                        .copied()
                        .find(|service| {
                            providers::hedge_backup_ready(
                                *service,
                                &self.settings,
                                &self.credentials,
                            )
                        })
                        .map(|backup| ActiveHedge {
                            primary: first,
                            backup,
                            control: translate::HedgeControl::new(),
                        });
                }
                // The hedge backup is driven by the primary's supervisor on demand;
                // never leave it in the normal failure cascade or it would be started
                // a second time after the primary already won.
                deferred_services.extend(
                    rest.into_iter().filter(|service| {
                        hedge.as_ref().is_none_or(|pair| *service != pair.backup)
                    }),
                );
            } else {
                deferred_services.extend(online_misses);
            }
        }
        for (_, handle) in previous {
            handle.abort();
        }
        self.bubble.target_lang = resolved_target.clone();
        self.bubble.detected = if preserve_polish_detection {
            previous_detected
        } else {
            display_detected
        };
        self.bubble.source_mixed = source_mixed;
        self.bubble.cards = cards;
        self.bubble.lexical = self.bubble.cards.iter().find_map(|c| c.dictionary.clone());
        self.minimal.dictionary = self.bubble.lexical.clone();
        self.bubble.dirty = preview;
        if !preview {
            self.bubble.last_edit = None;
        }
        self.bubble.recognizing = false;

        let history_removed = committing_preview
            && self.active_run.as_ref().is_some_and(|run| {
                run.history_removed
                    && run.source_lang == req.source_lang
                    && run.target_lang == resolved_target
            });
        let dispatch_hedge = hedge
            .as_ref()
            .map(|pair| (pair.backup, pair.control.clone()));
        self.active_run = Some(TranslationRun {
            id: run_id,
            history_removed,
            source: raw_text.clone(),
            source_lang: req.source_lang.clone(),
            target_lang: resolved_target.clone(),
            deferred_services,
            request: req.clone(),
            scene_target_changed,
            scene_source_changed,
            settings: snapshot_settings,
            hedge,
        });
        if !run_settings.services.enabled.is_empty() {
            let _guard = runtime.enter();
            let handles = translate::run(
                run_id,
                req,
                run_settings,
                self.credentials.clone(),
                self.run_tx.clone(),
                self.wake_callback(),
                dispatch_hedge,
            );
            self.translation_handles.extend(handles);
        }

        // Concurrent non-blocking lexical POS & word-form enrichment for single words
        // (supports both English -> Chinese and short Chinese -> English in Bubble & Minimal).
        if !preview
            && !self.settings.service_enabled("dictionary")
            && !polish
            && ((translate::dictionary::is_english_word_query(&raw_text)
                && languages::canonical(&resolved_target) == languages::ZH_HANS)
                || (translate::dictionary::is_short_cjk_word_query(&raw_text)
                    && resolved_target == "en"))
        {
            self.start_lexical_lookup(run_id, None, raw_text);
        }
        for event in cached {
            self.apply_run_event(event);
        }
        self.minimal.service = selected;
        self.finish_run_events();
    }

    fn start_lexical_lookup(&mut self, run_id: u64, card: Option<Service>, word: String) {
        let Some(runtime) = self.ensure_runtime() else {
            return;
        };
        let tx = self.event_tx.clone();
        let wake = self.wake.clone();
        let handle = runtime.spawn(async move {
            let result = translate::dictionary::in_background(move || {
                if translate::dictionary::is_english_word_query(&word) {
                    match translate::dictionary::lookup(&word) {
                        Ok(entry) => Ok(Some(entry)),
                        Err(TranslateError::Skip) => Ok(None),
                        Err(error) => Err(error),
                    }
                } else {
                    translate::dictionary::lookup_cjk_pos(&word)
                }
            })
            .await
            .and_then(|result| result.map_err(|error| error.user_message()));
            let _ = tx.send(AppEvent::Lexical {
                run_id,
                card,
                result,
            });
            wake.send();
        });
        if let Some(service) = card {
            self.translation_handles.insert(service, handle);
        } else {
            self.lexical_handle = Some(handle);
        }
    }

    pub fn request_bilingual_segment(
        &mut self,
        key: &translate::bilingual::DocKey,
        segment: &translate::bilingual::BilingualSegment,
        operation: translate::bilingual::SegmentOperation,
    ) -> Option<tokio::sync::oneshot::Receiver<Result<String, String>>> {
        if !self.permit_network() {
            return None;
        }
        let runtime = match self.ensure_runtime() {
            Some(runtime) => runtime,
            None => {
                self.notify("异步运行时未初始化，无法处理该段。".into(), true);
                return None;
            }
        };
        let mut settings = self.source_settings(false).into_owned();
        settings.llm_profile = self.active_llm_profile().to_owned();
        let credentials = self.credentials.clone();
        let key = key.clone();
        let segment = segment.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.track_request(runtime.spawn(async move {
            let result = translate::bilingual::run_segment_operation(
                &settings,
                &credentials,
                &key,
                &segment,
                operation,
            )
            .await;
            let _ = tx.send(result);
        }));
        Some(rx)
    }

    pub fn refine_card(&mut self, service: Service, instruction: String) {
        if !self.permit_network() {
            return;
        }
        let instruction = instruction.trim();
        if instruction.is_empty()
            || !service.supports_polish()
            || self.replacing()
            || self.bubble.dirty
        {
            return;
        }
        let Some(card) = self
            .bubble
            .cards
            .iter()
            .find(|card| card.service == service && card.complete())
        else {
            return;
        };
        let source = match self.refinement_source() {
            Ok(source) => source,
            Err(error) => {
                self.notify(error.user_message(), true);
                return;
            }
        };
        let source_lang = if self.bubble.source_lang == "auto" && !self.bubble.detected.is_empty() {
            &self.bubble.detected
        } else {
            &self.bubble.source_lang
        };
        let request = translate::RefineRequest {
            source,
            current_translation: card.text.clone(),
            source_lang: source_lang.clone(),
            target_lang: self.bubble.target_lang.clone(),
            instruction: instruction.to_owned(),
        };
        self.start_refinement(service, request);
    }

    fn start_refinement(&mut self, service: Service, request: translate::RefineRequest) {
        if !self.translation_change_allowed() {
            return;
        }
        if !self
            .settings
            .services
            .active()
            .any(|active| active == service)
        {
            self.notify("原翻译服务已停用或移除，请重新选择服务。".into(), true);
            return;
        }
        let Some(runtime) = self
            .ensure_runtime()
            .or_else(|| tokio::runtime::Handle::try_current().ok())
        else {
            self.notify("异步运行时初始化失败，无法微调。".into(), true);
            return;
        };
        if let Err(error) = self.enqueue_history() {
            self.notify(error, true);
            return;
        }
        let Some(card) = self
            .bubble
            .cards
            .iter_mut()
            .find(|card| card.service == service)
        else {
            return;
        };
        let run_id = self.next_run_id;
        let wake = self.wake.clone();
        let _guard = runtime.enter();
        let Some(handle) = translate::run_refine(
            run_id,
            service,
            request.clone(),
            self.settings.clone(),
            self.credentials.clone(),
            self.run_tx.clone(),
            move || wake.send(),
        ) else {
            self.notify("无法开始微调，请检查译文和指令。".into(), true);
            return;
        };
        self.next_run_id += 1;
        if let Some(previous) = self.translation_handles.insert(service, handle) {
            previous.abort();
        }
        *card = CardState::new(service);
        card.glossary_matches = service.prompt_matches(&request.source, &self.settings.glossary);
        card.refinement = Some(request);
        card.run_id = run_id;
        card.streaming = true;
        card.started_at = Some(Instant::now());
        self.minimal.select_result(&self.bubble.cards);
    }

    pub fn retry_card(&mut self, service: Service) {
        if self.local_only() {
            self.submit();
            return;
        }
        if let Some(request) = self
            .bubble
            .cards
            .iter()
            .find(|card| card.service == service)
            .and_then(|card| card.refinement.clone())
        {
            self.start_refinement(service, request);
            return;
        }
        if self.update_state.blocks_work() || self.history_busy || self.history_exit_ready {
            return;
        }
        if !self
            .settings
            .services
            .active()
            .any(|active| active == service)
        {
            self.notify("原翻译服务已停用或移除，请重新选择服务。".into(), true);
            return;
        }
        let Some(runtime) = self
            .ensure_runtime()
            .or_else(|| tokio::runtime::Handle::try_current().ok())
        else {
            self.notify("异步运行时初始化失败，无法翻译。".into(), true);
            return;
        };
        if let Err(error) = self.enqueue_history() {
            self.notify(error, true);
            return;
        }
        let polish = self.replacement_polishing()
            || (!self.replacing()
                && self
                    .active_run
                    .as_ref()
                    .is_some_and(|run| run.request.polish));
        let prepared = match self.prepare_source_with_scene(&self.bubble.source, polish) {
            Ok(prepared) => prepared,
            Err(err) => {
                self.notify(err.user_message(), true);
                return;
            }
        };
        let resolved_target = self.bubble.target_lang.clone();
        let req = Request {
            text: prepared,
            source_lang: self.bubble.source_lang.clone(),
            target_lang: resolved_target.clone(),
            translation_only: self.mode == Mode::Minimal && self.replacing(),
            polish,
        };

        let was_primary = self.primary_card().is_some_and(|c| c.service == service);
        if was_primary {
            self.clear_replacement_back_translation();
        }
        let previous_handle = self.take_translation_handle(service);
        let Some(card) = self.bubble.cards.iter_mut().find(|c| c.service == service) else {
            return;
        };
        let run_id = self.next_run_id;
        self.next_run_id += 1;
        *card = CardState::new(service);
        card.run_id = run_id;
        card.glossary_matches = service.glossary_matches(&req.text, &self.settings.glossary);
        card.streaming = true;
        card.started_at = Some(Instant::now());
        if let Some(handle) = previous_handle {
            handle.abort();
        }
        self.minimal.select_result(&self.bubble.cards);
        self.history_dirty |= was_primary && !self.bubble.dirty && self.settings.history_enabled;
        self.bubble.target_lang = resolved_target;
        let mut snapshot = self.settings.clone();
        snapshot.llm_profile = self.active_llm_profile().to_owned();
        if self.active_run.is_none() {
            self.active_run = Some(TranslationRun {
                id: run_id,
                history_removed: false,
                source: self.bubble.source.clone(),
                source_lang: req.source_lang.clone(),
                target_lang: req.target_lang.clone(),
                deferred_services: Vec::new(),
                request: req.clone(),
                scene_target_changed: false,
                scene_source_changed: false,
                settings: snapshot.clone(),
                hedge: None,
            });
        } else if let Some(run) = &mut self.active_run {
            run.history_removed = false;
            run.request = req.clone();
            run.settings.llm_profile.clone_from(&snapshot.llm_profile);
        }

        let mut settings = snapshot;
        settings.services.order = vec![service.name()];
        settings.services.enabled = vec![service.name()];
        if self.settings.history_enabled {
            self.ensure_translation_cache_loaded();
        }
        let key = QueryKey::new(&req, service, &settings);
        self.translation_cache.remove(key);
        if let Some(card) = self.bubble.cards.iter_mut().find(|c| c.service == service) {
            card.query = Some(key);
        }
        let wake = self.wake_callback();
        let _guard = runtime.enter();
        let handles = translate::run(
            run_id,
            req,
            settings,
            self.credentials.clone(),
            self.run_tx.clone(),
            wake,
            None,
        );
        self.translation_handles.extend(handles);
    }

    /// Minimal hedge candidates share one supervisor task stored under the
    /// primary service; resolve a backup card's stop/retry to that handle.
    fn take_translation_handle(&mut self, service: Service) -> Option<tokio::task::JoinHandle<()>> {
        if let Some(run) = &mut self.active_run
            && let Some(pair) = run.hedge.take_if(|pair| pair.other(service).is_some())
        {
            let run_id = run.id;
            Self::terminalize_hedge_other(&mut self.bubble.cards, &pair, run_id, service);
            return self.translation_handles.remove(&pair.primary);
        }
        self.translation_handles.remove(&service)
    }

    pub fn stop_card(&mut self, service: Service) {
        if let Some(handle) = self.take_translation_handle(service) {
            handle.abort();
        }
        if let Some(card) = self.bubble.cards.iter_mut().find(|c| c.service == service) {
            card.reverse_lookup_pending = false;
            card.streaming = false;
            card.finished = true;
            if let Some(start) = card.started_at {
                card.elapsed = Some(start.elapsed());
            }
            if card.error.is_none() {
                card.error = Some("已停止生成".into());
            }
        }
        self.minimal.select_result(&self.bubble.cards);
        self.record_finished_history();
    }

    fn save_quick_setting(&mut self, change: impl Fn(&mut Settings)) -> bool {
        if self.instant_setting_blocked() {
            return false;
        }
        let mut next = self.settings.clone();
        change(&mut next);
        next.normalize();
        let login_changed = next.login_mode != self.settings.login_mode;
        let saved = if login_changed {
            platform::save_with_autostart(Some(next.login_mode), || {
                config::save_login_change(&next)
            })
        } else {
            config::save(&next)
        };
        if let Err(err) = saved {
            if login_changed {
                self.autostart_error = platform::check_autostart(self.settings.login_mode).err();
            }
            if let Some(ui) = &mut self.settings_ui {
                ui.error = Some(err.clone());
                ui.saved_at = None;
            }
            self.notify(err, true);
            return false;
        }
        if login_changed {
            self.autostart_error = None;
        }
        if let Some(ui) = &mut self.settings_ui {
            change(&mut ui.draft);
            change(&mut ui.original_draft);
            ui.error = None;
            ui.saved_at = Some(Instant::now());
            ui.manual_save = false;
        }
        let previous = std::mem::replace(&mut self.settings, next);
        self.apply_instant_side_effects(&previous);
        true
    }

    fn matching_terms(
        glossary: &str,
        source: &str,
    ) -> impl Iterator<Item = translate::GlossaryRule> + use<> {
        let normalized = source.trim().to_lowercase();
        translate::parse_glossary(glossary)
            .into_iter()
            .filter(move |entry| entry.source.to_lowercase() == normalized)
    }

    pub(crate) fn existing_term(&self, source: &str, target: &str) -> Option<String> {
        let saved = Self::matching_terms(&self.settings.glossary, source)
            .find(|entry| entry.target.as_deref().unwrap_or(&entry.source) != target.trim());
        let existing = saved.or_else(|| {
            Self::matching_terms(&self.settings_ui.as_ref()?.draft.glossary, source).next()
        })?;
        Some(format!(
            "{} → {}",
            existing.source,
            existing.target.as_deref().unwrap_or(&existing.source)
        ))
    }

    pub(crate) fn save_result_term(
        &mut self,
        service: Service,
        run_id: u64,
        source: &str,
        target: &str,
    ) -> bool {
        if self.local_only() {
            self.notify("本次仅本机，已暂停记术语。".into(), false);
            return false;
        }
        if self.mode != Mode::Bubble
            || self.bubble.dirty
            || self.replacing()
            || !self
                .bubble
                .cards
                .iter()
                .any(|card| card.service == service && card.run_id == run_id && card.complete())
        {
            self.notify("翻译结果已变化，请从当前结果重新添加。".into(), true);
            return false;
        }
        let source = source.trim();
        let target = target.trim();
        if source.is_empty()
            || target.is_empty()
            || source.chars().count() > 80
            || target.chars().count() > 160
            || source.chars().chain(target.chars()).any(char::is_control)
        {
            self.notify(
                "请填写单行原词和译法，分别不超过 80 和 160 个字符。".into(),
                true,
            );
            return false;
        }
        let line = format!("{source} = {target}");
        if !matches!(translate::parse_glossary(&line).as_slice(), [entry]
            if entry.source == source && entry.target.as_deref() == Some(target))
        {
            self.notify("请去掉术语中的注释前缀或映射分隔符。".into(), true);
            return false;
        }
        let mut duplicate = false;
        for entry in Self::matching_terms(&self.settings.glossary, source) {
            if entry.target.as_deref().unwrap_or(&entry.source) != target {
                self.notify("该原词已有其他译法，请在设置的术语表中修改。".into(), true);
                return false;
            }
            duplicate = true;
        }
        if duplicate {
            self.notify("这条术语已保存，无需重复添加。".into(), false);
            return true;
        }
        if self.settings_ui.as_ref().is_some_and(|ui| {
            Self::matching_terms(&ui.draft.glossary, source)
                .next()
                .is_some()
        }) {
            self.notify("设置草稿已包含该原词，请先处理草稿。".into(), true);
            return false;
        }
        let previous_len = self.settings.glossary.len();
        let draft_len = self
            .settings_ui
            .as_ref()
            .filter(|ui| ui.draft.glossary != self.settings.glossary)
            .map(|ui| ui.draft.glossary.len());
        if !self.save_quick_setting(|settings| {
            if !settings.glossary.is_empty() && !settings.glossary.ends_with('\n') {
                settings.glossary.push('\n');
            }
            settings.glossary.push_str(&line);
        }) {
            return false;
        }
        self.term_undo = Some(Box::new(TermUndo {
            expires: Instant::now() + Duration::from_secs(5),
            saved: (self.settings.glossary.clone(), previous_len),
            draft: self
                .settings_ui
                .as_ref()
                .zip(draft_len)
                .map(|(ui, len)| (ui.session.clone(), ui.draft.glossary.clone(), len)),
        }));
        true
    }

    pub(crate) fn pending_result_term(&self) -> Option<&str> {
        let undo = self.term_undo.as_ref()?;
        if self.local_only() || Instant::now() >= undo.expires {
            return None;
        }
        Some(undo.saved.0[undo.saved.1..].trim_start_matches('\n'))
    }

    pub(crate) fn undo_result_term(&mut self) {
        if self.pending_result_term().is_none() {
            return;
        }
        let saved = match config::load_from(&config::settings_path()) {
            Ok(saved) => saved,
            Err(error) => {
                self.notify(format!("无法核对术语表：{error}"), true);
                return;
            }
        };
        let undo = self.term_undo.take().expect("checked pending term");
        let (draft, draft_len) = match (&self.settings_ui, &undo.draft) {
            (Some(ui), Some((session, text, len))) if Arc::ptr_eq(&ui.session, session) => {
                (text, *len)
            }
            _ => (&undo.saved.0, undo.saved.1),
        };
        if saved
            .as_ref()
            .is_none_or(|settings| settings.glossary != undo.saved.0)
            || self.settings.glossary != undo.saved.0
            || self.settings_ui.as_ref().is_some_and(|ui| {
                ui.draft.glossary != *draft || ui.original_draft.glossary != undo.saved.0
            })
        {
            self.notify("术语表已修改，请在设置中核对。".into(), true);
            return;
        }
        if self.save_quick_setting(|settings| {
            if settings.glossary == undo.saved.0 {
                settings.glossary.truncate(undo.saved.1);
            }
        }) {
            if let Some(ui) = &mut self.settings_ui {
                ui.draft.glossary = draft[..draft_len].to_owned();
            }
            self.notify("已撤销本次记术语。".into(), false);
        } else {
            self.term_undo = Some(undo);
        }
    }

    pub fn toggle_service_enabled(&mut self, name: &str) -> bool {
        let enabled = !self.settings.service_enabled(name);
        let saved = self.save_quick_setting(|settings| {
            if !enabled {
                settings.services.enabled.retain(|s| s != name);
            } else if settings.services.resolve(name).is_some() && !settings.service_enabled(name) {
                settings.services.enabled.push(name.to_owned());
            }
        });
        if saved && enabled && name == "dictionary" {
            translate::dictionary::warm_up({
                let wake = self.wake.clone();
                move || wake.send()
            });
        }
        saved
    }

    fn translation_change_allowed(&mut self) -> bool {
        const BUSY: &str = "正在保存历史或安装更新，请稍候。";
        if self.update_state.blocks_work() || self.history_busy || self.history_exit_ready {
            self.notify(BUSY.into(), true);
            return false;
        }
        if self.notice.as_ref().is_some_and(|n| n.text == BUSY) {
            self.notice = None;
        }
        true
    }

    fn prepare_translation_change(&mut self) -> bool {
        self.translation_change_allowed() && self.abort_translations()
    }

    fn abort_translations(&mut self) -> bool {
        if let Err(error) = self.enqueue_history() {
            self.notify(error, true);
            return false;
        }
        self.clear_copy_feedback();
        self.bubble.cleared_input = None;
        self.bubble.use_original = false;
        self.bubble.local_prepared = None;
        self.active_run = None;
        self.cancel_translation_tasks();
        true
    }

    fn cancel_translation_tasks(&mut self) {
        self.clear_replacement_back_translation();
        for (_, handle) in self.translation_handles.drain() {
            handle.abort();
        }
        if let Some(lex) = self.lexical_handle.take() {
            lex.abort();
        }
    }

    fn reject_translation(&mut self, message: String) {
        self.abort_translations();
        // A rejected auto-translation must not be retried on every frame. The
        // next edit sets dirty/last_edit again.
        self.bubble.dirty = false;
        self.bubble.last_edit = None;
        self.bubble.cards.clear();
        self.bubble.lexical = None;
        if self.mode == Mode::Minimal {
            self.minimal.error = Some(message.clone());
        }
        self.notify(message, true);
    }

    #[cfg(test)]
    fn handle_run_event(&mut self, event: RunEvent) {
        self.apply_run_event(event);
        self.finish_run_events();
    }

    fn run_event_changes_ui(&self, event: &RunEvent) -> bool {
        let (run_id, service) = match event {
            RunEvent::Started { run_id, service }
            | RunEvent::Streaming {
                run_id, service, ..
            }
            | RunEvent::Done {
                run_id, service, ..
            }
            | RunEvent::Failed {
                run_id, service, ..
            } => (*run_id, *service),
        };
        let Some(card) = self
            .bubble
            .cards
            .iter()
            .find(|card| card.service == service && card.run_id == run_id)
        else {
            return matches!(event, RunEvent::Started { .. })
                && self.hedge_candidate_card(run_id, service);
        };
        let active = if card.has_refinement() {
            self.translation_handles.contains_key(&service)
        } else {
            self.active_run.is_some()
        };
        if !active || card.is_terminal() {
            return false;
        }
        match event {
            RunEvent::Started { .. } => !card.streaming || card.started_at.is_none(),
            RunEvent::Streaming { offset, text, .. } => {
                card.text.get(*offset..).is_none_or(|suffix| suffix != text)
            }
            RunEvent::Done { .. } | RunEvent::Failed { .. } => true,
        }
    }

    fn hedge_candidate_card(&self, run_id: u64, service: Service) -> bool {
        if self.replacing() {
            return false;
        }
        if matches!(service, Service::Dictionary | Service::SavedResult) {
            return false;
        }
        let Some(run) = &self.active_run else {
            return false;
        };
        run.id == run_id
            && run
                .hedge
                .as_ref()
                .is_some_and(|pair| pair.backup == service)
            && !run.request.polish
            && !run.request.translation_only
            && !self
                .bubble
                .cards
                .iter()
                .any(|card| card.service == service && card.run_id == run_id)
    }

    fn create_hedge_card(&mut self, run_id: u64, service: Service) {
        if !self.hedge_candidate_card(run_id, service) {
            return;
        }
        let Some(run) = self.active_run.as_ref() else {
            return;
        };
        let query = QueryKey::new(&run.request, service, &run.settings);
        let mut card = CardState::new(service);
        card.run_id = run_id;
        card.glossary_matches = service.glossary_matches(&run.request.text, &run.settings.glossary);
        card.streaming = true;
        card.started_at = Some(Instant::now());
        card.query = Some(query);
        let insert_at = self
            .bubble
            .cards
            .iter()
            .position(|existing| {
                service_rank(&self.settings, existing.service)
                    > service_rank(&self.settings, service)
            })
            .unwrap_or(self.bubble.cards.len());
        self.bubble.cards.insert(insert_at, card);
        if let Some(run) = &mut self.active_run {
            run.deferred_services
                .retain(|deferred| *deferred != service);
        }
    }

    fn terminalize_hedge_other(
        cards: &mut [CardState],
        pair: &ActiveHedge,
        run_id: u64,
        winner: Service,
    ) {
        let Some(other) = pair.other(winner) else {
            return;
        };
        if let Some(card) = cards
            .iter_mut()
            .find(|card| card.run_id == run_id && card.service == other && !card.is_terminal())
        {
            card.streaming = false;
            card.finished = true;
            card.text.clear();
            card.thinking = None;
            card.thinking_expanded = None;
            card.error = None;
            card.reverse_lookup_pending = false;
        }
    }

    fn apply_run_event(&mut self, event: RunEvent) {
        let (run_id, service) = match &event {
            RunEvent::Started { run_id, service } => (*run_id, *service),
            RunEvent::Streaming {
                run_id, service, ..
            } => (*run_id, *service),
            RunEvent::Done {
                run_id, service, ..
            } => (*run_id, *service),
            RunEvent::Failed {
                run_id, service, ..
            } => (*run_id, *service),
        };
        if matches!(event, RunEvent::Started { .. }) {
            self.create_hedge_card(run_id, service);
        }
        let replacement_polishing = self.replacement_polishing();
        let Some(card_index) = self
            .bubble
            .cards
            .iter()
            .position(|card| card.service == service && card.run_id == run_id)
        else {
            return;
        };
        let active = if self.bubble.cards[card_index].has_refinement() {
            self.translation_handles.contains_key(&service)
        } else {
            self.active_run.is_some()
        };
        if !active || self.bubble.cards[card_index].is_terminal() {
            return;
        }
        let decided = match &event {
            RunEvent::Streaming { text, .. } => !text.trim().is_empty(),
            RunEvent::Done { .. } | RunEvent::Failed { .. } => true,
            RunEvent::Started { .. } => false,
        };
        if decided
            && let Some(run) = &self.active_run
            && run.id == run_id
            && let Some(pair) = &run.hedge
        {
            Self::terminalize_hedge_other(&mut self.bubble.cards, pair, run_id, service);
        }
        let history_enabled = self.settings.history_enabled
            && self
                .active_run
                .as_ref()
                .is_some_and(|run| run.settings.history_enabled);
        let card = &mut self.bubble.cards[card_index];

        match event {
            RunEvent::Started { .. } => {
                card.streaming = true;
                card.started_at.get_or_insert_with(Instant::now);
            }
            RunEvent::Streaming { offset, text, .. } => {
                card.text.truncate(offset);
                card.text.push_str(&text);
            }
            RunEvent::Done { result, .. } => {
                card.streaming = false;
                card.finished = true;
                card.elapsed = card.started_at.map(|s| s.elapsed());
                // A provider may classify the entire mixed sentence as the target
                // language. An echo must not win the race or enter the cache.
                if self.bubble.source_mixed
                    && service != Service::Dictionary
                    && !replacement_polishing
                    && result
                        .text
                        .trim()
                        .eq_ignore_ascii_case(self.bubble.source.trim())
                {
                    card.text.clear();
                    card.thinking = None;
                    card.thinking_expanded = None;
                    card.error = Some("翻译服务只返回了原文，请重试或切换目标语言。".into());
                    return;
                }
                if card.has_refinement() {
                    let translate::ProviderResult { text, thinking, .. } = *result;
                    card.text = text;
                    card.thinking = thinking.filter(|text| !text.trim().is_empty());
                    card.thinking_expanded = None;
                    return;
                }
                if history_enabled && let Some(key) = card.query {
                    self.translation_cache.insert(key, &result);
                }
                let translate::ProviderResult {
                    text,
                    detected_lang,
                    dictionary: res_dict,
                    thinking,
                } = *result;
                let detected = languages::canonical(&detected_lang).to_string();
                card.text = text;
                card.detected_lang = detected.clone();
                card.dictionary = res_dict.clone();
                card.thinking = thinking.filter(|text| !text.trim().is_empty());
                card.thinking_expanded = None;
                card.error = None;
                if !self.bubble.source_mixed
                    && self.bubble.detected.is_empty()
                    && !detected.is_empty()
                {
                    self.bubble.detected = detected;
                }
                if let Some(dict) = res_dict {
                    self.merge_lexical(dict, service == Service::YoudaoWeb);
                } else if !self.bubble.dirty
                    && self.bubble.lexical.is_none()
                    && self.minimal.dictionary.is_none()
                    && self.bubble.target_lang == "en"
                    && translate::dictionary::is_english_word_query(&card.text)
                    && !card.text.trim().contains(' ')
                    && (self.runtime.is_some() || self.lazy_runtime)
                {
                    let word = card.text.clone();
                    card.reverse_lookup_pending = true;
                    self.start_lexical_lookup(run_id, Some(service), word);
                }
                self.history_dirty |= !self.bubble.dirty && history_enabled;
            }
            RunEvent::Failed {
                message, partial, ..
            } => {
                if card.text.is_empty() {
                    card.text = partial;
                }
                card.thinking = None;
                card.thinking_expanded = None;
                card.streaming = false;
                card.finished = true;
                card.elapsed = card.started_at.map(|s| s.elapsed());
                card.error = if message.is_empty() && !card.text.is_empty() {
                    Some("译文未完整生成，请重试。".into())
                } else {
                    (!message.is_empty()).then_some(message)
                };
            }
        }
    }

    fn finish_run_events(&mut self) {
        self.promote_deferred_service();
        self.minimal.select_result(&self.bubble.cards);
        // A cached same-language result can trigger a new online request. Wait for submit.
        if self.bubble.dirty || self.maybe_reroute_same_language() {
            return;
        }
        self.sync_replacement_texts();
        self.record_finished_history();
    }

    pub fn has_deferred_services(&self) -> bool {
        self.deferred_service_count() > 0
    }

    pub fn deferred_service_count(&self) -> usize {
        self.active_run
            .as_ref()
            .map_or(0, |run| run.deferred_services.len())
    }

    pub fn dispatch_deferred_services(&mut self) {
        let Some(run) = &mut self.active_run else {
            return;
        };
        let polish = run.request.polish;
        let run_id = run.id;
        let mut pending: Vec<_> = std::mem::take(&mut run.deferred_services)
            .into_iter()
            .filter(|service| !polish || service.supports_polish())
            .collect();
        if let Some(pair) = &run.hedge {
            let backup = pair.backup;
            let backup_started = self
                .bubble
                .cards
                .iter()
                .any(|card| card.service == backup && card.run_id == run_id);
            if !backup_started
                && (!polish || backup.supports_polish())
                && pair.control.cancel_backup()
            {
                run.hedge = None;
                if self.settings.service_enabled(&backup.name()) {
                    pending.insert(0, backup);
                }
            }
        }
        self.spawn_run_services(pending);
    }

    fn promote_deferred_service(&mut self) {
        if !(self.mode == Mode::Minimal || (self.mode == Mode::Hidden && self.replacing()))
            || self.bubble.dirty
            || !self.has_deferred_services()
        {
            return;
        }
        if self.active_run.is_none() {
            return;
        }
        for card in &self.bubble.cards {
            if card.service == Service::Dictionary {
                continue;
            }
            if !card.is_terminal() || card.complete() {
                return;
            }
        }
        let Some(service) = self.pop_compatible_deferred() else {
            return;
        };
        self.spawn_run_services(vec![service]);
    }

    fn pop_compatible_deferred(&mut self) -> Option<Service> {
        let polish = self
            .active_run
            .as_ref()
            .is_some_and(|run| run.request.polish);
        let deferred = &mut self.active_run.as_mut()?.deferred_services;
        let Some(index) = deferred
            .iter()
            .position(|service| !polish || service.supports_polish())
        else {
            deferred.clear();
            return None;
        };
        let service = deferred[index];
        deferred.drain(..=index);
        Some(service)
    }

    fn spawn_run_services(&mut self, services: Vec<Service>) {
        if self.local_only() {
            return;
        }
        if services.is_empty() {
            return;
        }
        let (run_id, req, mut settings) = if let Some(run) = self.active_run.as_ref() {
            (run.id, run.request.clone(), run.settings.clone())
        } else {
            return;
        };
        if self.settings.history_enabled {
            self.ensure_translation_cache_loaded();
        }
        let polish = req.polish;
        let services: Vec<_> = services
            .into_iter()
            .filter(|service| {
                (!polish || service.supports_polish())
                    && !self.bubble.cards.iter().any(|card| {
                        card.service == *service && (!card.is_terminal() || card.complete())
                    })
            })
            .collect();
        if services.is_empty() {
            return;
        }
        let mut cached = Vec::new();
        let mut misses = Vec::new();
        for service in services {
            let key = QueryKey::new(&req, service, &settings);
            if self.settings.history_enabled
                && let Some(result) = self.translation_cache.get(key)
            {
                let mut card = CardState::new(service);
                card.run_id = run_id;
                card.glossary_matches = service.glossary_matches(&req.text, &settings.glossary);
                card.query = Some(key);
                let insert_at = self
                    .bubble
                    .cards
                    .iter()
                    .position(|existing| {
                        service_rank(&self.settings, existing.service)
                            > service_rank(&self.settings, service)
                    })
                    .unwrap_or(self.bubble.cards.len());
                self.bubble.cards.insert(insert_at, card);
                cached.push(RunEvent::Done {
                    run_id,
                    service,
                    result: Box::new(result),
                });
            } else {
                misses.push((service, key));
            }
        }
        if misses.is_empty() {
            for event in cached {
                self.apply_run_event(event);
            }
            return;
        }
        let Some(runtime) = self
            .ensure_runtime()
            .or_else(|| tokio::runtime::Handle::try_current().ok())
        else {
            if let Some(run) = &mut self.active_run {
                run.deferred_services
                    .extend(misses.into_iter().map(|(service, _)| service));
            }
            for event in cached {
                self.apply_run_event(event);
            }
            return;
        };
        settings.services.enabled = misses.iter().map(|(service, _)| service.name()).collect();
        for (service, key) in &misses {
            let mut card = CardState::new(*service);
            card.run_id = run_id;
            card.glossary_matches = service.glossary_matches(&req.text, &settings.glossary);
            card.streaming = true;
            card.started_at = Some(Instant::now());
            card.query = Some(*key);
            let insert_at = self
                .bubble
                .cards
                .iter()
                .position(|existing| {
                    service_rank(&self.settings, existing.service)
                        > service_rank(&self.settings, *service)
                })
                .unwrap_or(self.bubble.cards.len());
            self.bubble.cards.insert(insert_at, card);
        }
        let wake = self.wake_callback();
        let _guard = runtime.enter();
        let handles = translate::run(
            run_id,
            req,
            settings,
            self.credentials.clone(),
            self.run_tx.clone(),
            wake,
            None,
        );
        self.translation_handles.extend(handles);
        for event in cached {
            self.apply_run_event(event);
        }
    }

    fn maybe_reroute_same_language(&mut self) -> bool {
        if self.replacement_polishing() {
            return false;
        }
        if self.replacement_writing()
            || self.bubble.auto_rerouted
            || self.bubble.target_lang_manual
            || self.bubble.source_mixed
            || self.bubble.source_lang != "auto"
            || self.bubble.detected.is_empty()
            || !languages::same_language(&self.bubble.detected, &self.bubble.target_lang)
        {
            return false;
        }
        let Some(card) = self.primary_card() else {
            return false;
        };
        if matches!(card.service, Service::Dictionary | Service::SavedResult) {
            return false;
        }
        if card.text.trim() != self.bubble.source.trim() && !self.replacing() {
            return false;
        }
        let detected = self.bubble.detected.clone();
        let next_target = self.settings.translation_target(&detected, "");
        if languages::same_language(&next_target, &self.bubble.target_lang) {
            return false;
        }
        diagnostics::info(
            diagnostics::Category::Translate,
            "auto_reroute_same_language",
            serde_json::json!({
                "detected": detected,
                "from_target": self.bubble.target_lang,
                "to_target": next_target,
            }),
        );
        self.change_translation_direction(next_target, TranslationIntent::Reroute);
        self.bubble.detected = detected;
        true
    }

    fn change_translation_direction(&mut self, target: String, intent: TranslationIntent) {
        let first_run = self.next_run_id;
        let pending = if self.has_selection_write_target() {
            self.selection_write_target.take()
        } else {
            None
        };
        let preview = self.take_preview();
        if preview.is_some() && self.mode == Mode::Hidden {
            self.set_mode(Mode::Minimal);
        }
        self.translate_text(
            self.bubble.source.clone(),
            self.bubble.source_lang.clone(),
            target,
            intent,
            false,
            preview.is_some(),
        );
        if let Some(preview) = preview {
            self.resume_preview(preview);
        } else if let Some(pending) = pending {
            self.bind_selection_target(first_run, pending.source, pending.target);
        }
    }

    fn merge_lexical(&mut self, mut entry: translate::DictionaryEntry, prefer_new: bool) {
        if let Some(existing) = self.bubble.lexical.take() {
            let mut other = existing;
            if !prefer_new {
                std::mem::swap(&mut entry, &mut other);
            }
            entry.complete_forms_from(&other);
        }
        for card in &mut self.bubble.cards {
            if let Some(dict) = &mut card.dictionary {
                dict.complete_forms_from(&entry);
            }
        }
        self.minimal.dictionary = Some(entry.clone());
        self.bubble.lexical = Some(entry);
    }

    fn record_finished_history(&mut self) {
        if self.history_busy {
            return;
        }
        if self.history_dirty
            && self.lexical_handle.is_none()
            && self
                .bubble
                .cards
                .iter()
                .all(|c| c.is_terminal() && !c.reverse_lookup_pending)
        {
            self.queue_run_history();
        }
    }

    fn queue_run_history(&mut self) {
        if let Err(error) = self.enqueue_history() {
            self.notify(error, true);
        }
    }

    fn current_history_entry(&self) -> Option<HistoryEntry> {
        if !self.history_dirty || !self.settings.history_enabled || self.bubble.dirty {
            return None;
        }
        let run = self.active_run.as_ref()?;
        if run.history_removed || !run.settings.history_enabled {
            return None;
        }
        self.current_entry(&run.source, &run.source_lang, &run.target_lang)
    }

    fn enqueue_history(&mut self) -> Result<(), String> {
        if self.local_only() || (!self.history_dirty && self.history_before_local.is_none()) {
            return Ok(());
        }
        if self.history_busy {
            return Err("正在保存历史，请稍候。".into());
        }
        self.resume_previous_history()?;
        if let Some(entry) = self.current_history_entry() {
            self.ensure_history_writer()?.record(entry)?;
        }
        self.history_dirty = false;
        Ok(())
    }

    fn ensure_history_writer(&mut self) -> Result<&HistoryWriter, String> {
        self.ensure_history_loaded();
        if self.history_writer.is_none() {
            let wake = self.wake.clone();
            self.history_writer = Some(HistoryWriter::new(
                crate::history::history_path(),
                self.history.clone(),
                move || wake.send(),
            )?);
        }
        Ok(self
            .history_writer
            .as_ref()
            .expect("history writer initialized"))
    }

    fn begin_history_task(
        &mut self,
        operation: impl FnOnce(&mut Arc<HistoryStore>) -> Result<HistoryTaskOutcome, String>
        + Send
        + 'static,
    ) {
        self.ensure_history_loaded();
        if self.history_busy || self.update_state.blocks_work() || self.history_exit_ready {
            self.notify("正在保存历史，请稍候。".into(), true);
            return;
        }
        if let Err(error) = self.enqueue_history() {
            self.notify(error, true);
            return;
        }
        let tracked = self
            .active_run
            .as_ref()
            .map(|run| (run.id, run.source.clone(), run.target_lang.clone()));
        let payload = Arc::new(Mutex::new(Some((
            self.history_writer.take(),
            self.history.clone(),
            operation,
        ))));
        let job = payload.clone();
        let tx = self.event_tx.clone();
        let wake = self.wake.clone();
        self.history_busy = true;
        let spawn = std::thread::Builder::new()
            .name("history-operation".into())
            .spawn(move || {
                let (mut writer, mut history, operation) =
                    job.lock().expect("history operation").take().unwrap();
                let mut status = writer
                    .as_ref()
                    .map_or(Ok(()), |writer| writer.flush(&mut history));
                if status.is_ok()
                    && let Some(writer) = writer.take()
                {
                    status = writer.stop();
                }
                let existed = tracked
                    .as_ref()
                    .is_some_and(|(_, source, target)| history.lookup(source, target).is_some());
                let result = status.and_then(|_| operation(&mut history));
                let removed_run = tracked.and_then(|(id, source, target)| {
                    (existed && history.lookup(&source, &target).is_none()).then_some(id)
                });
                let _ = tx.send(AppEvent::HistoryFinished {
                    history,
                    writer,
                    removed_run,
                    result,
                });
                wake.send();
            });
        if let Err(error) = spawn {
            let (writer, _, _) = payload.lock().expect("history operation").take().unwrap();
            self.history_writer = writer;
            self.history_busy = false;
            self.notify(format!("无法启动历史保存任务：{error}"), true);
        }
    }

    #[cfg(test)]
    fn flush_history(&mut self) -> Result<(), String> {
        if self.update_state.blocks_work() || self.history_busy || self.history_exit_ready {
            return Err("正在保存历史并安装更新，请稍候。".into());
        }
        self.enqueue_history()?;
        if let Some(writer) = &self.history_writer {
            writer.flush(&mut self.history)?;
        }
        if let Some(writer) = self.history_writer.take() {
            writer.stop()?;
        }
        Ok(())
    }

    pub(crate) fn finish_history_on_exit(&mut self) -> bool {
        if self.history_exit_ready
            || matches!(self.update_state, crate::updater::UpdateState::Restarting)
        {
            return true;
        }
        self.quitting = false;
        if self.update_state.blocks_work() || self.history_busy {
            return false;
        }
        if let Err(error) = self.resume_previous_history() {
            self.show_update_error(error);
            return false;
        }
        if !self.abort_translations() {
            if !matches!(self.mode, Mode::Bubble | Mode::Minimal | Mode::Settings) {
                self.show_bubble(None);
            }
            return false;
        }
        self.invalidate_capture();
        self.persist_translation_cache_on_exit();
        if self.history_writer.is_none() {
            return true;
        }
        self.history_exit_requested = true;
        self.begin_history_task(|_| Ok(HistoryTaskOutcome::Exit));
        if !self.history_busy {
            self.history_exit_requested = false;
            if !matches!(self.mode, Mode::Bubble | Mode::Minimal | Mode::Settings) {
                self.show_bubble(None);
            }
        }
        false
    }

    pub(crate) fn export_vocabulary(&mut self) {
        let history_path = crate::history::history_path();
        let path = crate::history::vocabulary_export_path();
        let include_context = self.settings.context_vocab_enabled;
        self.begin_history_task(move |history| {
            let (path, _) = history.export_starred_markdown_to_with_context(
                &history_path,
                path,
                include_context,
            )?;
            Ok(HistoryTaskOutcome::Exported(path))
        });
    }

    pub(crate) fn export_vocabulary_anki(&mut self) {
        let history_path = crate::history::history_path();
        let path = crate::history::vocabulary_anki_export_path();
        self.begin_history_task(move |history| {
            let (path, _) = history.export_starred_anki_tsv_to(&history_path, path)?;
            Ok(HistoryTaskOutcome::Exported(path))
        });
    }

    fn visible_anki_settings(&self) -> &crate::config::AnkiSettings {
        self.visible_settings()
            .map(|ui| &ui.draft.anki)
            .unwrap_or(&self.settings.anki)
    }

    pub fn test_anki_connection(&mut self) {
        if !self.permit_network() || self.anki_testing || !self.visible_anki_settings().enabled {
            return;
        }
        let Some(runtime) = self.ensure_runtime() else {
            self.anki_status = Some((false, "异步运行时未就绪，无法测试 AnkiConnect。".into()));
            return;
        };
        let cfg = self.visible_anki_settings();
        let endpoint = cfg.effective_endpoint().to_owned();
        let model = cfg.effective_model().to_owned();
        self.anki_testing = true;
        self.anki_status = None;
        self.anki_connection = None;
        let generation = self.anki_generation;
        let tx = self.event_tx.clone();
        let wake = self.wake.clone();
        self.track_request(runtime.spawn(async move {
            let result = crate::anki::test_connection(&endpoint, &model).await;
            let _ = tx.send(AppEvent::AnkiTested {
                generation,
                endpoint,
                result,
            });
            wake.send();
        }));
    }

    fn can_sync_anki(&mut self) -> bool {
        if !self.permit_network() || self.anki_syncing || !self.settings.anki.enabled {
            return false;
        }
        if self.history_busy || self.history_exit_ready || self.update_state.blocks_work() {
            self.notify("正在保存历史或安装更新，请稍后再同步。".into(), true);
            return false;
        }
        true
    }

    pub fn sync_vocabulary_anki(&mut self) {
        if !self.can_sync_anki() {
            return;
        }
        self.ensure_history_loaded();
        let Some(runtime) = self.ensure_runtime() else {
            self.notify("异步运行时未就绪，无法同步到 Anki。".into(), true);
            return;
        };
        let cfg = self.settings.anki.clone();
        let include_context = self.settings.context_vocab_enabled;
        let history = self.history.clone();
        self.anki_syncing = true;
        let generation = self.anki_generation;
        let tx = self.event_tx.clone();
        let wake = self.wake.clone();
        self.track_request(runtime.spawn(async move {
            let entries = history.entries.iter().map(Arc::as_ref);
            let result = crate::anki::sync_entries(&cfg, entries, include_context).await;
            let _ = tx.send(AppEvent::AnkiSynced { generation, result });
            wake.send();
        }));
    }

    pub fn send_entry_to_anki(&mut self, entry: crate::history::HistoryEntry) {
        if !self.can_sync_anki() {
            return;
        }
        let Some(runtime) = self.ensure_runtime() else {
            self.notify("异步运行时未就绪，无法发送到 Anki。".into(), true);
            return;
        };
        let cfg = self.settings.anki.clone();
        let include_context = self.settings.context_vocab_enabled;
        self.anki_syncing = true;
        let generation = self.anki_generation;
        let tx = self.event_tx.clone();
        let wake = self.wake.clone();
        self.track_request(runtime.spawn(async move {
            let result = crate::anki::sync_single_entry(&cfg, &entry, include_context).await;
            let _ = tx.send(AppEvent::AnkiSynced { generation, result });
            wake.send();
        }));
    }

    pub fn update_entry_in_anki(&mut self, entry: crate::history::HistoryEntry) {
        if !self.can_sync_anki() {
            return;
        }
        let Some(runtime) = self.ensure_runtime() else {
            self.notify("异步运行时未就绪，无法更新 Anki 卡片。".into(), true);
            return;
        };
        let cfg = self.settings.anki.clone();
        let include_context = self.settings.context_vocab_enabled;
        self.anki_syncing = true;
        let generation = self.anki_generation;
        let tx = self.event_tx.clone();
        let wake = self.wake.clone();
        self.track_request(runtime.spawn(async move {
            let result = crate::anki::update_single_entry(&cfg, &entry, include_context).await;
            let _ = tx.send(AppEvent::AnkiSynced { generation, result });
            wake.send();
        }));
    }

    fn ensure_translation_cache_loaded(&mut self) {
        if self.translation_cache_loaded {
            return;
        }
        self.translation_cache_loaded = true;
        if !self.settings.disk_cache_active() || !self.translation_cache.is_empty() {
            return;
        }
        self.translation_cache = TranslationCache::load_from(&config::translation_cache_path());
    }

    fn clear_translation_cache_memory(&mut self) {
        self.clear_replacement_back_translation();
        self.minimal.saved_polish = None;
        if let Some(preview) = &mut self.replacement {
            preview.clear_variant();
        }
        self.translation_cache = TranslationCache::default();
        // Drop each query key so an in-flight request from before the clear
        // cannot repopulate the cache when it finishes.
        for card in &mut self.bubble.cards {
            card.query = None;
        }
    }

    fn clear_translation_cache_files(
        &mut self,
        extra_paths: &[std::path::PathBuf],
    ) -> Result<(), String> {
        self.clear_translation_cache_memory();
        // Even if deleting a file fails, never reload it during this session.
        self.translation_cache_loaded = true;
        let mut paths = vec![config::translation_cache_path()];
        paths.extend(extra_paths.iter().cloned());
        let mut errors = Vec::new();
        for path in paths {
            if let Err(error) = TranslationCache::clear_disk(&path) {
                errors.push(error);
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("；"))
        }
    }

    fn reset_translation_cache(&mut self, extra_paths: &[std::path::PathBuf]) {
        if let Err(error) = self.clear_translation_cache_files(extra_paths) {
            self.notify(format!("清空翻译缓存失败：{error}"), true);
        }
    }

    pub(crate) fn clear_translation_cache(&mut self) -> Result<(), String> {
        self.clear_translation_cache_files(&[])
    }

    fn persist_translation_cache_on_exit(&mut self) {
        if self.local_only()
            || !self.settings.disk_cache_active()
            || !self.translation_cache.is_dirty()
        {
            return;
        }
        let path = config::translation_cache_path();
        match self.translation_cache.save_to(&path) {
            Ok(()) => self.translation_cache.mark_clean(),
            Err(error) => {
                // Exit must not block on a cache write; surface the failure once.
                self.translation_cache.mark_clean();
                self.notify(format!("保存翻译缓存失败：{error}"), true);
            }
        }
    }

    pub(crate) fn history_purge_scope(&self) -> Option<HistoryPurgeScope> {
        if self.local_only()
            || !self.history_loaded
            || self.history.load_error().is_some()
            || self.history_busy
            || self.history_exit_ready
            || self.update_state.blocks_work()
        {
            return None;
        }
        let scope = HistoryPurgeScope::from_store(&self.history);
        (scope.remove > 0).then_some(scope)
    }

    pub(crate) fn clear_unstarred_history(&mut self, scope: HistoryPurgeScope) {
        if self.history_purge_scope() != Some(scope) {
            self.notify("历史状态已变化，请重新核对清除范围。".into(), true);
            return;
        }
        let path = crate::history::history_path();
        self.begin_history_task(move |history| {
            if HistoryPurgeScope::from_store(history) != scope {
                return Err("历史记录数量已变化，请重新核对。".into());
            }
            Arc::make_mut(history).edit(&path, HistoryStore::clear_unstarred)?;
            Ok(HistoryTaskOutcome::Edited)
        });
        if self.history_busy {
            self.deleted_history = None;
            self.history_purge = Some(HistoryPurge::Running { scope });
        }
    }

    fn finish_history_purge(&mut self, history_error: Option<&str>) {
        let Some(HistoryPurge::Running { scope, .. }) = &self.history_purge else {
            return;
        };
        let scope = *scope;
        let cache_result = history_error
            .is_none()
            .then(|| self.clear_translation_cache());
        let history = match history_error {
            Some(error) if self.history.unstarred_count() == 0 => {
                format!("已清除 {} 条未收藏历史。{error}", scope.remove)
            }
            Some(error) => format!("历史清除失败：{error}"),
            None => format!(
                "已清除 {} 条未收藏历史，保留 {} 条收藏",
                scope.remove, scope.keep
            ),
        };
        let cache = match &cache_result {
            Some(Err(error)) => format!("已清除内存缓存，磁盘翻译缓存清除失败：{error}"),
            Some(Ok(())) => "已清除内存和磁盘翻译缓存".to_owned(),
            None => "未清除翻译缓存，因为历史清理未完成".to_owned(),
        };
        self.history_purge = Some(HistoryPurge::Finished(Notice {
            text: format!("{history}\n{cache}"),
            error: history_error.is_some() || cache_result.is_some_and(|result| result.is_err()),
            expires: Instant::now() + Duration::from_secs(5),
        }));
    }

    fn purge_deadline(&self) -> Option<Instant> {
        match &self.history_purge {
            Some(HistoryPurge::Finished(notice)) => Some(notice.expires),
            _ => None,
        }
    }

    pub(crate) fn delete_history_entry(&mut self, entry: &HistoryEntry) {
        if self.local_only() {
            return;
        }
        let source = entry.source.clone();
        let target = entry.target_lang.clone();
        let path = crate::history::history_path();
        self.begin_history_task(move |history| {
            let ((index, entry), cleanup) = Arc::make_mut(history)
                .try_edit(&path, |store| store.take_entry(&source, &target))?;
            Ok(HistoryTaskOutcome::Deleted {
                index,
                entry,
                path,
                cleanup,
            })
        });
    }

    pub(crate) fn pending_history_delete(&self) -> Option<&str> {
        let deleted = self.deleted_history.as_ref()?;
        (!self.local_only()
            && Instant::now() < deleted.expires
            && deleted.path == crate::history::history_path())
        .then_some(&deleted.entry.source)
    }

    pub(crate) fn undo_history_delete(&mut self) {
        if self.pending_history_delete().is_none() {
            self.notify("撤销已过期或历史目录已切换。".into(), true);
            return;
        }
        let deleted = self
            .deleted_history
            .as_ref()
            .expect("checked history deletion");
        let index = deleted.index;
        let entry = deleted.entry.clone();
        let path = deleted.path.clone();
        self.begin_history_task(move |history| {
            let ((), cleanup) = Arc::make_mut(history)
                .try_edit(&path, |store| store.restore_entry(index, entry))?;
            Ok(HistoryTaskOutcome::Restored(cleanup))
        });
    }

    pub(crate) fn edit_history<T: Send + 'static>(
        &mut self,
        change: impl FnOnce(&mut HistoryStore) -> T + Send + 'static,
    ) {
        let path = crate::history::history_path();
        self.begin_history_task(move |history| {
            Arc::make_mut(history).edit(&path, change)?;
            Ok(HistoryTaskOutcome::Edited)
        });
    }

    #[cfg(test)]
    fn edit_history_at<T>(
        &mut self,
        path: &std::path::Path,
        change: impl FnOnce(&mut HistoryStore) -> T,
    ) -> Result<T, String> {
        self.ensure_history_loaded();
        self.flush_history()?;
        let tracked = self
            .active_run
            .as_mut()
            .filter(|run| self.history.lookup(&run.source, &run.target_lang).is_some());
        let result = Arc::make_mut(&mut self.history).edit(path, change);
        if let Some(run) = tracked
            && self.history.lookup(&run.source, &run.target_lang).is_none()
        {
            // A slower provider must not recreate an entry the user just deleted.
            run.history_removed = true;
        }
        result
    }

    fn app_event_changes_ui(&self, event: &AppEvent) -> bool {
        match event {
            AppEvent::HistoryFinished { .. } => self.history_busy,
            AppEvent::ClipboardRestored(_) => true,
            AppEvent::ModelsLoaded {
                service,
                request_id,
                ..
            } => self
                .settings_ui
                .as_ref()
                .and_then(|ui| ui.model_lists.get(service))
                .is_some_and(|list| matches!(list, ModelList::Loading(id) if id == request_id)),
            AppEvent::Selection { seq, result, .. } => match result {
                Err(selection::CaptureError::RecoveryRequired(_)) => selection::has_backup(),
                Err(selection::CaptureError::Cancelled) => false,
                _ => *seq == self.capture_seq,
            },
            AppEvent::FollowCaptured {
                result: Ok(capture),
                ..
            } if capture.warning.is_some() => true,
            AppEvent::FollowCaptured {
                result: Err(selection::CaptureError::RecoveryRequired(_)),
                ..
            } => true,
            AppEvent::FollowCaptured {
                seq,
                source_hwnd,
                result: Ok(_),
            } => {
                *seq == self.capture_seq
                    && self.can_follow_selection()
                    && trigger::window_allowed(&self.trigger_config(), *source_hwnd)
                    && platform::window_integrity_relation(*source_hwnd)
                        != platform::IntegrityRelation::ElevatedTarget
            }
            AppEvent::FollowCaptured { .. } => false,
            AppEvent::Ocr { seq, .. } | AppEvent::SnipRecognized { seq, .. } => {
                *seq == self.capture_seq
            }
            AppEvent::SnipComposed { run_id, .. } => self
                .active_run
                .as_ref()
                .is_some_and(|run| run.id == *run_id),
            AppEvent::ReplacementCaptured { seq, result, .. } => {
                *seq == self.capture_seq
                    && !matches!(result, Err(selection::CaptureError::Cancelled))
            }
            AppEvent::ReplacementFinished { seq, .. } => {
                *seq == self.capture_seq && self.replacement_writing()
            }
            AppEvent::SnipReady { seq, .. } => *seq == self.capture_seq,
            AppEvent::BackTranslation { seq, .. } => *seq == self.capture_seq,
            AppEvent::TestConnection {
                service,
                request_id,
                ..
            } => self
                .settings_ui
                .as_ref()
                .and_then(|ui| ui.tests.get(service))
                .is_some_and(|state| state.running && state.request_id == *request_id),
            AppEvent::Lexical {
                run_id,
                card,
                result,
            } => {
                if let Some(service) = card {
                    self.bubble.cards.iter().any(|candidate| {
                        candidate.service == *service
                            && candidate.run_id == *run_id
                            && candidate.reverse_lookup_pending
                    })
                } else {
                    self.active_run
                        .as_ref()
                        .is_some_and(|run| run.id == *run_id)
                        && matches!(result, Err(_) | Ok(Some(_)))
                        && (result.is_err() || self.bubble.lexical.is_none())
                }
            }
            AppEvent::Update(UpdateEvent::Progress { progress, .. })
            | AppEvent::ResidentCommand(ResidentToUi::UpdateProgress(progress)) => {
                matches!(
                    &self.update_state,
                    UpdateState::Downloading { progress: current, .. }
                        if crate::updater::format_download_status(current, false)
                            != crate::updater::format_download_status(progress, false)
                )
            }
            AppEvent::Update(_) => true,
            AppEvent::WindowProbeCountdown(_) | AppEvent::WindowProbeFinished(_) => {
                self.probe_countdown.is_some()
            }
            AppEvent::AnkiTested { .. } => self.anki_testing,
            AppEvent::AnkiSynced { .. } => self.anki_syncing,
            AppEvent::Wakeup { .. } => true,
            AppEvent::BadgeClicked(_) => self.mode == Mode::Badge,
            AppEvent::ResidentCommand(_) => true,
            AppEvent::LocalCommand(id, _) => self.local_session == Some(*id),
        }
    }

    fn check_badge_capture<T>(
        &mut self,
        seq: u64,
        result: Result<T, selection::CaptureError>,
        details: impl FnOnce(&T) -> (&str, Option<&str>),
    ) -> Result<T, selection::CaptureError> {
        if seq != self.capture_seq {
            return result;
        }
        self.selection_cancel = None;
        let Some(badge) = self.badge_capture.take() else {
            return result;
        };
        let captured = result?;
        let (text, warning) = details(&captured);
        if badge.is_current() && badge.matches_text(text) {
            return Ok(captured);
        }
        Err(match warning {
            Some(message) => selection::CaptureError::RecoveryRequired(message.to_owned()),
            None => selection::CaptureError::Cancelled,
        })
    }

    fn handle_app_event(&mut self, event: AppEvent) {
        if self.update_state.blocks_work()
            && (matches!(&event, AppEvent::Wakeup { .. } | AppEvent::BadgeClicked(_))
                || matches!(&event, AppEvent::ResidentCommand(command)
                    if !matches!(command, ResidentToUi::UpdateState { .. } | ResidentToUi::SettingsError(_) | ResidentToUi::LocalSession(_))))
        {
            return;
        }
        match event {
            AppEvent::BackTranslation {
                seq,
                request_id,
                result,
            } => {
                if seq == self.capture_seq {
                    self.finish_back_translation(request_id, result);
                }
            }
            AppEvent::ReplacementCaptured {
                seq,
                intent,
                result,
            } => {
                match self.check_badge_capture(seq, result, |capture| {
                    (&capture.text, capture.warning.as_deref())
                }) {
                    Ok(captured) if seq == self.capture_seq => {
                        self.preview_selection(captured, intent)
                    }
                    Err(selection::CaptureError::Failed(error)) if seq == self.capture_seq => {
                        self.show_selection_error(error, MinimalRetry::Reselect);
                    }
                    Err(error) => self.handle_app_event(AppEvent::Selection {
                        seq,
                        result: Err(error),
                        target: None,
                    }),
                    _ => (),
                }
            }
            AppEvent::ReplacementFinished { seq, result }
                if self
                    .selection_write_target
                    .as_ref()
                    .is_some_and(|pending| pending.writing && pending.capture_seq == seq) =>
            {
                self.finish_selection_replacement(seq, result);
            }
            AppEvent::ReplacementFinished { seq, result } => {
                if seq == self.capture_seq {
                    self.finish_replacement(result);
                }
            }
            AppEvent::HistoryFinished {
                history,
                writer,
                removed_run,
                result,
            } => {
                self.history_busy = false;
                let was_exiting = std::mem::take(&mut self.history_exit_requested);
                self.history = history;
                self.history_writer = writer;
                if let Some(run) = &mut self.active_run
                    && removed_run == Some(run.id)
                {
                    run.history_removed = true;
                }
                let exit_flushed = matches!(&result, Ok(HistoryTaskOutcome::Exit));
                let operation_error = result.as_ref().err().cloned();
                let mut close_settings = false;
                match result {
                    _ if matches!(self.history_purge, Some(HistoryPurge::Running { .. })) => {
                        self.finish_history_purge(operation_error.as_deref());
                    }
                    Ok(HistoryTaskOutcome::Exit) => (),
                    Ok(HistoryTaskOutcome::Settings) => {
                        close_settings = self.finish_settings_save();
                    }
                    Ok(HistoryTaskOutcome::Deleted {
                        index,
                        entry,
                        path,
                        cleanup,
                    }) => {
                        self.deleted_history = Some(DeletedHistory {
                            index,
                            entry,
                            path,
                            expires: Instant::now() + Duration::from_secs(5),
                        });
                        if let Err(error) = cleanup {
                            self.notify(format!("记录已删除，清理历史日志失败：{error}"), true);
                        }
                    }
                    Ok(HistoryTaskOutcome::Restored(cleanup)) => {
                        self.deleted_history = None;
                        if let Err(error) = cleanup {
                            self.notify(format!("记录已恢复，清理历史日志失败：{error}"), true);
                        }
                    }
                    Ok(HistoryTaskOutcome::Starred(starred)) => self.notify(
                        if starred {
                            "已收藏至生词本"
                        } else {
                            "已从生词本移除"
                        }
                        .into(),
                        false,
                    ),
                    Ok(HistoryTaskOutcome::Exported(path)) => {
                        self.notify(format!("已导出至 {}", path.display()), false)
                    }
                    Ok(HistoryTaskOutcome::Edited) => (),
                    Err(error) => {
                        if let Some(PendingSettings::History { prepared, .. }) =
                            &self.pending_settings
                        {
                            if *prepared {
                                self.send_resident(UiToResident::CancelHotkeys);
                            }
                            self.pending_settings = None;
                        }
                        self.close_settings_after_save = false;
                        self.quitting = false;
                        if was_exiting
                            && !matches!(self.mode, Mode::Bubble | Mode::Minimal | Mode::Settings)
                        {
                            self.show_bubble(None);
                        }
                        if let Some(ui) = &mut self.settings_ui {
                            ui.error = Some(error.clone());
                            ui.saved_at = None;
                        }
                        self.notify(error, true);
                    }
                }
                let reviews = self.enqueue_deferred_flashcard_reviews();
                if !exit_flushed {
                    self.record_finished_history();
                }
                match reviews {
                    Ok(queued) if exit_flushed => {
                        self.history_exit_ready = !queued;
                        self.quitting = true;
                    }
                    Err(error) => {
                        if exit_flushed {
                            self.quitting = false;
                            if !matches!(self.mode, Mode::Bubble | Mode::Minimal | Mode::Settings) {
                                self.show_bubble(None);
                            }
                        }
                        self.notify(
                            operation_error.map_or_else(
                                || error.clone(),
                                |operation_error| format!("{operation_error}\n{error}"),
                            ),
                            true,
                        );
                    }
                    Ok(_) if close_settings => self.close_settings(),
                    Ok(_) => (),
                }
            }
            AppEvent::ClipboardRestored(result) => {
                self.clipboard_restoring = false;
                match result {
                    Ok(()) => {
                        self.clear_clipboard_recovery_error();
                        self.notify("已恢复划词前的剪贴板，可重新划词".into(), false);
                    }
                    Err(err) => {
                        if self.mode == Mode::Minimal {
                            self.minimal.error = Some(err.clone());
                        }
                        self.notify(err, true);
                    }
                }
            }
            AppEvent::Selection {
                seq,
                result,
                target,
            } => {
                let result = self.check_badge_capture(seq, result, |capture| {
                    (&capture.text, capture.warning.as_deref())
                });
                match result {
                    // Recovery is a clipboard obligation, even when the translation
                    // request has been replaced. Never discard it with a stale result.
                    Err(selection::CaptureError::RecoveryRequired(err)) => {
                        if selection::has_backup() {
                            if seq == self.capture_seq || self.mode == Mode::Hidden {
                                self.show_selection_error(err, MinimalRetry::Recovery);
                            } else {
                                self.notify(err, true);
                            }
                        }
                    }
                    _ if seq != self.capture_seq => (),
                    Ok(captured) => {
                        let source = captured.text.clone();
                        let first_run = self.next_run_id;
                        self.selection_write_target = None;
                        self.open_with_text(captured.text, self.settings.minimal_translation);
                        if let Some(warning) = captured.warning {
                            self.notify(warning, true);
                        } else {
                            self.bind_selection_target(first_run, source, target);
                        }
                    }
                    Err(selection::CaptureError::Failed(err)) => {
                        self.show_selection_error(err, MinimalRetry::Selection);
                    }
                    Err(selection::CaptureError::Cancelled) if self.mode == Mode::Hidden => {
                        self.end_local_session();
                    }
                    Err(selection::CaptureError::Cancelled) => (),
                }
            }
            AppEvent::FollowCaptured {
                seq,
                source_hwnd,
                result,
            } => {
                if seq == self.capture_seq {
                    self.selection_cancel = None;
                }
                match result {
                    Ok(capture) => {
                        if let Some(warning) = capture.warning {
                            self.show_follow_recovery_warning(warning);
                        } else if seq == self.capture_seq {
                            self.follow_selected_text(capture.text, source_hwnd);
                        }
                    }
                    Err(selection::CaptureError::RecoveryRequired(error)) => {
                        self.show_follow_recovery_warning(error);
                    }
                    _ => (),
                }
            }
            AppEvent::Lexical {
                run_id,
                card,
                result,
            } => {
                let Some(run) = &self.active_run else {
                    return;
                };
                if let Some(service) = card {
                    let Some(c) = self.bubble.cards.iter_mut().find(|c| {
                        c.service == service && c.run_id == run_id && c.reverse_lookup_pending
                    }) else {
                        return;
                    };
                    c.reverse_lookup_pending = false;
                } else {
                    if run.id != run_id {
                        return;
                    }
                    self.lexical_handle = None;
                }
                match result {
                    Ok(Some(entry)) if card.is_none() || self.bubble.lexical.is_none() => {
                        self.merge_lexical(entry, false);
                        self.history_dirty |= !self.bubble.dirty && self.settings.history_enabled;
                        self.minimal.select_result(&self.bubble.cards);
                    }
                    Err(error) => self.notify(error, true),
                    _ => (),
                }
                self.record_finished_history();
            }
            AppEvent::Update(event) => {
                if let Some(updates) = &mut self.updates {
                    let manual = updates.manual();
                    let progress = matches!(event, UpdateEvent::Progress { .. });
                    if updates.accept(&mut self.update_state, event) {
                        if progress {
                            self.refresh_tray_state();
                        } else {
                            self.update_changed(manual);
                        }
                    }
                }
            }
            AppEvent::WindowProbeCountdown(seconds) => {
                if self.probe_countdown.is_some() {
                    self.probe_countdown = Some(seconds);
                }
            }
            AppEvent::WindowProbeFinished(result) => {
                if self.probe_countdown.take().is_some() {
                    self.probe_status = Some(result);
                }
            }
            AppEvent::AnkiTested { generation, .. } | AppEvent::AnkiSynced { generation, .. }
                if generation != self.anki_generation || self.local_only() => {}
            AppEvent::AnkiTested {
                endpoint, result, ..
            } => {
                self.anki_testing = false;
                let cfg = self.visible_anki_settings();
                if !cfg.enabled || cfg.effective_endpoint() != endpoint {
                    return;
                }
                match result {
                    Ok(info) => {
                        self.anki_status = Some((true, info.summary.clone()));
                        self.notify(info.summary.clone(), false);
                        self.anki_connection = Some(info);
                    }
                    Err(err) => {
                        self.anki_status = Some((false, err.clone()));
                        self.notify(err, true);
                    }
                }
            }
            AppEvent::AnkiSynced { result, .. } => {
                self.anki_syncing = false;
                match result {
                    Ok(summary) => {
                        let msg = summary.status_message();
                        let confirmed = summary.unconfirmed == 0;
                        self.anki_status = Some((confirmed, msg.clone()));
                        self.notify(msg, !confirmed);
                    }
                    Err(err) => {
                        self.anki_status = Some((false, err.clone()));
                        self.notify(err, true);
                    }
                }
            }
            AppEvent::SnipRecognized {
                seq,
                frame,
                recognized,
            } => {
                self.finish_snip_ocr(seq, frame, recognized);
            }
            AppEvent::SnipComposed {
                run_id,
                service,
                text,
                result,
            } => {
                self.finish_snip_overlay(run_id, service, text, result);
            }
            AppEvent::Ocr { seq, result } => {
                if seq != self.capture_seq {
                    return;
                }
                self.snip.busy = false;
                self.bubble.recognizing = false;
                self.minimal.recognizing = false;
                let result = result.and_then(|text| {
                    if text.trim().is_empty() {
                        Err("没有识别到文字，请重新框选。".into())
                    } else {
                        Ok(text)
                    }
                });
                let prefer_minimal = self.ocr_prefer_minimal.take();
                let from_clipboard = self.ocr_from_clipboard;
                let repeat = std::mem::take(&mut self.snip.repeat_pending_result);
                // A window the user already opened wins over the mode captured at snip time.
                let minimal = match self.mode {
                    Mode::Bubble => false,
                    Mode::Minimal => true,
                    _ => prefer_minimal.unwrap_or_else(|| self.settings.screenshot_minimal()),
                };
                match result {
                    Ok(text) if self.snip.text_only => {
                        self.bubble.from_ocr = true;
                        self.snip.anchor_in_place = false;
                        self.minimal.loading = false;
                        if minimal {
                            if self.mode != Mode::Minimal {
                                self.minimal_height = 108.0;
                                let min_w = self.minimal_width();
                                self.window_position = self
                                    .place_near_last_snip(min_w, self.minimal_height)
                                    .or_else(|| position_bubble(min_w, self.minimal_height));
                                self.set_mode(Mode::Minimal);
                            }
                            self.minimal.ocr_text = Some(text);
                            self.minimal.loading = false;
                        } else {
                            self.bubble.source = text;
                            self.bubble.local_ocr = true;
                            if self.mode != Mode::Bubble {
                                self.show_bubble(None);
                                if let Some(pos) = self
                                    .place_near_last_snip(self.bubble_width(), self.bubble_height)
                                {
                                    self.window_position = Some(pos);
                                }
                            }
                        }
                    }
                    Ok(text) => {
                        self.open_with_text(text, minimal);
                        self.bubble.from_ocr = true;
                    }
                    Err(err) => {
                        self.snip.anchor_in_place = false;
                        if minimal && self.mode != Mode::Minimal {
                            self.minimal_height = 96.0;
                            let min_w = self.minimal_width();
                            self.window_position = self
                                .place_near_last_snip(min_w, self.minimal_height)
                                .or_else(|| position_bubble(min_w, self.minimal_height));
                            self.set_mode(Mode::Minimal);
                        } else if self.mode == Mode::Hidden {
                            self.show_bubble(Some(String::new()));
                        }
                        self.minimal.loading = false;
                        self.minimal.error = Some(err);
                        self.minimal.retry = if from_clipboard {
                            MinimalRetry::ClipboardImage
                        } else {
                            MinimalRetry::Snip
                        };
                    }
                }
                if repeat {
                    let (width, height) = match self.mode {
                        Mode::Minimal => (self.minimal_width(), self.minimal_height),
                        Mode::Bubble => (self.bubble_width(), self.bubble_height),
                        _ => (0., 0.),
                    };
                    if width > 0.
                        && let Some(pos) = self.place_near_last_snip(width, height)
                    {
                        self.window_position = Some(pos);
                    }
                }
            }
            AppEvent::SnipReady { seq, result } => {
                if seq != self.capture_seq {
                    return;
                }
                match result {
                    Ok(shot) => {
                        self.snip.screenshot = Some(shot);
                        self.snip.start = None;
                        self.snip.current = None;
                        self.snip.busy = false;
                        self.set_mode(Mode::Snip);
                    }
                    Err(err) => {
                        self.show_bubble(Some(String::new()));
                        self.notify(err, true);
                    }
                }
            }
            AppEvent::Wakeup { open_settings } => {
                if open_settings {
                    self.open_settings();
                } else {
                    self.show_bubble(None);
                }
            }
            AppEvent::BadgeClicked(click) => self.handle_badge_click(click),
            AppEvent::LocalCommand(id, command) => {
                if self.local_session == Some(id) {
                    self.handle_app_event(AppEvent::ResidentCommand(command));
                }
            }
            AppEvent::ResidentCommand(command) => match command {
                ResidentToUi::OpenPanel => self.show_bubble(None),
                ResidentToUi::LocalSession(session) => self.set_local_session(session),
                ResidentToUi::TogglePanel => self.toggle_panel_from_tray(),
                ResidentToUi::OpenSettings => self.open_settings(),
                ResidentToUi::OpenSettingsAbout => self.tray_update_action(),
                ResidentToUi::CaptureSelection(None) => self.capture_selection(),
                ResidentToUi::CaptureSelection(Some(selection)) => {
                    if selection.is_current() {
                        self.start_selection_capture(
                            selection.source_hwnd,
                            Some(selection),
                            SelectionIntent::Translate,
                        );
                    } else if selection.source_pid == std::process::id()
                        && selection.source_hwnd == platform::foreground_window()
                    {
                        self.capture_selection();
                    }
                }
                ResidentToUi::ReplaceSelection(selection) => {
                    if selection.is_current() {
                        self.start_selection_capture(
                            selection.source_hwnd,
                            Some(selection),
                            SelectionIntent::Replace,
                        );
                    }
                }
                ResidentToUi::TranslateBadge(selection) => {
                    self.handle_badge_selection(selection, SelectionIntent::Translate)
                }
                ResidentToUi::PolishBadge(selection) => {
                    self.handle_badge_selection(selection, SelectionIntent::Polish)
                }
                ResidentToUi::ReplaceBadge(selection) => {
                    self.handle_badge_selection(selection, SelectionIntent::Replace)
                }
                ResidentToUi::CustomizeBadge => {
                    self.open_settings();
                    if let Some(ui) = &mut self.settings_ui {
                        ui.tab = SettingsTab::Selection;
                    }
                }
                ResidentToUi::StartSnip => self.begin_snip(),
                ResidentToUi::RestoreSnip(region) if self.local_only() => {
                    self.previous_snip_region = Some(region);
                }
                ResidentToUi::RestoreSnip(region) => self.last_snip_region = Some(region),
                ResidentToUi::TranslateClipboard => self.translate_clipboard(),
                ResidentToUi::ToggleMinimal => self.toggle_minimal(),
                ResidentToUi::FollowSelection { text, source_hwnd } => {
                    self.follow_selected_text(text, source_hwnd)
                }
                ResidentToUi::FollowCapture { source_hwnd } => {
                    self.capture_follow_selection_from(source_hwnd)
                }
                ResidentToUi::DismissBadge if self.mode == Mode::Hidden => {
                    self.request_hide();
                    self.prewarm_engines();
                }
                ResidentToUi::DismissBadge => self.request_hide(),
                ResidentToUi::TogglePinFollow => self.toggle_pin_follow_selection(),
                ResidentToUi::SettingsError(error) => {
                    if let Some(ui) = &mut self.settings_ui {
                        ui.error = Some(error.clone());
                        ui.saved_at = None;
                    }
                    self.notify(error, true);
                }
                ResidentToUi::AutostartError(error) => {
                    self.autostart_error = Some(error.clone());
                    self.notify(error, true);
                }
                ResidentToUi::HotkeysPrepared(result) => self.finish_hotkey_change(result),
                ResidentToUi::HotkeyErrors(errors) => {
                    if self.hotkey_errors != errors {
                        if let Some(warning) = errors.first() {
                            self.notify(warning.clone(), true);
                        } else if self.notice.as_ref().is_some_and(|notice| {
                            notice.error && self.hotkey_errors.contains(&notice.text)
                        }) {
                            self.notice = None;
                        }
                        self.hotkey_errors = errors;
                    }
                }
                ResidentToUi::SelectionPaused(paused) => {
                    self.selection_paused = paused;
                    if let Some(trigger) = &self.trigger_handle {
                        trigger.update_config(self.trigger_config());
                    }
                    self.refresh_tray_state();
                    self.wake.send();
                }
                ResidentToUi::UpdateState { state, manual } => {
                    if !matches!(self.update_state, UpdateState::SavingHistory { .. }) {
                        self.update_state = *state;
                        self.update_changed(manual);
                    }
                }
                ResidentToUi::UpdateProgress(progress) => {
                    if let UpdateState::Downloading {
                        progress: current, ..
                    } = &mut self.update_state
                    {
                        *current = progress;
                    }
                }
                ResidentToUi::Shutdown => self.request_exit(),
            },
            AppEvent::ModelsLoaded {
                service,
                request_id,
                result,
            } => {
                if let Some(list) = self
                    .settings_ui
                    .as_mut()
                    .and_then(|ui| ui.model_lists.get_mut(&service))
                    && matches!(list, ModelList::Loading(id) if *id == request_id)
                {
                    *list = match result {
                        Ok(models) => ModelList::Ready(models.into()),
                        Err(error) => ModelList::Failed(error),
                    };
                }
            }
            AppEvent::TestConnection {
                service,
                request_id,
                result,
            } => {
                if let Some(state) = self
                    .settings_ui
                    .as_mut()
                    .and_then(|ui| ui.tests.get_mut(&service))
                    && state.request_id == request_id
                {
                    state.running = false;
                    match result {
                        Ok(text) => {
                            state.ok = true;
                            let text = text.trim();
                            state.message = if text.is_empty() {
                                "连接成功".into()
                            } else {
                                format!("连接成功：{}", truncate(text, 24))
                            };
                        }
                        Err(err) => {
                            state.ok = false;
                            state.message = if err.is_skip() {
                                "服务没有返回测试译文。".into()
                            } else {
                                err.user_message()
                            };
                        }
                    }
                }
            }
        }
    }

    pub fn notify(&mut self, text: String, error: bool) {
        self.notice = Some(Notice {
            text,
            error,
            expires: Instant::now() + Duration::from_secs(5),
        });
    }

    pub(crate) fn copy_text(&mut self, text: &str, button: Option<&str>) -> bool {
        let result = arboard::Clipboard::new()
            .and_then(|mut clipboard| clipboard.set_text(text))
            .map_err(|error| error.to_string());
        self.finish_copy(button, result)
    }

    fn finish_copy(&mut self, button: Option<&str>, result: Result<(), String>) -> bool {
        if let Err(error) = result {
            self.failed_copy_button = button.map(str::to_owned);
            if let Some(id) = button {
                self.copied_until.remove(id);
            }
            self.copy_notice = Some(Notice {
                text: format!("复制失败 · 重试（{error}）"),
                error: true,
                expires: Instant::now() + Duration::from_secs(5),
            });
            return false;
        }
        self.failed_copy_button = None;
        if let Some(id) = button {
            self.copy_notice = None;
            self.copied_until
                .insert(id.to_owned(), Instant::now() + Duration::from_millis(1200));
        } else {
            self.copy_notice = Some(Notice {
                text: "已复制".into(),
                error: false,
                expires: Instant::now() + Duration::from_secs(2),
            });
        }
        true
    }

    pub(crate) fn copy_feedback_active(&self, id: &str) -> bool {
        self.copied_until
            .get(id)
            .is_some_and(|until| *until > Instant::now())
    }

    pub(crate) fn copy_failed(&self, id: &str) -> bool {
        self.failed_copy_button.as_deref() == Some(id)
            && self
                .copy_notice
                .as_ref()
                .is_some_and(|notice| notice.expires > Instant::now())
    }

    fn clear_copy_feedback(&mut self) {
        self.copied_until.clear();
        self.copy_notice = None;
        self.failed_copy_button = None;
    }

    fn expire_copy_feedback(&mut self, now: Instant) -> bool {
        let count = self.copied_until.len();
        self.copied_until.retain(|_, until| *until > now);
        let expired = self
            .copy_notice
            .as_ref()
            .is_some_and(|notice| notice.expires <= now);
        if expired {
            self.copy_notice = None;
            self.failed_copy_button = None;
        }
        expired || self.copied_until.len() != count
    }

    pub fn recover_clipboard(&mut self) {
        if self.clipboard_restoring {
            return;
        }
        self.clipboard_restoring = true;
        let owner = self.tray_popup_hwnd;
        let expected = selection::ClipboardStamp::current();
        let tx = self.event_tx.clone();
        let wake = self.wake.clone();
        std::thread::spawn(move || {
            let _ = tx.send(AppEvent::ClipboardRestored(selection::recover_backup(
                owner, expected,
            )));
            wake.send();
        });
    }

    pub fn begin_snip(&mut self) {
        self.begin_snip_with_mode(false);
    }

    fn begin_snip_with_mode(&mut self, text_only: bool) {
        if self.update_state.blocks_work() || self.history_exit_ready {
            return;
        }
        self.snip.text_only = text_only;
        self.suspend_settings();
        let was_visible = self.mode != Mode::Hidden;
        self.snip.return_mode = if self.mode == Mode::Bubble {
            Mode::Bubble
        } else {
            Mode::Hidden
        };
        self.snip.anchor_in_place = false;
        self.remember_foreground();
        if was_visible {
            // Hide our own overlay without reordering other app windows so the
            // screenshot shows exactly what was behind Glosyn.
            self.suppress_focus_restore_once = true;
            self.hide_for_snip();
        }
        let seq = self.next_capture_seq();
        self.snip.busy = true;
        self.snip.pending_capture = Some((seq, was_visible));
        self.wake.send();
    }

    pub(crate) fn capture_after_hide(&mut self) {
        if let Some((seq, region, was_visible)) = self.snip.pending_repeat.take() {
            self.snip.repeat_pending_result = true;
            self.snip.origin = (
                region.monitor_x.saturating_add(region.crop.0 as i32),
                region.monitor_y.saturating_add(region.crop.1 as i32),
            );
            let tx = self.event_sender();
            let wake_ctx = self.wake.clone();
            let ocr_lang = self.settings.ocr_language.clone();
            std::thread::spawn(move || {
                if was_visible {
                    let _ = unsafe { windows::Win32::Graphics::Dwm::DwmFlush() };
                }
                let event = match recapture_snip_region(&region) {
                    Ok(image) => snip::recognize(seq, crate::ocr::bgra_frame(image), &ocr_lang),
                    Err(error) => AppEvent::Ocr {
                        seq,
                        result: Err(error),
                    },
                };
                let _ = tx.send(event);
                wake_ctx.send();
            });
            return;
        }
        let Some((seq, was_visible)) = self.snip.pending_capture.take() else {
            return;
        };
        let tx = self.event_tx.clone();
        let wake_ctx = self.wake.clone();
        std::thread::spawn(move || {
            let ready = if was_visible {
                unsafe { windows::Win32::Graphics::Dwm::DwmFlush() }
                    .map_err(|e| format!("等待窗口隐藏失败：{e}"))
            } else {
                Ok(())
            };
            let _ = tx.send(AppEvent::SnipReady {
                seq,
                result: ready.and_then(|()| screen::capture_at_cursor()),
            });
            wake_ctx.send();
        });
    }

    fn capture_selection(&mut self) {
        // Resolve before hiding; our panel can leave Windows with no foreground.
        let mut target = platform::foreground_window();
        if target == 0 || platform::window_process_id(target) == std::process::id() {
            target = self.previous_foreground;
        }
        self.start_selection_capture(target, None, SelectionIntent::Translate);
    }

    fn capture_selection_from(&mut self, source_hwnd: isize) {
        let cfg = self.trigger_config();
        if cfg.paused
            || !cfg.double_ctrl
            || platform::foreground_window() != source_hwnd
            || !trigger::window_allowed(&cfg, source_hwnd)
        {
            return;
        }
        self.start_selection_capture(source_hwnd, None, SelectionIntent::Translate);
    }

    fn bind_selection_target(
        &mut self,
        first_run: u64,
        source: String,
        target: Option<selection::replacement::Target>,
    ) {
        if let (Some(target), Some(run)) = (target, self.active_run.as_ref())
            && run.id >= first_run
            && run.source == source.trim()
            && !selection::has_backup()
            && !self.local_only()
            && self.active_replacement_policy() != config::ReplacementPolicy::CopyOnly
        {
            self.selection_write_target = Some(SelectionWriteTarget {
                capture_seq: self.capture_seq,
                run_id: run.id,
                source,
                target: Some(target),
                writing: false,
            });
        }
    }

    fn has_selection_write_target(&self) -> bool {
        !self.quitting
            && !self.local_only()
            && !self.bubble.from_ocr
            && self.active_replacement_policy() != config::ReplacementPolicy::CopyOnly
            && matches!(self.mode, Mode::Bubble | Mode::Minimal)
            && !self.bubble.dirty
            && !self.bubble.composing
            && !self.replacing()
            && !self.clipboard_restoring
            && self.selection_write_target.as_ref().is_some_and(|pending| {
                pending.capture_seq == self.capture_seq
                    && pending.target.is_some()
                    && !pending.writing
                    && pending.source.trim() == self.bubble.source.trim()
                    && !selection::has_backup()
                    && self.active_run.as_ref().is_some_and(|run| {
                        run.id == pending.run_id && run.source == self.bubble.source
                    })
            })
    }

    pub fn can_replace_selection_candidate(
        &self,
        service: Service,
        run_id: u64,
        value: &str,
    ) -> bool {
        self.selection_replacement_candidate(service, run_id)
            .as_deref()
            == Some(value)
    }

    pub fn selection_replacement_candidate(&self, service: Service, run_id: u64) -> Option<String> {
        if !self.has_selection_write_target() {
            return None;
        }
        self.selection_candidate_text(service, run_id)
    }

    pub fn replace_selection_candidate(&mut self, service: Service, run_id: u64, value: String) {
        if !self.can_replace_selection_candidate(service, run_id, &value) {
            return;
        }
        let Some(mut pending) = self.selection_write_target.take() else {
            return;
        };
        let Some(mut target) = pending.target.take() else {
            return;
        };
        if !target.accept_current_input() {
            self.notify("原选区或输入状态已变化，请重新选中原文。".into(), true);
            return;
        }
        pending.writing = true;
        let seq = pending.capture_seq;
        self.selection_write_target = Some(pending);
        let preview = platform::main_window();
        if preview == 0 {
            self.selection_write_target = None;
            self.notify("无法确认预览窗口，请复制译文。".into(), true);
            return;
        }
        let cancelled = selection::CaptureCancellation::default();
        self.selection_cancel = Some(cancelled.clone());
        let tx = self.event_sender();
        let wake = self.wake.clone();
        std::thread::spawn(move || {
            let result = target.write(&value, preview, &cancelled);
            let _ = tx.send(AppEvent::ReplacementFinished { seq, result });
            wake.send();
        });
    }

    fn finish_selection_replacement(
        &mut self,
        seq: u64,
        result: Result<selection::replacement::WriteResult, &'static str>,
    ) {
        self.selection_cancel = None;
        if !self
            .selection_write_target
            .as_ref()
            .is_some_and(|pending| pending.writing && pending.capture_seq == seq)
        {
            return;
        }
        self.selection_write_target = None;
        if seq != self.capture_seq {
            return;
        }
        match result {
            Ok(write) if write.warning.is_some() => {
                self.notify(write.warning.unwrap(), true);
            }
            Ok(_) => {
                self.suppress_focus_restore_once = true;
                self.request_hide();
            }
            Err(error) => self.notify(error.into(), true),
        }
    }

    fn capture_follow_selection_from(&mut self, source_hwnd: isize) {
        let cfg = self.trigger_config();
        if !self.can_follow_selection()
            || !cfg.selection_badge_ibeam
            || platform::foreground_window() != source_hwnd
            || !trigger::window_allowed(&cfg, source_hwnd)
            || platform::window_integrity_relation(source_hwnd)
                == platform::IntegrityRelation::ElevatedTarget
        {
            return;
        }
        let seq = self.next_capture_seq();
        let cancelled = selection::CaptureCancellation::default();
        self.selection_cancel = Some(cancelled.clone());
        let clipboard_owner = self.tray_popup_hwnd;
        let tx = self.event_tx.clone();
        let wake = self.wake.clone();
        std::thread::spawn(move || {
            let result = selection::capture_for_follow(source_hwnd, clipboard_owner, &cancelled);
            let _ = tx.send(AppEvent::FollowCaptured {
                seq,
                source_hwnd,
                result,
            });
            wake.send();
        });
    }

    fn start_selection_capture(
        &mut self,
        target: isize,
        badge: Option<BadgeSelection>,
        intent: SelectionIntent,
    ) {
        if self.replacement_writing() {
            return;
        }
        let preview = intent != SelectionIntent::Translate && !self.local_only();
        if preview {
            if !trigger::window_allowed(&self.trigger_config(), target) {
                return;
            }
            self.restore_focus = false;
        }
        self.suspend_settings();
        let seq = self.next_capture_seq();
        self.badge_capture = badge.clone();
        if target != 0 && platform::window_process_id(target) != std::process::id() {
            self.previous_foreground = target;
        }
        if self.mode != Mode::Hidden {
            self.set_mode(Mode::Hidden);
        }
        let cancelled = selection::CaptureCancellation::default();
        self.selection_cancel = Some(cancelled.clone());
        let clipboard_owner = self.tray_popup_hwnd;
        let epoch = trigger::foreground_epoch();
        let tx = self.event_tx.clone();
        let wake_ctx = self.wake.clone();
        std::thread::spawn(move || {
            let captured = match badge {
                Some(selection) if selection.cursor.is_some() => {
                    selection::replacement::capture_badge(&selection, clipboard_owner, &cancelled)
                }
                Some(selection) if !selection.is_current() => {
                    Err(selection::CaptureError::Cancelled)
                }
                _ => selection::replacement::capture(target, clipboard_owner, epoch, &cancelled),
            };
            if preview {
                let _ = tx.send(AppEvent::ReplacementCaptured {
                    seq,
                    intent,
                    result: captured,
                });
                wake_ctx.send();
                return;
            }
            let (result, write_target) = match captured {
                Ok(captured) => {
                    let write_target = captured.target;
                    (
                        Ok(selection::CaptureResult {
                            text: captured.text,
                            warning: captured.warning,
                        }),
                        write_target,
                    )
                }
                Err(error) => (Err(error), None),
            };
            let _ = tx.send(AppEvent::Selection {
                seq,
                result,
                target: write_target,
            });
            wake_ctx.send();
        });
    }

    fn show_selection_error(&mut self, err: String, retry: MinimalRetry) {
        self.notice = None;
        if self.settings.minimal_translation {
            self.try_clear_bubble();
            self.minimal = MinimalState {
                error: Some(err),
                retry,
                ..Default::default()
            };
            self.minimal_height = 96.0;
            let min_w = self.minimal_width();
            self.window_position = position_bubble(min_w, self.minimal_height);
            self.set_mode(Mode::Minimal);
        } else {
            self.show_bubble(Some(String::new()));
            self.notify(err, true);
        }
    }

    fn show_follow_recovery_warning(&mut self, error: String) {
        if self.mode == Mode::Hidden {
            self.show_selection_error(error, MinimalRetry::Recovery);
        } else {
            self.notify(error, true);
        }
    }

    #[cfg(test)]
    pub(crate) fn show_clipboard_recovery_for_test(&mut self) {
        self.handle_app_event(AppEvent::Selection {
            seq: self.capture_seq,
            result: Err(selection::prepare_recovery_for_test()),
            target: None,
        });
    }

    fn toggle_minimal(&mut self) {
        if self.replacement_writing() {
            return;
        }
        let minimal = !self.settings.minimal_translation;
        if !self.save_quick_setting(|settings| settings.minimal_translation = minimal) {
            return;
        }
        let status = if self.settings.minimal_translation {
            "已切换为默认极简浮窗模式"
        } else {
            "已切换为默认完整面板模式"
        };
        self.notify(status.into(), false);

        if self.mode == Mode::Minimal && !self.settings.minimal_translation {
            self.expand_minimal_to_bubble();
        } else if self.mode == Mode::Bubble
            && self.settings.minimal_translation
            && (!self.bubble.cards.is_empty() || self.bubble.recognizing)
        {
            self.collapse_bubble_to_minimal();
        }
    }

    pub fn close_panel(&mut self) {
        match self.mode {
            Mode::Snip => self.cancel_snip(),
            Mode::Settings
                if self
                    .settings_ui
                    .as_ref()
                    .is_some_and(|s| s.has_unsaved_changes()) =>
            {
                if let Some(s) = &mut self.settings_ui {
                    s.confirm_discard = true;
                }
            }
            Mode::Settings => self.close_settings(),
            Mode::WhatsNew => self.dismiss_whats_new(),
            _ => self.request_hide(),
        }
    }

    pub fn submit(&mut self) {
        if self.replacement_writing() {
            return;
        }
        let mut polish = self.replacement_polishing();
        let replacing = self.replacing();
        if !replacing && !self.bubble.local_ocr {
            let chain = crate::slash::parse_chain(&self.bubble.source, &self.settings);
            if chain.matched {
                if chain.too_deep {
                    self.notify(
                        format!(
                            "快捷指令链过长（最多连续组合 {} 项），请精简后重试。",
                            crate::slash::MAX_CHAIN_DEPTH
                        ),
                        true,
                    );
                    self.bubble.last_edit = None;
                    return;
                }
                if let Some(action) = chain.action {
                    self.run_slash_action(action);
                    return;
                }
                let chain_target = chain.target_lang;
                let chain_style = chain.style;
                let chain_polish = chain.polish;
                let remainder = chain.remainder.to_owned();
                if chain_polish {
                    let has_polish = self
                        .settings
                        .services
                        .enabled
                        .iter()
                        .filter_map(|id| self.settings.services.resolve(id))
                        .any(Service::supports_polish);
                    if !has_polish {
                        self.notify(
                            "同语种润色需要启用至少一个支持润色的翻译服务（如 Bilibili 或大模型）。"
                                .into(),
                            true,
                        );
                        self.bubble.last_edit = None;
                        return;
                    }
                    if remainder.is_empty() {
                        self.notify(
                            "请在 /polish 后输入要润色的文本（例如：/polish 请润色这句话）。"
                                .into(),
                            false,
                        );
                        self.bubble.last_edit = None;
                        return;
                    }
                }
                if !remainder.is_empty() {
                    if !self.translation_change_allowed() {
                        return;
                    }
                    if let Err(error) = self.enqueue_history() {
                        self.notify(error, true);
                        return;
                    }
                }
                let mut notes = Vec::new();
                if let Some((code, label)) = chain_target {
                    self.bubble.target_lang = code.into();
                    self.bubble.target_lang_manual = code != "auto";
                    notes.push(format!("目标语言：{label}"));
                }
                if let Some((code, label)) = chain_style {
                    self.bubble.llm_profile_override = (self.bubble.active_scene.is_some()
                        || code != self.settings.llm_profile)
                        .then_some(code);
                    notes.push(format!("风格：{label}"));
                }
                self.bubble.source = remainder;
                self.bubble.dirty = !self.bubble.source.is_empty();
                if chain_polish {
                    polish = true;
                    if chain_target.is_none() {
                        self.bubble.target_lang = self.polish_language();
                        self.bubble.target_lang_manual = true;
                    }
                }
                if self.bubble.source.is_empty() {
                    if !notes.is_empty() {
                        self.notify(format!("已切换 {}", notes.join(" · ")), false);
                    }
                    return;
                }
            }
        }
        let intent = if !self.bubble.dirty && self.bubble.cards.iter().all(CardState::is_terminal) {
            TranslationIntent::Refresh
        } else {
            TranslationIntent::Submit
        };
        self.resubmit_translation(polish, intent);
    }

    fn resubmit_translation(&mut self, polish: bool, intent: TranslationIntent) {
        let preview = self.take_preview();
        self.translate_text(
            self.bubble.source.clone(),
            self.bubble.source_lang.clone(),
            self.bubble.target_lang.clone(),
            intent,
            polish,
            preview.is_some(),
        );
        if let Some(preview) = preview {
            self.resume_preview(preview);
        }
    }

    pub fn apply_slash_suggestion(&mut self, trigger: &str, takes_text: bool) {
        if !takes_text {
            if let Some(crate::slash::SlashCommand::Action(action)) =
                crate::slash::parse(trigger, &self.settings)
            {
                self.run_slash_action(action);
            }
            return;
        }
        self.on_source_edited(format!("{trigger} "));
        self.bubble.last_edit = None;
        self.bubble.focus_composer = true;
    }

    fn run_slash_action(&mut self, action: crate::slash::SlashAction) {
        if self.local_only()
            && matches!(
                action,
                crate::slash::SlashAction::Flash | crate::slash::SlashAction::Anki
            )
        {
            self.notify("本次仅本机，已暂停生词本与 Anki。".into(), false);
            return;
        }
        let missing = match action {
            crate::slash::SlashAction::Flash if !self.settings.context_vocab_enabled => {
                Some(SettingsTarget::Vocabulary)
            }
            crate::slash::SlashAction::Anki if !self.settings.anki.enabled => {
                Some(SettingsTarget::Anki)
            }
            _ => None,
        };
        self.bubble.last_edit = None;
        if let Some(target) = missing {
            if action == crate::slash::SlashAction::Anki {
                self.bubble.source.clear();
                self.bubble.dirty = false;
            }
            self.open_settings();
            if let Some(ui) = &mut self.settings_ui {
                ui.locate(target);
            }
            return;
        }
        self.bubble.source.clear();
        self.bubble.dirty = false;
        match action {
            crate::slash::SlashAction::Snip => self.begin_snip_with_mode(false),
            crate::slash::SlashAction::Ocr => self.begin_snip_with_mode(true),
            crate::slash::SlashAction::Flash => {
                self.ensure_history_loaded();
                self.bubble.show_history = true;
                self.bubble.history_starred_only = true;
                if self.flashcard_deck(1).is_empty() {
                    self.notify(
                        "生词本暂无收藏词条，先收藏词条后再开始闪卡抽查".into(),
                        false,
                    );
                } else {
                    self.bubble.pending_flashcard = true;
                }
            }
            crate::slash::SlashAction::Anki => self.sync_vocabulary_anki(),
            crate::slash::SlashAction::Settings => self.open_settings(),
            crate::slash::SlashAction::Clear => {
                self.try_clear_bubble();
            }
        }
    }

    pub(crate) fn ocr_retry_label(&self) -> Option<&'static str> {
        match self.minimal.retry {
            MinimalRetry::Snip if self.snip.text_only => Some("重选提字"),
            MinimalRetry::Snip if self.local_only() => Some("重选查词"),
            MinimalRetry::Snip => Some("重选翻译"),
            MinimalRetry::ClipboardImage => Some("重读剪贴板图片"),
            _ => None,
        }
    }

    pub fn can_retry_minimal(&self) -> bool {
        match self.minimal.retry {
            MinimalRetry::Recovery | MinimalRetry::Reselect => false,
            MinimalRetry::Selection => !selection::has_backup(),
            MinimalRetry::Snip | MinimalRetry::Translate | MinimalRetry::ClipboardImage => true,
        }
    }

    pub fn retry_minimal(&mut self) {
        if !self.can_retry_minimal() {
            return;
        }
        match self.minimal.retry {
            MinimalRetry::Selection => self.capture_selection(),
            MinimalRetry::Snip => self.begin_snip_with_mode(self.snip.text_only),
            MinimalRetry::Translate => self.submit(),
            MinimalRetry::ClipboardImage => match selection::read_clipboard_image() {
                Ok(Some(image)) => self.start_ocr_from_image(image),
                Ok(None) => self.notify("剪贴板中已经没有图片。".into(), true),
                Err(err) => self.notify(err, true),
            },
            MinimalRetry::Recovery | MinimalRetry::Reselect => (),
        }
    }

    pub fn discard_clipboard_backup(&mut self) {
        selection::discard_backup();
        self.clear_clipboard_recovery_error();
        self.notify("已保留当前剪贴板，可重新划词".into(), false);
    }

    fn clear_clipboard_recovery_error(&mut self) {
        if self.minimal.retry == MinimalRetry::Recovery {
            self.minimal.error = None;
            self.minimal.retry = MinimalRetry::Selection;
        }
    }

    pub fn primary_card(&self) -> Option<&CardState> {
        CardState::primary(&self.bubble.cards, self.minimal.service)
    }

    #[cfg(test)]
    pub fn primary_text(&self) -> Option<&str> {
        if self.replacing() {
            return self.replacement_text();
        }
        self.primary_card().map(|c| c.text.as_str())
    }

    pub fn unavailable_result(&self) -> &'static str {
        if self.bubble.cards.iter().any(|c| !c.is_terminal()) {
            "译文生成中"
        } else {
            "暂无完整译文"
        }
    }

    fn current_entry(
        &self,
        source: &str,
        source_lang: &str,
        target_lang: &str,
    ) -> Option<HistoryEntry> {
        let card = self.primary_card()?;
        let phonetic = self
            .bubble
            .cards
            .iter()
            .filter_map(|c| c.dictionary.as_ref())
            .chain(self.bubble.lexical.iter())
            .chain(self.minimal.dictionary.iter())
            .flat_map(|d| [&d.us_phonetic, &d.uk_phonetic, &d.phonetic])
            .find(|s| !s.is_empty())
            .cloned()
            .unwrap_or_default();
        let context_sentence = if self.settings.context_vocab_enabled {
            self.bubble
                .cards
                .iter()
                .filter_map(|c| c.dictionary.as_ref())
                .chain(self.bubble.lexical.iter())
                .chain(self.minimal.dictionary.iter())
                .flat_map(|d| d.pos_items.iter())
                .flat_map(|p| p.senses.iter())
                .map(|s| s.example_en.trim())
                .find(|s| !s.is_empty())
                .map(|s| s.replace("<b>", "").replace("</b>", "").trim().to_owned())
                .unwrap_or_default()
        } else {
            String::new()
        };
        Some(HistoryEntry {
            source: source.into(),
            translation: card.text.clone(),
            phonetic,
            context_sentence,
            source_app: platform::process_executable_name(self.previous_foreground)
                .unwrap_or_default(),
            source_lang: source_lang.into(),
            target_lang: target_lang.into(),
            service: card.service.name(),
            ..Default::default()
        })
    }

    pub fn toggle_thinking(&mut self, service: Service) {
        let Some(card) = self
            .bubble
            .cards
            .iter_mut()
            .find(|card| card.service == service)
        else {
            return;
        };
        if card
            .thinking
            .as_deref()
            .is_none_or(|text| text.trim().is_empty())
        {
            return;
        }
        let default_expanded = !self.settings.collapse_llm_thinking;
        let current = card.thinking_expanded.unwrap_or(default_expanded);
        card.thinking_expanded = Some(!current);
    }

    pub fn choose_primary(&mut self, service: Service) {
        if self.replacement_writing()
            || (self.replacing() && !self.replacement_candidates().any(|s| s == service))
        {
            return;
        }
        if self
            .bubble
            .cards
            .iter()
            .any(|c| c.service == service && c.complete() && c.service != Service::Dictionary)
        {
            if self.minimal.service != Some(service) {
                self.clear_replacement_back_translation();
            }
            self.minimal.service = Some(service);
            self.minimal.select_result(&self.bubble.cards);
            self.history_dirty |= !self.bubble.dirty && self.settings.history_enabled;
            self.record_finished_history();
        }
    }

    pub fn minimal_text(&self) -> &str {
        self.bubble
            .cards
            .iter()
            .find(|c| Some(c.service) == self.minimal.service)
            .map_or("", |c| c.text.as_str())
    }

    pub fn reset_storage_dir_to_default(&mut self) {
        let Some(ui) = &mut self.settings_ui else {
            return;
        };
        ui.storage_draft.data_dir.clear();
    }

    pub fn open_settings(&mut self) {
        self.invalidate_capture();
        self.autostart_error = platform::check_autostart(self.settings.login_mode).err();
        if self.mode == Mode::Settings && self.settings_ui.is_some() {
            self.set_mode(Mode::Settings);
            return;
        }
        audio::stop(Some(&self.wake));
        let return_mode = if matches!(self.mode, Mode::Bubble | Mode::Minimal) {
            if let Some((x, y, _, _)) = platform::window_rect(platform::main_window()) {
                self.window_position = Some((x, y));
            }
            self.mode
        } else {
            Mode::Hidden
        };
        self.sync_system_theme();
        self.remember_foreground();
        let ui = self
            .settings_ui
            .get_or_insert_with(|| SettingsUi::new(&self.settings, &self.credentials, return_mode));
        let languages = ocr_language_options();
        ui.ocr_languages = languages.clone();
        *self.ocr_languages_cache.borrow_mut() = Some(languages);
        ui.proxy_status = crate::ui::settings_proxy_status();
        ui.return_mode = return_mode;
        self.dark = ui.draft.dark_mode.unwrap_or_else(platform::is_dark_mode);
        self.set_mode(Mode::Settings);
    }

    pub fn open_settings_about(&mut self) {
        self.open_settings();
        if let Some(ui) = &mut self.settings_ui {
            ui.tab = SettingsTab::About;
        }
    }

    fn reconfigure_updates(&mut self) {
        if let Some(updates) = &mut self.updates
            && updates.reconfigure(&mut self.update_state, &self.settings.update)
        {
            self.refresh_tray_state();
        }
    }

    fn suspend_for_install(&mut self, suspend: bool) {
        if let Some(hotkeys) = &mut self.hotkeys {
            if suspend {
                hotkeys.suspend();
            } else {
                hotkeys.resume();
                self.hotkey_errors = hotkeys.errors.clone();
            }
        }
        if let Some(trigger) = &self.trigger_handle {
            trigger.set_suspended(suspend);
        }
    }

    fn updates_allowed(&mut self) -> bool {
        if !self.local_only() {
            return true;
        }
        self.notify(session::LOCAL_UPDATE_PAUSED.into(), false);
        false
    }

    fn request_update(&mut self, request: UpdateRequest) {
        if !request.allowed_locally() && !self.updates_allowed() {
            return;
        }
        let installing = matches!(request, UpdateRequest::Install { .. });
        if installing {
            self.suspend_for_install(true);
        }
        let result = if let Some(host) = &self.ui_host {
            host.send_ui(UiToResident::Update(request)).map(|()| {
                if installing {
                    self.update_state = UpdateState::Installing;
                }
            })
        } else if let Some(updates) = &mut self.updates {
            updates.request(&mut self.update_state, request).map(|_| ())
        } else {
            Err("更新服务不可用。".into())
        };
        if let Err(error) = result {
            if installing {
                self.suspend_for_install(false);
            }
            self.show_update_error(error);
        }
        self.refresh_tray_state();
        self.wake.send();
    }

    fn show_update_error(&mut self, message: String) {
        if matches!(self.mode, Mode::Hidden | Mode::Badge) {
            self.open_settings_about();
        }
        self.notify(message, true);
    }

    fn update_changed(&mut self, manual: bool) {
        self.refresh_tray_state();
        match &self.update_state {
            UpdateState::Available(info) if manual && self.mode == Mode::Settings => {
                self.notify(format!("发现新版本 {}。", info.tag), false);
            }
            UpdateState::UpToDate { .. } if manual => {
                self.notify(
                    format!("当前已是最新版本（v{}）。", env!("CARGO_PKG_VERSION")),
                    false,
                );
            }
            UpdateState::ReadyToRestart { info, staged } if manual => {
                let action = if staged.needs_elevation {
                    "点击「重启更新」并确认管理员权限。"
                } else if self.settings.update.policy() == config::UpdatePolicy::InstallOnExit {
                    "退出时安装，也可选择「重启更新」。"
                } else {
                    "点击「重启更新」即可安装。"
                };
                self.notify(format!("{} 已下载并校验。{action}", info.tag), false);
            }
            UpdateState::Restarting => self.quitting = true,
            UpdateState::Failed {
                message,
                staged: Some(_),
                ..
            } if manual => {
                let error = message.clone();
                self.suspend_for_install(false);
                self.show_update_error(error);
            }
            UpdateState::Failed { message, .. } if manual => self.notify(message.clone(), true),
            _ => (),
        }
    }

    pub fn check_updates(&mut self) {
        if self.update_state.can_auto_check() {
            self.request_update(UpdateRequest::Check);
        }
    }

    pub fn start_update_download(&mut self, tag: &str) {
        if !self.update_state.is_busy() {
            self.request_update(UpdateRequest::Download(tag.to_owned()));
        }
    }

    pub fn cancel_update_download(&mut self) {
        if matches!(self.update_state, UpdateState::Downloading { .. }) {
            self.request_update(UpdateRequest::Cancel);
        }
    }

    pub fn retry_install_update(&mut self) {
        if !self.updates_allowed() {
            return;
        }
        if let crate::updater::UpdateState::Failed {
            info: Some(info),
            staged: Some(staged),
            ..
        } = self.update_state.clone()
        {
            self.update_state = crate::updater::UpdateState::ReadyToRestart { info, staged };
            self.apply_ready_update(false);
        }
    }

    pub fn export_diagnostics_report(&mut self) {
        match diagnostics::export_report(&self.settings, &self.hotkey_errors, &self.update_state) {
            Ok(path) => {
                platform::open_dir_and_select(&path);
                self.notify(format!("诊断报告已导出至 {}", path.display()), false);
            }
            Err(err) => self.notify(err, true),
        }
    }

    pub fn copy_diagnostics_summary(&mut self, button: &str) -> bool {
        let summary =
            diagnostics::build_summary(&self.settings, &self.hotkey_errors, &self.update_state);
        self.copy_text(&summary, Some(button))
    }

    pub fn start_window_probe(&mut self) {
        if self.probe_countdown.is_some() {
            return;
        }
        self.probe_countdown = Some(3);
        self.probe_status = None;
        let settings = self.settings.clone();
        let tx = self.event_tx.clone();
        let wake = self.wake.clone();
        std::thread::spawn(move || {
            for seconds in (0..3).rev() {
                std::thread::sleep(Duration::from_secs(1));
                if tx.send(AppEvent::WindowProbeCountdown(seconds)).is_err() {
                    return;
                }
                wake.send();
            }
            let res = diagnostics::probe_foreground_window(&settings);
            let _ = tx.send(AppEvent::WindowProbeFinished(res));
            wake.send();
        });
    }

    pub(crate) fn unfinished_work(&self) -> Option<&'static str> {
        if let Some(reason) = self.panel_blocker {
            return Some(reason);
        }
        if self
            .settings_ui
            .as_ref()
            .is_some_and(SettingsUi::has_unsaved_changes)
        {
            return Some("请先保存或放弃设置草稿。");
        }
        if !self.snip.pins.is_empty() {
            return Some("请先右键关闭桌面贴图，再重试。");
        }
        if self.replacing() || self.selection_cancel.is_some() || self.clipboard_restoring {
            return Some("请先完成或取消选区操作。");
        }
        if selection::has_backup() {
            return Some("请先恢复剪贴板备份或选择保留当前内容。");
        }
        if self.mode == Mode::Snip
            || self.snip.busy
            || self.bubble.recognizing
            || self.minimal.recognizing
        {
            return Some("请先完成截图或文字识别。");
        }
        if self.bubble.composing || (self.bubble.dirty && !self.bubble.source.trim().is_empty()) {
            return Some("请先提交或清空正在编辑的原文。");
        }
        if self.minimal.loading
            || self.lexical_handle.is_some()
            || self
                .bubble
                .cards
                .iter()
                .any(|card| !card.is_terminal() || card.reverse_lookup_pending)
        {
            return Some("请等待翻译完成或取消翻译。");
        }
        if matches!(self.pending_settings, Some(PendingSettings::Hotkeys(_)))
            || self.hotkey_recording
        {
            return Some("请等待快捷键保存完成。");
        }
        if self.history_busy || self.anki_syncing {
            return Some("请等待历史记录和学习数据保存完成。");
        }
        None
    }

    fn request_exit(&mut self) {
        if self.update_state.blocks_work() {
            let message = if matches!(self.update_state, UpdateState::SavingHistory { .. }) {
                "正在保存更新前的历史。"
            } else {
                "正在安装或验证更新。"
            };
            self.show_update_error(message.into());
            return;
        }
        if self.history_exit_ready {
            return;
        }
        if self.show_unfinished_work() {
            return;
        }
        if session::install_on_exit(&self.settings.update, &self.update_state, self.local_only())
            .is_some()
        {
            self.apply_ready_update(true);
        } else if matches!(self.update_state, UpdateState::Downloading { .. }) {
            if platform::confirm_cancel_download() {
                self.cancel_update_download();
                self.quitting = true;
            }
        } else {
            self.quitting = true;
        }
    }

    fn show_unfinished_work(&mut self) -> bool {
        let Some(reason) = self.unfinished_work() else {
            return false;
        };
        if self.panel_blocker.is_none()
            && let Some(ui) = &mut self.settings_ui
            && ui.has_unsaved_changes()
        {
            ui.confirm_discard = true;
            self.set_mode(Mode::Settings);
        } else if matches!(self.mode, Mode::Hidden | Mode::Badge) {
            self.restore_focus = false;
            self.set_mode(if self.replacing() {
                Mode::Minimal
            } else {
                Mode::Bubble
            });
        }
        self.notify(reason.into(), true);
        self.request_ui_refresh();
        true
    }

    pub fn apply_ready_update(&mut self, on_exit: bool) {
        if self.update_state.blocks_work()
            || !self.updates_allowed()
            || (on_exit
                && session::install_on_exit(
                    &self.settings.update,
                    &self.update_state,
                    self.local_only(),
                )
                .is_none())
        {
            return;
        }
        let crate::updater::UpdateState::ReadyToRestart { info, staged } =
            self.update_state.clone()
        else {
            return;
        };
        if self.show_unfinished_work() {
            return;
        }
        if let Err(error) = self.resume_previous_history() {
            self.show_update_error(error);
            return;
        }
        if !self.abort_translations() {
            return;
        }
        let barrier = match self
            .history_writer
            .as_ref()
            .map(HistoryWriter::begin_flush)
            .transpose()
        {
            Ok(barrier) => barrier,
            Err(error) => {
                self.show_update_error(format!("更新前保存历史失败：{error}"));
                return;
            }
        };
        self.update_history_flush = barrier;
        self.update_state = crate::updater::UpdateState::SavingHistory {
            info,
            staged,
            on_exit,
        };
        self.refresh_tray_state();
        self.poll_update_history();
    }

    fn poll_update_history(&mut self) {
        if !matches!(
            self.update_state,
            crate::updater::UpdateState::SavingHistory { .. }
        ) {
            return;
        }
        let result = match &self.update_history_flush {
            Some(ack) => match ack.try_recv() {
                Ok(result) => result,
                Err(std_mpsc::TryRecvError::Empty) => return,
                Err(std_mpsc::TryRecvError::Disconnected) => Err("历史写入线程异常退出。".into()),
            },
            None => Ok(()),
        };
        self.update_history_flush = None;
        let crate::updater::UpdateState::SavingHistory {
            info,
            staged,
            on_exit,
        } = self.update_state.clone()
        else {
            return;
        };
        let result = match &self.history_writer {
            Some(writer) => result.and(writer.poll(&mut self.history)),
            None => result,
        };
        let result = match (result, self.enqueue_deferred_flashcard_reviews()) {
            (Ok(()), Ok(true)) => self
                .ensure_history_writer()
                .and_then(HistoryWriter::begin_flush)
                .map(Some),
            (Ok(()), Ok(false)) => Ok(None),
            (Err(barrier_error), Err(review_error)) => {
                Err(format!("{barrier_error}\n{review_error}"))
            }
            (Err(error), _) | (_, Err(error)) => Err(error),
        };
        match result {
            Ok(None) => (),
            Ok(Some(barrier)) => {
                self.update_history_flush = Some(barrier);
                return;
            }
            Err(error) => {
                self.update_state = crate::updater::UpdateState::ReadyToRestart { info, staged };
                self.refresh_tray_state();
                self.show_update_error(format!(
                    "更新前保存历史失败，请解除文件占用后重试：{error}"
                ));
                return;
            }
        }
        let tag = info.tag.clone();
        self.update_state = UpdateState::ReadyToRestart { info, staged };
        if self.show_unfinished_work() {
            return;
        }
        let intent = if on_exit {
            InstallIntent::Exit
        } else if self.mode == Mode::Settings {
            InstallIntent::Settings
        } else {
            InstallIntent::Restart
        };
        self.request_update(UpdateRequest::Install { tag, intent });
    }

    pub fn skip_update_version(&mut self, tag: &str) {
        if self.update_state.is_busy() {
            return;
        }
        if !self.save_quick_setting(|settings| settings.update.skipped_version = tag.to_owned()) {
            return;
        }
        self.request_update(UpdateRequest::Skip(tag.to_owned()));
    }

    pub fn open_settings_for_service(&mut self, service: Service) {
        self.open_settings();
        if let Some(ui) = &mut self.settings_ui {
            ui.locate(SettingsTarget::Service(service));
        }
    }

    pub fn close_settings(&mut self) {
        self.close_settings_after_save = false;
        let return_mode = self
            .settings_ui
            .as_ref()
            .map(|ui| ui.return_mode)
            .unwrap_or(Mode::Hidden);
        self.suspend_settings();
        self.settings_ui = None;
        if matches!(return_mode, Mode::Bubble | Mode::Minimal) {
            if return_mode == Mode::Bubble {
                self.bubble.focus_composer = true;
            }
            self.set_mode(return_mode);
        } else {
            self.request_hide();
        }
    }

    pub fn cancel_settings_close(&mut self) {
        if let Some(ui) = &mut self.settings_ui
            && ui.confirm_discard
        {
            ui.confirm_discard = false;
            self.ui_dirty_pending = true;
        }
        self.wake.send();
    }

    pub fn save_and_close_settings(&mut self) {
        if self.history_busy || self.update_state.blocks_work() {
            return;
        }
        self.cancel_settings_close();
        self.close_settings_after_save = true;
        self.save_settings();
        if !self.history_busy
            && self
                .settings_ui
                .as_ref()
                .is_some_and(|s| s.error.is_none() && !s.has_unsaved_changes())
        {
            self.close_settings();
        }
    }

    pub fn save_settings(&mut self) {
        if self.pending_settings.is_some() {
            return;
        }
        if self.history_busy || self.history_exit_ready || self.update_state.blocks_work() {
            self.notify("正在保存历史，请稍候。".into(), true);
            return;
        }
        self.prepare_settings_save();
    }

    fn finish_settings_save(&mut self) -> bool {
        let Some(PendingSettings::History { save, prepared }) = self.pending_settings.take() else {
            return false;
        };
        let close = std::mem::take(&mut self.close_settings_after_save);
        if self
            .settings_ui
            .as_ref()
            .is_none_or(|ui| !save.is_current(ui))
        {
            if prepared {
                self.send_resident(UiToResident::CancelHotkeys);
            }
            self.notify("设置草稿已更改，本次未保存，请重新保存。".into(), true);
            return false;
        }
        self.commit_settings(prepared);
        close
            && self
                .settings_ui
                .as_ref()
                .is_some_and(|ui| ui.error.is_none() && !ui.has_unsaved_changes())
    }

    fn finish_hotkey_change(&mut self, result: Result<(), String>) {
        if !matches!(self.pending_settings, Some(PendingSettings::Hotkeys(_))) {
            return;
        }
        let Some(PendingSettings::Hotkeys(save)) = self.pending_settings.take() else {
            return;
        };
        let close = std::mem::take(&mut self.close_settings_after_save);
        if let Err(error) = result {
            if let Some(ui) = &mut self.settings_ui
                && save.is_current(ui)
            {
                ui.locate(SettingsTarget::Hotkeys);
                ui.error = Some(error.clone());
                ui.saved_at = None;
            }
            self.notify(error, true);
            return;
        }
        if self
            .settings_ui
            .as_ref()
            .is_none_or(|ui| !save.is_current(ui))
        {
            self.send_resident(UiToResident::CancelHotkeys);
            self.notify("设置草稿已更改，本次未保存，请重新保存。".into(), true);
            return;
        }
        if self.history_busy || self.history_exit_ready || self.update_state.blocks_work() {
            self.send_resident(UiToResident::CancelHotkeys);
            self.notify("正在保存历史，请稍后重新保存设置。".into(), true);
            return;
        }
        self.save_after_hotkeys(true);
        if self.history_busy {
            self.close_settings_after_save = close;
        } else if close
            && self
                .settings_ui
                .as_ref()
                .is_some_and(|ui| ui.error.is_none() && !ui.has_unsaved_changes())
        {
            self.close_settings();
        }
    }

    fn prepare_settings_save(&mut self) {
        let Some(ui) = &mut self.settings_ui else {
            return;
        };
        let draft = ui.draft_for_save();
        if let Some(pair) = &draft.language_pair
            && let Err(error) = pair.validate()
        {
            ui.error = Some(error);
            ui.locate(SettingsTarget::LanguagePair);
            ui.saved_at = None;
            return;
        }
        if draft.anki.enabled
            && let Err(error) = crate::anki::validate_endpoint(&draft.anki.endpoint)
        {
            ui.error = Some(error);
            ui.locate(SettingsTarget::AnkiEndpoint);
            ui.saved_at = None;
            return;
        }
        if let Err((service, err)) = draft.services.validate_models() {
            ui.error = Some(format!("{} · {err}", service.label(&draft.services)));
            ui.locate(SettingsTarget::Service(service));
            ui.saved_at = None;
            return;
        }
        if let Err(err) = validate_hotkeys(&draft) {
            ui.error = Some(err);
            ui.locate(SettingsTarget::Hotkeys);
            ui.saved_at = None;
            return;
        }

        if global_hotkeys_changed(&self.settings, &draft)
            && let Some(host) = &self.ui_host
        {
            let combos = GLOBAL_SHORTCUTS
                .iter()
                .filter_map(|(id, _, _)| draft.hotkeys.active_combo(id).map(str::to_owned))
                .collect();
            ui.recording = None;
            ui.saved_at = None;
            match host.send_ui(UiToResident::PrepareHotkeys(combos)) {
                Ok(()) => {
                    self.pending_settings =
                        Some(PendingSettings::Hotkeys(Box::new(SettingsSave::new(ui))))
                }
                Err(error) => ui.error = Some(format!("无法确认快捷键：{error}")),
            }
            return;
        }
        self.save_after_hotkeys(false);
    }

    fn save_after_hotkeys(&mut self, prepared: bool) {
        let Some(ui) = &self.settings_ui else {
            return;
        };
        let storage_changed = ui.storage_draft.normalized() != ui.original_storage;
        let needs_flush =
            storage_changed || self.settings.history_enabled != ui.draft.history_enabled;
        if needs_flush && (self.history_writer.is_some() || self.history_dirty) {
            let save = Box::new(SettingsSave::new(ui));
            self.begin_history_task(|_| Ok(HistoryTaskOutcome::Settings));
            if self.history_busy {
                self.pending_settings = Some(PendingSettings::History { save, prepared });
            } else if prepared {
                self.send_resident(UiToResident::CancelHotkeys);
            }
            return;
        }
        if storage_changed {
            self.ensure_history_loaded();
        }
        self.commit_settings(prepared);
    }

    fn commit_settings(&mut self, prepared: bool) {
        self.write_settings();
        if prepared
            && self
                .settings_ui
                .as_ref()
                .is_none_or(|ui| ui.error.is_some())
        {
            self.send_resident(UiToResident::CancelHotkeys);
        }
    }

    fn write_settings(&mut self) {
        let Some(ui) = &mut self.settings_ui else {
            return;
        };
        let draft = ui.draft_for_save();
        let next_storage = ui.storage_draft.normalized();
        let storage_changed = next_storage != ui.original_storage;
        let old_dict_dir = config::dictionary_dir();
        let old_cache_path = config::translation_cache_path();
        let previous_settings = self.settings.clone();
        let (edits, cleared) = ui.credential_changes();
        let credentials_edited = !edits.is_empty() || !cleared.is_empty();
        let mut migrated_history = None;
        let global_keys_changed = global_hotkeys_changed(&self.settings, &draft);
        if global_keys_changed && self.ui_host.is_none() {
            if self.hotkeys.is_none() {
                self.hotkeys = build_hotkeys(&self.settings);
            }
            let Some(keys) = &mut self.hotkeys else {
                ui.error = Some("无法初始化全局快捷键管理器。".into());
                ui.saved_at = None;
                return;
            };
            keys.configure(&draft, true);
            if !keys.errors.is_empty() {
                ui.error = Some(keys.errors.join(" / "));
                ui.locate(SettingsTarget::Hotkeys);
                ui.saved_at = None;
                return;
            }
        }
        let autostart_change =
            (self.settings.login_mode != draft.login_mode).then_some(draft.login_mode);
        let persist = || -> Result<(), String> {
            if storage_changed {
                migrated_history = config::save_migrated_settings(
                    &ui.original_storage,
                    &next_storage,
                    &draft,
                    &self.history,
                )?;
            } else {
                config::save(&draft)?;
            }
            Ok(())
        };
        if let Err(err) = crate::keys::save_with_edits(&edits, &cleared, || {
            platform::save_with_autostart(autostart_change, persist)
        }) {
            if autostart_change.is_some() {
                self.autostart_error = Some(err.clone());
            }
            if global_keys_changed && let Some(keys) = &mut self.hotkeys {
                keys.configure(&self.settings, true);
            }
            ui.error = Some(err);
            ui.saved_at = None;
            return;
        }
        ui.error = None;
        ui.recording = None;
        ui.manual_save = true;
        ui.confirm_discard = false;
        ui.cleared.clear();
        ui.removed_services.clear();
        ui.visible_secrets.clear();
        let next_credentials = Credentials::load(&draft.services);
        let keys_changed = credentials_changed(&self.credentials, &next_credentials);
        self.credentials = next_credentials;
        ui.creds.clear();
        ui.configured = self.credentials.configured();
        ui.saved_at = Some(Instant::now());
        ui.original_draft = draft.clone();
        ui.original_storage = next_storage.clone();
        ui.storage_draft = next_storage;
        ui.draft = draft.clone();
        if autostart_change.is_some() {
            self.autostart_error = None;
        }
        self.settings = draft;
        self.refresh_active_run_settings();
        diagnostics::set_file_logging(self.settings.diagnostics_logging);
        let cache_changed = credentials_edited
            || keys_changed
            || storage_changed
            || previous_settings.history_enabled != self.settings.history_enabled
            || previous_settings.disk_cache_enabled != self.settings.disk_cache_enabled
            || translation_settings_changed(&previous_settings, &self.settings);
        if cache_changed {
            let mut extra_paths = Vec::new();
            if storage_changed {
                extra_paths.push(old_cache_path);
            }
            self.reset_translation_cache(&extra_paths);
        }
        if self.bubble.active_scene.is_none()
            && self.bubble.llm_profile_override.as_ref() == Some(&self.settings.llm_profile)
        {
            self.bubble.llm_profile_override = None;
        }
        if !self.settings.app_scene_presets {
            self.bubble.active_scene = None;
        }

        self.reconfigure_updates();

        if storage_changed {
            if let Some(history) = migrated_history {
                self.history = Arc::new(history);
            }
            if config::dictionary_dir() != old_dict_dir {
                translate::dictionary::reload({
                    let wake = self.wake.clone();
                    move || wake.send()
                });
            }
        }
        if self.settings.service_enabled("dictionary") {
            translate::dictionary::warm_up({
                let wake = self.wake.clone();
                move || wake.send()
            });
        }
        if self.bubble.source.trim().is_empty() && !self.bubble.target_lang_manual {
            self.bubble.target_lang = self.settings.reading_language().into();
        }
        self.dark = self
            .settings
            .dark_mode
            .unwrap_or_else(platform::is_dark_mode);
        self.rebuild_hotkeys();
        if let Some(trig) = &self.trigger_handle {
            trig.update_config(self.trigger_config());
        }

        if let Some(warning) = self.hotkey_errors.first() {
            self.notify(warning.clone(), true);
        }
        self.send_resident(UiToResident::ConfigChanged);
        self.wake.send();
    }

    fn rebuild_hotkeys(&mut self) {
        if self.ui_host.is_some() {
            return;
        }
        if let Some(hotkeys) = &mut self.hotkeys {
            hotkeys.configure(&self.settings, true);
        } else {
            self.hotkeys = build_hotkeys(&self.settings);
        }
        self.hotkey_errors = self
            .hotkeys
            .as_ref()
            .map(|h| h.errors.clone())
            .unwrap_or_default();
        self.refresh_tray_state();
    }

    fn refresh_tray_state(&mut self) {
        if let Ok(mut guard) = self.tray_menu_state.lock() {
            *guard = build_tray_menu_state(
                self.hotkeys.as_ref(),
                &self.hotkey_errors,
                &self.update_state,
                self.settings.minimal_translation,
                self.selection_paused,
                self.settings.pin_follow_selection,
            );
            guard.local_only = self.local_only();
            guard.local_blocked = self.local_session_blocker().is_some();
        }
        if let Some(tray) = &self._tray {
            let ver = env!("CARGO_PKG_VERSION");
            let mut tooltip = format!("Glosyn v{ver} — 桌面翻译");
            if let Some(info) = self.update_state.available_info() {
                tooltip.push_str(&format!("\n发现新版本 {}", info.tag));
            }
            if self.selection_paused {
                tooltip.push_str("\n自动划词已暂停");
            }
            if let Some(error) = self.hotkey_errors.first() {
                tooltip.push_str(&format!("\n{error}"));
            }
            let _ = tray.set_tooltip(Some(tooltip));
        }
    }

    pub fn fetch_models(&mut self, service: Service) {
        if !self.permit_network() {
            return;
        }
        if self
            .settings_ui
            .as_ref()
            .is_none_or(|ui| matches!(ui.model_lists.get(&service), Some(ModelList::Loading(_))))
        {
            return;
        }
        let Some(runtime) = self.ensure_runtime() else {
            if let Some(ui) = &mut self.settings_ui {
                ui.model_lists
                    .insert(service, ModelList::Failed("异步运行时未就绪。".into()));
            }
            return;
        };
        let Some(ui) = &mut self.settings_ui else {
            return;
        };
        let request_id = self.next_run_id;
        self.next_run_id += 1;
        ui.model_lists
            .insert(service, ModelList::Loading(request_id));
        let draft = ui.draft.clone();
        let creds = ui.edited_credentials(&self.credentials);
        let tx = self.event_tx.clone();
        let wake = self.wake.clone();
        self.track_request(runtime.spawn(async move {
            let result = providers::list_openai_models(service, &draft, &creds).await;
            let _ = tx.send(AppEvent::ModelsLoaded {
                service,
                request_id,
                result,
            });
            wake.send();
        }));
    }

    pub fn test_service(&mut self, service: Service) {
        if !self.permit_network() {
            return;
        }
        if self.settings_ui.is_none() {
            return;
        }
        let Some(runtime) = self.ensure_runtime() else {
            if let Some(ui) = &mut self.settings_ui {
                ui.error = Some("异步运行时初始化失败，无法测试连接。".into());
            }
            return;
        };
        let Some(ui) = &mut self.settings_ui else {
            return;
        };
        let credentials = ui.edited_credentials(&self.credentials);
        let request_id = self.next_run_id;
        self.next_run_id += 1;
        ui.tests.insert(
            service,
            TestState {
                request_id,
                running: true,
                ok: false,
                message: "正在连接…".into(),
            },
        );
        let settings = ui.draft.clone();
        let tx = self.event_tx.clone();
        let wake_ctx = self.wake.clone();
        self.track_request(runtime.spawn(async move {
            let req = Request {
                text: "Hello".into(),
                source_lang: "en".into(),
                target_lang: "zh-HANS".into(),
                translation_only: false,
                polish: false,
            };
            let emit = |_, _: String| {};
            let probe = providers::translate(service, &req, &settings, &credentials, &emit);
            let result = match tokio::time::timeout(Duration::from_secs(30), probe).await {
                Ok(result) => result.map(|result| result.text),
                Err(_) => Err(TranslateError::Message(
                    "连接测试超时，请检查接口地址后重试。".into(),
                )),
            };
            let _ = tx.send(AppEvent::TestConnection {
                service,
                request_id,
                result,
            });
            wake_ctx.send();
        }));
    }

    pub(crate) fn apply_hotkey(&mut self, action: HotkeyAction) {
        // Fullscreen DND: mute non-OCR hotkeys while a fullscreen game/presentation
        // is active and Glosyn is hidden, while keeping screenshot OCR reachable.
        if action != HotkeyAction::Ocr && self.mode == Mode::Hidden && self.settings.fullscreen_dnd
        {
            let fs = platform::fullscreen_reason();
            if fs.is_busy() {
                diagnostics::info(
                    diagnostics::Category::Trigger,
                    "hotkey_blocked_fullscreen",
                    serde_json::json!({
                        "action": format!("{action:?}"),
                        "reason": fs.as_str(),
                        "exe": platform::process_executable_name(platform::foreground_window()),
                    }),
                );
                return;
            }
        }
        match action {
            HotkeyAction::Panel => {
                if self.mode == Mode::Bubble {
                    self.request_hide();
                } else {
                    self.show_bubble(None);
                }
            }
            HotkeyAction::Selection => self.capture_selection(),
            HotkeyAction::Replace => self.capture_replacement(),
            HotkeyAction::Ocr => self.begin_snip(),
            HotkeyAction::Minimal => self.toggle_minimal(),
        }
    }

    fn toggle_panel_from_tray(&mut self) {
        let recently_focused = self.last_focused
            || self
                .last_focused_at
                .is_some_and(|time| time.elapsed() < Duration::from_millis(550));
        let visible = matches!(self.mode, Mode::Bubble | Mode::Minimal);
        if visible
            && (recently_focused || self.pinned_for_follow() || !self.settings.bubble.auto_hide)
        {
            self.suppress_focus_restore_once = true;
            self.request_hide();
        } else {
            self.show_bubble(None);
        }
    }

    fn tray_update_action(&mut self) {
        if !self.updates_allowed() {
            return;
        }
        match self.update_state.clone() {
            crate::updater::UpdateState::ReadyToRestart { .. } => {
                self.apply_ready_update(false);
            }
            crate::updater::UpdateState::Failed {
                staged: Some(_), ..
            } => {
                self.open_settings_about();
                self.retry_install_update();
            }
            crate::updater::UpdateState::Available(info)
            | crate::updater::UpdateState::Failed {
                info: Some(info), ..
            } if info.asset_url.is_some() => {
                self.open_settings_about();
                self.start_update_download(&info.tag);
            }
            crate::updater::UpdateState::Idle
            | crate::updater::UpdateState::UpToDate { .. }
            | crate::updater::UpdateState::Failed { .. } => {
                self.open_settings_about();
                self.check_updates();
            }
            _ => {
                self.open_settings_about();
            }
        }
    }

    fn poll_tray(&mut self) -> bool {
        let mut handled = false;
        while let Ok(event) = self.tray_rx.try_recv() {
            if self.update_state.blocks_work() {
                continue;
            }
            handled = true;
            let action = match event {
                TrayEvent::TogglePanel => {
                    self.toggle_panel_from_tray();
                    self.wake.send();
                    continue;
                }
                TrayEvent::Action(action) => action,
            };
            match action {
                platform::TrayMenuAction::Open => {
                    self.show_bubble(None);
                    self.wake.send();
                }
                platform::TrayMenuAction::TranslateClipboard => {
                    self.translate_clipboard();
                    self.wake.send();
                }
                platform::TrayMenuAction::ToggleMinimal => {
                    self.toggle_minimal();
                    self.wake.send();
                }
                platform::TrayMenuAction::TogglePauseSelection => {
                    self.toggle_pause_selection();
                }
                platform::TrayMenuAction::ToggleLocalOnly => {
                    self.set_local_session((!self.local_only()).then(uuid::Uuid::new_v4));
                }
                platform::TrayMenuAction::TogglePinFollow => {
                    self.toggle_pin_follow_selection();
                }
                platform::TrayMenuAction::Selection => {
                    self.capture_selection();
                    self.wake.send();
                }
                platform::TrayMenuAction::Ocr => {
                    self.begin_snip();
                    self.wake.send();
                }
                platform::TrayMenuAction::Settings => {
                    self.open_settings();
                    self.wake.send();
                }
                platform::TrayMenuAction::CheckUpdate => {
                    self.tray_update_action();
                    self.wake.send();
                }
                platform::TrayMenuAction::Quit => {
                    self.request_exit();
                    self.wake.send();
                }
            }
        }
        handled
    }
}

impl GlosynApp {
    #[cfg(test)]
    pub fn drain_events(&mut self) {
        let _ = self.drain_events_with_dirty();
    }

    #[cfg(not(test))]
    pub(crate) fn drain_events(&mut self) -> DrainDirty {
        self.drain_events_with_dirty()
    }

    pub(crate) fn drain_events_with_dirty(&mut self) -> DrainDirty {
        let previous_mode = self.mode;
        let previous_revision = self.window_revision;
        let previous_theme = (
            self.dark,
            self.active_ui_scale(),
            self.settings.backdrop_style,
        );
        let previous_notice = self
            .notice
            .as_ref()
            .map(|notice| (notice.text.clone(), notice.error, notice.expires));
        let previous_selection_paused = self.selection_paused;
        let previous_pin_follow = self.settings.pin_follow_selection;
        let mut ui_dirty = std::mem::take(&mut self.ui_dirty_pending);

        let was_saving_history = matches!(
            self.update_state,
            crate::updater::UpdateState::SavingHistory { .. }
        );
        self.poll_update_history();
        ui_dirty |= was_saving_history
            && !matches!(
                self.update_state,
                crate::updater::UpdateState::SavingHistory { .. }
            );
        let history_before = Arc::clone(&self.history);
        if let Some(writer) = &self.history_writer
            && let Err(error) = writer.poll(&mut self.history)
        {
            self.notify(error, true);
            ui_dirty = true;
        }
        if !Arc::ptr_eq(&history_before, &self.history) {
            ui_dirty = true;
        }
        ui_dirty |= self.poll_tray();

        let recording = self
            .settings_ui
            .as_ref()
            .is_some_and(|ui| ui.recording.is_some());
        if recording != self.hotkey_recording {
            ui_dirty |= self.mode == Mode::Settings;
            self.hotkey_recording = recording;
            self.send_resident(UiToResident::HotkeySuspend(recording));
            if let Some(hotkeys) = &mut self.hotkeys {
                if recording {
                    hotkeys.suspend();
                } else {
                    hotkeys.resume();
                    self.hotkey_errors = hotkeys.errors.clone();
                    self.refresh_tray_state();
                }
            }
            if let Some(trig) = &self.trigger_handle {
                trig.set_suspended(recording);
            }
        }

        while let Ok(trig_ev) = self.trigger_rx.try_recv() {
            if recording || self.update_state.blocks_work() {
                continue;
            }
            match trig_ev {
                TriggerEvent::DoubleCtrl { source_hwnd } => {
                    ui_dirty = true;
                    self.capture_selection_from(source_hwnd)
                }
                TriggerEvent::HoverSelection(selection) => {
                    if self.settings.hotkeys.selection_badge
                        && !self.selection_paused
                        && !self.pin_follow_active()
                    {
                        self.place_selection_badge(selection);
                    }
                }
                TriggerEvent::FollowSelection { text, source_hwnd } => {
                    ui_dirty = true;
                    self.follow_selected_text(text, source_hwnd);
                }
                TriggerEvent::FollowSelectionCapture { source_hwnd } => {
                    self.capture_follow_selection_from(source_hwnd);
                }
                TriggerEvent::DismissBadge => {
                    if self.mode == Mode::Badge && !platform::badge_menu_active() {
                        self.request_hide();
                    }
                }
            }
        }

        if let Some(badge) = &self.badge
            && !platform::badge_menu_active()
            && (badge.should_dismiss(
                Instant::now(),
                screen::cursor_position(),
                platform::badge_menu_active() || platform::badge_hover_active(),
            ) || !badge.selection.is_current())
        {
            self.request_hide();
        }

        while let Ok(event) = self.hotkey_rx.try_recv() {
            if event.state == HotKeyState::Pressed
                && !recording
                && !self.update_state.blocks_work()
                && let Some(action) = self.hotkeys.as_ref().and_then(|h| h.action(event.id))
            {
                ui_dirty = true;
                self.apply_hotkey(action);
            }
        }

        if let Ok(event) = self.run_rx.try_recv() {
            ui_dirty |= self.run_event_changes_ui(&event);
            self.apply_run_event(event);
            while let Ok(event) = self.run_rx.try_recv() {
                ui_dirty |= self.run_event_changes_ui(&event);
                self.apply_run_event(event);
            }
            self.finish_run_events();
        }
        while let Ok(event) = self.event_rx.try_recv() {
            ui_dirty |= self.app_event_changes_ui(&event);
            self.handle_app_event(event);
        }
        self.poll_replacement();
        self.poll_snip_overlay();

        if let Some(updates) = &mut self.updates
            && updates.tick(&mut self.update_state)
        {
            self.refresh_tray_state();
            ui_dirty = true;
        }

        if let Some((due, intent)) = self.pending_translation()
            && Instant::now() >= due
        {
            ui_dirty = true;
            if intent == TranslationIntent::Submit {
                self.submit();
            } else {
                self.translate_text(
                    self.bubble.source.clone(),
                    self.bubble.source_lang.clone(),
                    self.bubble.target_lang.clone(),
                    intent,
                    self.replacement_polishing(),
                    self.replacing(),
                );
            }
        }

        ui_dirty |= self.expire_copy_feedback(Instant::now());
        if self
            .bubble
            .cleared_input
            .as_ref()
            .is_some_and(|input| input.expires <= Instant::now())
        {
            self.bubble.cleared_input = None;
            ui_dirty = true;
        }
        if self
            .purge_deadline()
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.history_purge = None;
            ui_dirty = true;
        }
        if self
            .deleted_history
            .as_ref()
            .is_some_and(|deleted| Instant::now() >= deleted.expires)
        {
            self.deleted_history = None;
            ui_dirty = true;
        }
        if self
            .term_undo
            .as_ref()
            .is_some_and(|undo| Instant::now() >= undo.expires)
        {
            self.term_undo = None;
            ui_dirty = true;
        }
        if self
            .notice
            .as_ref()
            .is_some_and(|n| Instant::now() >= n.expires)
        {
            self.notice = None;
            ui_dirty = true;
        }
        // Keep background-load warnings until a result/settings panel can display them.
        if matches!(self.mode, Mode::Bubble | Mode::Minimal | Mode::Settings)
            && self.notice.is_none()
            && let Some(warning) = audio::take_error().or_else(translate::dictionary::take_warning)
        {
            self.notify(warning, true);
            ui_dirty = true;
        }

        let geometry = self.window_revision != previous_revision;
        let theme = previous_theme.0 != self.dark
            || previous_theme.1 != self.active_ui_scale()
            || previous_theme.2 != self.settings.backdrop_style;
        let local_blocked = self.local_session_blocker().is_some();
        if let Some(connection) = &self.ui_host {
            let state = UiToResident::TraySync {
                local_blocked,
                badge_blocked: self.badge_blocked(),
                pin_follow: self.settings.pin_follow_selection,
                minimal: self.settings.minimal_translation,
                pinned: self.pinned_for_follow(),
                dark: self.dark,
            };
            if self.last_tray_sync.as_ref() != Some(&state)
                && connection.send_ui(state.clone()).is_ok()
            {
                self.last_tray_sync = Some(state);
            }
        } else if let Ok(mut tray) = self.tray_menu_state.lock() {
            tray.local_blocked = local_blocked;
        }
        DrainDirty {
            ui: ui_dirty
                || previous_mode != self.mode
                || previous_notice
                    != self
                        .notice
                        .as_ref()
                        .map(|notice| (notice.text.clone(), notice.error, notice.expires))
                || previous_selection_paused != self.selection_paused
                || previous_pin_follow != self.settings.pin_follow_selection,
            geometry,
            theme,
        }
    }

    fn translation_deadline(&self) -> Option<Instant> {
        self.bubble
            .last_edit
            .filter(|_| {
                !self.update_state.blocks_work()
                    && !self.history_busy
                    && !self.history_exit_ready
                    && self.mode == Mode::Bubble
                    && self.bubble.dirty
                    && !self.bubble.composing
                    && self.settings.auto_translate_ms > 0
                    && self.can_resubmit_source()
            })
            .map(|t| t + Duration::from_millis(self.settings.auto_translate_ms))
    }

    fn pending_translation(&self) -> Option<(Instant, TranslationIntent)> {
        let submit = self.translation_deadline()?;
        if !self.bubble.local_ocr {
            let chain = crate::slash::parse_chain(&self.bubble.source, &self.settings);
            if chain.matched {
                if chain.action.is_some() {
                    return None;
                }
                return Some((submit, TranslationIntent::Submit));
            }
        }
        if !self.local_only()
            && self.active_run.is_none()
            && Instant::now() < submit
            && (self.settings.history_enabled || self.settings.service_enabled("dictionary"))
        {
            let local = self.bubble.last_edit? + LOCAL_PREVIEW_DELAY;
            if local < submit {
                return Some((local, TranslationIntent::LocalPreview));
            }
        }
        Some((submit, TranslationIntent::Submit))
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        let debounce = self.pending_translation().map(|(due, _)| due);
        let badge = (self.mode == Mode::Badge).then(|| Instant::now() + Duration::from_millis(90));
        [
            self.updates
                .as_ref()
                .and_then(|updates| updates.delay(&self.update_state))
                .map(|delay| Instant::now() + delay),
            debounce,
            badge,
            self.notice.as_ref().map(|n| n.expires),
            self.term_undo.as_ref().map(|undo| undo.expires),
            self.bubble
                .cleared_input
                .as_ref()
                .map(|input| input.expires),
            self.deleted_history.as_ref().map(|deleted| deleted.expires),
            self.purge_deadline(),
            self.copy_notice.as_ref().map(|notice| notice.expires),
            self.copied_until.values().copied().min(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    pub(crate) fn request_ui_refresh(&mut self) {
        self.ui_dirty_pending = true;
        self.wake.send();
    }

    pub fn activation_changed(&mut self, focused: bool) {
        if self.last_focused != focused {
            self.request_ui_refresh();
        }
        if !focused && self.mode == Mode::Snip {
            self.cancel_snip();
            self.last_focused = false;
            return;
        }
        if !focused && self.last_focused {
            if self.replacement_writing() {
                self.last_focused = false;
                return;
            }
            self.selection_write_target = None;
            if self.mode == Mode::Minimal && self.replacing() {
                self.blur_replacement();
                self.last_focused = false;
                return;
            }
        }
        if focused {
            self.last_focused_at = Some(Instant::now());
            if self.mode == Mode::Settings
                && !self.last_focused
                && let Some(ui) = &mut self.settings_ui
            {
                ui.startup_disabled = platform::windows_startup_disabled();
            }
        } else if self.mode == Mode::Settings
            && let Some(ui) = &mut self.settings_ui
            && ui.recording.take().is_some()
        {
            self.wake.send();
        }
        let transient = (self.mode == Mode::Bubble && !self.bubble.pinned)
            || (self.mode == Mode::Minimal && !self.minimal.pinned);
        if !focused
            && self.last_focused
            && transient
            && self.settings.bubble.auto_hide
            && !selection::has_backup()
        {
            self.suppress_focus_restore_once = true;
            self.request_hide();
        }
        self.last_focused = focused;
    }
}

fn release_from_version(
    updated_from: Option<&str>,
    last_seen: &str,
    current: &str,
) -> Option<String> {
    if let Some(from) = updated_from.filter(|old| !same_version(old, current)) {
        return Some(from.to_owned());
    }
    let seen = last_seen.trim();
    (!seen.is_empty() && !same_version(seen, current)).then(|| seen.to_owned())
}

fn ocr_language_options() -> Vec<(String, String)> {
    let mut out = vec![(String::new(), "自动".to_owned())];
    let installed = crate::ocr::available_languages();
    if installed.is_empty() {
        for (code, label) in config::OCR_LANGUAGE_PRESETS.iter().skip(1) {
            out.push(((*code).to_owned(), (*label).to_owned()));
        }
    } else {
        for (tag, display) in installed {
            if !out
                .iter()
                .any(|(existing, _)| existing.eq_ignore_ascii_case(&tag))
            {
                out.push((tag, display));
            }
        }
    }
    out
}

fn validate_snip_region(
    region: &LastSnipRegion,
    monitor: &screen::MonitorInfo,
) -> Result<(), String> {
    if monitor.x != region.monitor_x
        || monitor.y != region.monitor_y
        || monitor.width != region.monitor_w
        || monitor.height != region.monitor_h
        || monitor.scale != region.monitor_scale
    {
        return Err("显示器位置、分辨率或缩放已改变，请重新框选。".into());
    }
    let (x, y, width, height) = region.crop;
    if width == 0
        || height == 0
        || x.saturating_add(width) > monitor.width
        || y.saturating_add(height) > monitor.height
    {
        return Err("上次选区已超出当前屏幕范围，请重新框选。".into());
    }
    Ok(())
}

fn recapture_snip_region(region: &LastSnipRegion) -> Result<screen::BgraImage, String> {
    let center_x = region.monitor_x.saturating_add(region.monitor_w as i32 / 2);
    let center_y = region.monitor_y.saturating_add(region.monitor_h as i32 / 2);
    let monitor = screen::monitor_at_point(center_x, center_y)
        .ok_or_else(|| "找不到上次截图所在的显示器，请重新框选。".to_owned())?;
    validate_snip_region(region, &monitor)?;
    let (x, y, width, height) = region.crop;
    screen::capture_region(
        monitor.x.saturating_add(x as i32),
        monitor.y.saturating_add(y as i32),
        width,
        height,
    )
}

fn load_tray_icon(dark: bool) -> Option<tray_icon::Icon> {
    let bytes: &[u8] = if dark {
        include_bytes!("../assets/tray-dark.png")
    } else {
        include_bytes!("../assets/tray-light.png")
    };
    let image = image::load_from_memory(bytes)
        .ok()?
        .resize_exact(32, 32, image::imageops::FilterType::Lanczos3)
        .to_rgba8();
    let (width, height) = image.dimensions();
    tray_icon::Icon::from_rgba(image.into_raw(), width, height).ok()
}

fn build_tray(hotkey_errors: &[String], dark: bool) -> Option<TrayIcon> {
    let icon = load_tray_icon(dark)?;
    let ver = env!("CARGO_PKG_VERSION");
    TrayIconBuilder::new()
        .with_tooltip(if let Some(error) = hotkey_errors.first() {
            format!("Glosyn v{ver} — 桌面翻译\n{error}")
        } else {
            format!("Glosyn v{ver} — 桌面翻译")
        })
        .with_icon(icon)
        .with_menu_on_left_click(false)
        .build()
        .ok()
}

pub(crate) fn build_hotkeys(settings: &Settings) -> Option<Hotkeys> {
    let mut hotkeys = Hotkeys {
        manager: GlobalHotKeyManager::new().ok()?,
        registered: Vec::new(),
        released: Vec::new(),
        suspended: false,
        map: HashMap::new(),
        effective: HashMap::new(),
        errors: Vec::new(),
    };
    hotkeys.configure(settings, false);
    Some(hotkeys)
}

pub(crate) const GLOBAL_SHORTCUTS: &[(&str, &str, HotkeyAction)] = &[
    (config::HK_PANEL, "打开翻译面板", HotkeyAction::Panel),
    (config::HK_SELECTION, "划词翻译", HotkeyAction::Selection),
    (config::HK_REPLACE, "翻译并替换选区", HotkeyAction::Replace),
    (config::HK_OCR, "截图翻译", HotkeyAction::Ocr),
    (config::HK_MINIMAL, "切换极简模式", HotkeyAction::Minimal),
];

pub(crate) const TRAY_UNAVAILABLE: &str = "托盘图标或菜单创建失败，请重启 Glosyn 后重试。";

pub(crate) fn check_startup_integrations(
    settings: &Settings,
    hotkeys: Option<&Hotkeys>,
    tray_ready: bool,
) -> Result<(), String> {
    if !tray_ready {
        return Err(TRAY_UNAVAILABLE.into());
    }
    if let Some(error) = hotkeys.and_then(|keys| keys.errors.first()) {
        return Err(error.clone());
    }
    for &(id, label, action) in GLOBAL_SHORTCUTS {
        if let Some(combo) = settings.hotkeys.active_combo(id)
            && !hotkeys.is_some_and(|keys| {
                !keys.suspended && keys.effective.get(&action).is_some_and(|key| key == combo)
            })
        {
            return Err(format!("「{label}」快捷键未生效，请在设置中修改或关闭。"));
        }
    }
    Ok(())
}

impl Hotkeys {
    pub(crate) fn prepare(&mut self, combos: &[String]) -> Result<(), String> {
        self.resume();
        self.cancel_prepared();
        for combo in combos {
            let key = parse_hotkey(combo)
                .filter(|(modifiers, _)| !modifiers.is_empty())
                .map(|(modifiers, code)| HotKey::new(Some(modifiers), code));
            let Some(key) = key else {
                self.cancel_prepared();
                return Err(format!("快捷键 {combo} 格式无效。"));
            };
            if self.registered.contains(&key) {
                continue;
            }
            if let Err(error) = self.manager.register(key) {
                self.cancel_prepared();
                return Err(format!("无法注册快捷键 {combo}，请更换或关闭：{error}"));
            }
            self.registered.push(key);
        }
        Ok(())
    }

    pub(crate) fn cancel_prepared(&mut self) {
        self.registered.retain(|key| {
            if self.map.contains_key(&key.id()) {
                return true;
            }
            if let Err(error) = self.manager.unregister(*key) {
                self.errors.push(format!("无法释放待保存快捷键：{error}"));
                return true;
            }
            false
        });
    }

    pub(crate) fn configure(&mut self, settings: &Settings, keep_previous_on_error: bool) {
        if self.suspended {
            self.resume();
        }
        let mut map = HashMap::new();
        let mut registered = Vec::new();
        let mut effective = HashMap::new();
        let mut errors = Vec::new();
        for &(id, label, action) in GLOBAL_SHORTCUTS {
            let Some(text) = settings.hotkeys.active_combo(id) else {
                continue;
            };
            match parse_hotkey(text) {
                Some((modifiers, code)) if !modifiers.is_empty() => {
                    let hotkey = HotKey::new(Some(modifiers), code);
                    let registration = if self.registered.contains(&hotkey) {
                        Ok(())
                    } else {
                        self.manager.register(hotkey)
                    };
                    match registration {
                        Ok(()) => {
                            map.insert(hotkey.id(), action);
                            registered.push(hotkey);
                            effective.insert(action, text.to_string());
                        }
                        Err(_) => {
                            errors.push(format!(
                                "「{label}」快捷键 {text} 被占用，可在设置中修改或关闭"
                            ));
                        }
                    }
                }
                _ => errors.push(format!("「{label}」快捷键 {text} 格式无效")),
            }
        }
        self.errors = errors;
        if keep_previous_on_error && !self.errors.is_empty() {
            for key in &registered {
                if !self.registered.contains(key) {
                    let _ = self.manager.unregister(*key);
                }
            }
            return;
        }
        for key in &self.registered {
            if !registered.contains(key) {
                let _ = self.manager.unregister(*key);
            }
        }
        self.map = map;
        self.registered = registered;
        self.effective = effective;
    }
}

fn shortcut_labels() -> impl Iterator<Item = (&'static str, &'static str)> {
    GLOBAL_SHORTCUTS
        .iter()
        .map(|&(id, label, _)| (id, label))
        .chain(config::PANEL_SHORTCUTS.iter().copied())
}

pub(crate) fn hotkey_issues(hotkeys: &config::HotkeySettings) -> HashMap<&'static str, String> {
    let mut issues = HashMap::new();
    let mut assigned = HashMap::new();
    for (id, label) in shortcut_labels() {
        let Some(combo) = hotkeys.active_combo(id) else {
            continue;
        };
        let numbered = id == config::HK_APP_COPY_NUMBERED;
        if numbered && hotkeys.numbered_copy(1).is_none() {
            issues.insert(id, "按序号复制需使用修饰键和数字 1。".into());
            continue;
        }
        let mut check = |text: &str| {
            let Some((modifiers, code)) = parse_hotkey(text) else {
                issues.insert(id, format!("快捷键格式无效：{text}"));
                return;
            };
            if modifiers.is_empty() {
                issues.insert(id, "至少需要一个修饰键（Ctrl / Alt / Shift / Win）".into());
                return;
            }
            let (previous_id, previous_label) =
                *assigned.entry((modifiers, code)).or_insert((id, label));
            if previous_id != id {
                issues
                    .entry(id)
                    .or_insert_with(|| format!("{text} 与「{previous_label}」冲突"));
                issues
                    .entry(previous_id)
                    .or_insert_with(|| format!("{text} 与「{label}」冲突"));
            }
        };
        check(combo);
        if numbered {
            for text in (2..=9).filter_map(|number| hotkeys.numbered_copy(number)) {
                check(&text);
            }
        }
    }
    issues
}

fn global_hotkeys_changed(previous: &Settings, next: &Settings) -> bool {
    GLOBAL_SHORTCUTS
        .iter()
        .any(|(id, _, _)| previous.hotkeys.active_combo(id) != next.hotkeys.active_combo(id))
}

fn validate_hotkeys(settings: &Settings) -> Result<(), String> {
    let issues = hotkey_issues(&settings.hotkeys);
    for (id, label) in shortcut_labels() {
        if let Some(issue) = issues.get(id) {
            return Err(format!("「{label}」{issue}"));
        }
    }
    Ok(())
}

pub(crate) fn same_shortcut(left: &str, right: &str) -> bool {
    parse_hotkey(left).is_some_and(|l| Some(l) == parse_hotkey(right))
}

pub(crate) fn parse_hotkey(text: &str) -> Option<(Modifiers, Code)> {
    let mut modifiers = Modifiers::empty();
    let mut code = None;
    for part in text.split('+').map(str::trim).filter(|p| !p.is_empty()) {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => modifiers |= Modifiers::CONTROL,
            "alt" | "option" => modifiers |= Modifiers::ALT,
            "shift" => modifiers |= Modifiers::SHIFT,
            "win" | "super" | "meta" | "cmd" => modifiers |= Modifiers::SUPER,
            other => code = letter_code(other),
        }
    }
    Some((modifiers, code?))
}

fn letter_code(name: &str) -> Option<Code> {
    Some(match name {
        "a" => Code::KeyA,
        "b" => Code::KeyB,
        "c" => Code::KeyC,
        "d" => Code::KeyD,
        "e" => Code::KeyE,
        "f" => Code::KeyF,
        "g" => Code::KeyG,
        "h" => Code::KeyH,
        "i" => Code::KeyI,
        "j" => Code::KeyJ,
        "k" => Code::KeyK,
        "l" => Code::KeyL,
        "m" => Code::KeyM,
        "n" => Code::KeyN,
        "o" => Code::KeyO,
        "p" => Code::KeyP,
        "q" => Code::KeyQ,
        "r" => Code::KeyR,
        "s" => Code::KeyS,
        "t" => Code::KeyT,
        "u" => Code::KeyU,
        "v" => Code::KeyV,
        "w" => Code::KeyW,
        "x" => Code::KeyX,
        "y" => Code::KeyY,
        "z" => Code::KeyZ,
        "0" => Code::Digit0,
        "1" => Code::Digit1,
        "2" => Code::Digit2,
        "3" => Code::Digit3,
        "4" => Code::Digit4,
        "5" => Code::Digit5,
        "6" => Code::Digit6,
        "7" => Code::Digit7,
        "8" => Code::Digit8,
        "9" => Code::Digit9,
        "space" => Code::Space,
        "enter" | "return" => Code::Enter,
        "tab" => Code::Tab,
        "escape" | "esc" => Code::Escape,
        "f1" => Code::F1,
        "f2" => Code::F2,
        "f3" => Code::F3,
        "f4" => Code::F4,
        "f5" => Code::F5,
        "f6" => Code::F6,
        "f7" => Code::F7,
        "f8" => Code::F8,
        "f9" => Code::F9,
        "f10" => Code::F10,
        "f11" => Code::F11,
        "f12" => Code::F12,
        "minus" | "-" => Code::Minus,
        "equals" | "=" => Code::Equal,
        "comma" | "," => Code::Comma,
        "period" | "." => Code::Period,
        "slash" | "/" => Code::Slash,
        "semicolon" | ";" => Code::Semicolon,
        "quote" | "'" => Code::Quote,
        "bracketleft" | "[" => Code::BracketLeft,
        "bracketright" | "]" => Code::BracketRight,
        "backslash" | "\\" => Code::Backslash,
        "backquote" | "`" => Code::Backquote,
        _ => return None,
    })
}

/// Settings that change what a translation request returns. UI-only settings
/// (theme, scale, width, logging, ...) must not flush cached results.
fn credentials_changed(previous: &Credentials, next: &Credentials) -> bool {
    let previous_names = previous.configured();
    let next_names = next.configured();
    previous_names != next_names
        || previous_names
            .iter()
            .any(|name| previous.get(name) != next.get(name))
}

fn translation_settings_changed(previous: &Settings, next: &Settings) -> bool {
    let mut previous_services = previous.services.clone();
    let mut next_services = next.services.clone();
    previous_services.order.clear();
    next_services.order.clear();
    previous_services != next_services
        || previous.target_language != next.target_language
        || previous.language_pair != next.language_pair
        || previous.identifier != next.identifier
        || previous.llm_profile != next.llm_profile
        || previous.glossary != next.glossary
        || previous.custom_styles != next.custom_styles
        || previous.app_scene_presets != next.app_scene_presets
        || previous.app_scene_rules != next.app_scene_rules
}

pub(crate) fn build_trigger_config(settings: &Settings) -> TriggerConfig {
    TriggerConfig {
        double_ctrl: settings.hotkeys.double_ctrl,
        selection_badge: settings.hotkeys.selection_badge,
        selection_badge_ibeam: settings.hotkeys.selection_badge_ibeam,
        follow_selection: false,
        fullscreen_dnd: settings.fullscreen_dnd,
        excluded_apps: settings.hotkeys.excluded_apps.clone(),
        paused: false,
    }
}

pub(crate) fn tray_update_label(update_state: &crate::updater::UpdateState) -> Option<String> {
    match update_state {
        UpdateState::Checking => Some("正在检查更新…".into()),
        UpdateState::SavingHistory { .. } => Some("正在保存历史…".into()),
        UpdateState::Installing => Some("正在安装更新…".into()),
        UpdateState::Restarting => Some("正在重启…".into()),
        crate::updater::UpdateState::ReadyToRestart { info, .. } => {
            Some(format!("新版本 {} 已就绪（点击重启）", info.tag))
        }
        crate::updater::UpdateState::Failed {
            info: Some(info),
            staged: Some(_),
            ..
        } => Some(format!("新版本 {} 安装失败（点击重试）", info.tag)),
        crate::updater::UpdateState::Failed {
            info: Some(info),
            staged: None,
            ..
        } if info.asset_url.is_some() => Some(format!("新版本 {} 下载失败（点击重试）", info.tag)),
        UpdateState::Available(info) if info.asset_url.is_some() => {
            Some(format!("下载更新 {}", info.tag))
        }
        UpdateState::Available(info) => Some(format!("查看新版本 {}", info.tag)),
        UpdateState::Failed { .. } => Some("重试检查更新".into()),
        crate::updater::UpdateState::Downloading { info, progress } => {
            if let Some(pct) = progress.percentage() {
                Some(format!("正在下载 {}（{pct}%）…", info.tag))
            } else {
                Some(format!("正在下载 {}…", info.tag))
            }
        }
        _ => None,
    }
}

fn build_tray_menu_state(
    hotkeys: Option<&Hotkeys>,
    errors: &[String],
    update_state: &crate::updater::UpdateState,
    minimal_default: bool,
    selection_paused: bool,
    pin_follow_selection: bool,
) -> platform::TrayMenuState {
    let eff = hotkeys.map(|h| &h.effective);
    let resolve = |action| {
        eff.and_then(|m| m.get(&action))
            .cloned()
            .unwrap_or_default()
    };
    platform::TrayMenuState {
        panel_hotkey: resolve(HotkeyAction::Panel),
        selection_hotkey: resolve(HotkeyAction::Selection),
        ocr_hotkey: resolve(HotkeyAction::Ocr),
        minimal_hotkey: resolve(HotkeyAction::Minimal),
        minimal_default,
        local_only: false,
        local_blocked: false,
        selection_paused,
        pin_follow_selection,
        update_label: tray_update_label(update_state),
        warning: errors.first().cloned(),
    }
}

fn current_window_logical_origin() -> Option<(screen::MonitorInfo, Point<f32>)> {
    let hwnd = platform::main_window();
    let (left, top, right, bottom) = platform::window_rect(hwnd)?;
    if right - left < 80 || bottom - top < 40 {
        return None;
    }
    let info = screen::monitor_at_point((left + right) / 2, (top + bottom) / 2)?;
    let (lx, ly) = info.physical_to_logical(left, top);
    Some((info, gpui_kit::point(lx, ly)))
}

fn active_monitor_work_height() -> Option<f32> {
    if let Some((info, _)) = current_window_logical_origin() {
        return Some(info.logical_work_height());
    }
    screen::monitor_at_cursor().map(|m| m.logical_work_height())
}

fn clamp_in_monitor(
    info: &screen::MonitorInfo,
    desired_x: f32,
    desired_y: f32,
    width: f32,
    height: f32,
) -> Point<f32> {
    let left = info.logical_work_x() + 12.0;
    let top = info.logical_work_y() + 12.0;
    let right = info.logical_work_x() + info.logical_work_width() - width - 12.0;
    let bottom = info.logical_work_y() + info.logical_work_height() - height - 12.0;
    gpui_kit::point(
        desired_x.clamp(left, right.max(left)),
        desired_y.clamp(top, bottom.max(top)),
    )
}

fn badge_cursor_drifted(
    cursor_phys: (i32, i32),
    anchor_phys: (i32, i32),
    badge_phys_rect: (i32, i32, i32, i32),
    monitor_scale: f32,
) -> bool {
    let scale = monitor_scale.max(0.5);
    let min_x = anchor_phys.0.min(badge_phys_rect.0);
    let min_y = anchor_phys.1.min(badge_phys_rect.1);
    let max_x = anchor_phys.0.max(badge_phys_rect.2);
    let max_y = anchor_phys.1.max(badge_phys_rect.3);
    let dx = if cursor_phys.0 < min_x {
        (min_x - cursor_phys.0) as f32
    } else if cursor_phys.0 > max_x {
        (cursor_phys.0 - max_x) as f32
    } else {
        0.0
    };
    let dy = if cursor_phys.1 < min_y {
        (min_y - cursor_phys.1) as f32
    } else if cursor_phys.1 > max_y {
        (cursor_phys.1 - max_y) as f32
    } else {
        0.0
    };
    (dx * dx + dy * dy).sqrt() > 110.0 * scale
}

pub fn position_bubble(width: f32, height: f32) -> Option<(i32, i32)> {
    let info = screen::monitor_at_cursor()?;
    let (cx, cy) = screen::cursor_position().unwrap_or((info.work_x, info.work_y));
    let (lx, ly) = info.physical_to_logical(cx, cy);
    Some(position_in_monitor(
        &info,
        lx + 16.0,
        ly + 16.0,
        width,
        height,
    ))
}

fn position_in_monitor(info: &screen::MonitorInfo, x: f32, y: f32, w: f32, h: f32) -> (i32, i32) {
    info.physical_position(clamp_in_monitor(info, x, y, w, h))
}

fn truncate(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push('…');
    }
    out
}

fn service_rank(settings: &Settings, service: Service) -> usize {
    settings
        .services
        .order
        .iter()
        .position(|name| name == &service.name())
        .unwrap_or(usize::MAX)
}

impl MinimalState {
    fn select_result(&mut self, cards: &[CardState]) {
        let locked = self.service.filter(|_| !self.streaming);
        let best = CardState::primary(cards, locked).or_else(|| {
            cards
                .iter()
                .find(|c| c.streaming && c.error.is_none() && !c.text.trim().is_empty())
        });
        self.service = best.map(|c| c.service);
        self.streaming = best.is_some_and(|c| c.streaming);
        self.error = None;
        self.loading = false;
        if best.is_some() {
            return;
        }
        if self.recognizing || cards.iter().any(|c| !c.is_terminal()) {
            self.loading = true;
        } else if !cards.is_empty() {
            let mut errors = cards.iter().filter_map(|c| c.error.as_ref());
            self.error = errors
                .clone()
                .find(|msg| !msg.starts_with("未配置"))
                .or_else(|| errors.next())
                .cloned()
                .or_else(|| self.dictionary.is_none().then(|| NO_TRANSLATION.to_owned()));
        }
    }
}

#[cfg(test)]
pub(crate) mod workflow_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Settings;

    fn with_hotkeys(panel: &str, selection: &str, ocr: &str, minimal: &str) -> Settings {
        let mut settings = Settings::default();
        settings.hotkeys.replace.clear();
        settings.hotkeys.panel = panel.to_owned();
        settings.hotkeys.selection = selection.to_owned();
        settings.hotkeys.ocr = ocr.to_owned();
        settings.hotkeys.minimal_translation = minimal.to_owned();
        settings
    }

    fn refine_fixture() -> GlosynApp {
        let mut app = GlosynApp::for_test();
        app.runtime = Some(
            tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap(),
        );
        app.settings.history_enabled = false;
        app.settings.services.enabled =
            vec![Service::IndexTranslate.name(), Service::Google.name()];
        app.start_translation("See you soon".into(), "en".into(), "ja".into());
        for card in &mut app.bubble.cards {
            card.streaming = false;
            card.finished = true;
            card.text = "また会いましょう。".into();
        }
        app
    }

    #[test]
    fn disabled_service_cannot_receive_a_retry_or_refinement() {
        let mut app = refine_fixture();
        let service = Service::IndexTranslate;
        let next = app.next_run_id;
        app.settings.services.enabled.clear();
        app.refine_card(service, "更简洁".into());
        assert_eq!(app.next_run_id, next);
        app.retry_card(service);
        assert_eq!(app.next_run_id, next);
        assert!(app.notice.as_ref().unwrap().text.contains("已停用"));
    }

    #[test]
    fn refine_card_requires_a_complete_model_result_and_idle_app() {
        let mut app = refine_fixture();
        let service = Service::IndexTranslate;
        let next = app.next_run_id;
        app.refine_card(Service::Google, "更地道".into());
        app.refine_card(Service::OpenAI, "更地道".into());
        app.refine_card(service, "   ".into());
        app.history_busy = true;
        app.refine_card(service, "更地道".into());
        app.history_busy = false;
        app.update_state = crate::updater::UpdateState::Installing;
        app.refine_card(service, "更地道".into());
        app.update_state = crate::updater::UpdateState::Idle;
        let card = app
            .bubble
            .cards
            .iter_mut()
            .find(|card| card.service == service)
            .unwrap();
        card.streaming = true;
        app.refine_card(service, "更地道".into());
        assert_eq!(app.next_run_id, next);
        assert!(app.bubble.cards.iter().all(|card| !card.has_refinement()));
    }

    #[test]
    fn refine_card_streams_in_isolation_and_preserves_translation_cache() {
        let mut app = refine_fixture();
        let service = Service::IndexTranslate;
        let original = app
            .bubble
            .cards
            .iter()
            .find(|card| card.service == service)
            .unwrap();
        let key = original.query.unwrap();
        let previous = original.run_id;
        let text = original.text.clone();
        app.settings.history_enabled = true;
        app.translation_cache.insert(
            key,
            &translate::ProviderResult {
                text: text.clone(),
                ..Default::default()
            },
        );
        app.refine_card(service, " 更简洁 ".into());
        let card = app
            .bubble
            .cards
            .iter()
            .find(|card| card.service == service)
            .unwrap();
        let run_id = card.run_id;
        assert_ne!(run_id, previous);
        assert!(card.streaming && card.started_at.is_some() && card.query.is_none());
        let request = card.refinement.as_ref().unwrap();
        assert_eq!(request.source, "See you soon");
        assert_eq!(request.current_translation, text);
        assert_eq!(request.target_lang, "ja");
        assert_eq!(request.instruction, "更简洁");
        for (id, offset, delta) in [
            (previous, 0, "stale"),
            (run_id, 0, "また"),
            (run_id, 6, "ね"),
        ] {
            app.handle_run_event(RunEvent::Streaming {
                run_id: id,
                service,
                offset,
                text: delta.into(),
            });
        }
        let card = app
            .bubble
            .cards
            .iter()
            .find(|card| card.service == service)
            .unwrap();
        assert_eq!(card.text, "またね");
        app.handle_run_event(RunEvent::Done {
            run_id,
            service,
            result: Box::new(translate::ProviderResult {
                text: "またね！".into(),
                ..Default::default()
            }),
        });
        let card = app
            .bubble
            .cards
            .iter()
            .find(|card| card.service == service)
            .unwrap();
        assert!(card.complete());
        assert_eq!(card.text, "またね！");
        assert_eq!(app.translation_cache.get(key).unwrap().text, text);
        assert!(
            app.bubble
                .cards
                .iter()
                .any(|card| card.service == Service::Google
                    && card.text == text
                    && card.run_id == previous)
        );
    }

    #[test]
    fn stopped_refinement_retries_original_instruction_and_rejects_late_events() {
        let mut app = refine_fixture();
        let service = Service::IndexTranslate;
        app.refine_card(service, "改为敬语".into());
        let old = app.next_run_id - 1;
        app.stop_card(service);
        assert!(!app.translation_handles.contains_key(&service));
        app.retry_card(service);
        app.handle_run_event(RunEvent::Failed {
            run_id: old,
            service,
            message: "stale".into(),
            partial: String::new(),
        });
        let card = app
            .bubble
            .cards
            .iter()
            .find(|card| card.service == service)
            .unwrap();
        assert_ne!(card.run_id, old);
        assert!(card.streaming && card.error.is_none());
        assert_eq!(card.refinement.as_ref().unwrap().instruction, "改为敬语");
        assert_eq!(
            card.refinement.as_ref().unwrap().current_translation,
            "また会いましょう。"
        );
    }

    #[test]
    fn release_notes_follow_install_upgrade_and_hidden_startup() {
        assert_eq!(
            release_startup(false, None, "", "0.4.0", false, false),
            ReleaseStartup::FreshInstall
        );
        assert_eq!(
            release_startup(true, Some("0.3.0"), "0.3.0", "0.4.0", false, false),
            ReleaseStartup::ShowNotes
        );
        assert_eq!(
            release_startup(true, Some("v0.3.0"), "0.3.0", "0.4.0", true, false),
            ReleaseStartup::DeferNotes
        );
        assert_eq!(
            release_startup(true, None, "0.3.0", "0.4.0", false, true),
            ReleaseStartup::DeferNotes
        );
        assert_eq!(
            release_startup(true, None, "v0.4.0", "0.4.0", false, false),
            ReleaseStartup::Current
        );
        assert_eq!(
            release_startup(true, Some("0.4.0"), "0.3.0", "0.4.0", false, false),
            ReleaseStartup::ShowNotes
        );
    }

    #[test]
    fn pin_follow_updates_trigger_config_and_keeps_pinned_panel_in_place() {
        let mut app = GlosynApp::for_test();
        app.runtime = Some(
            tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap(),
        );
        app.settings.pin_follow_selection = true;
        app.mode = Mode::Bubble;
        app.bubble.pinned = false;
        assert!(!app.trigger_config().follow_selection);

        app.toggle_pin();
        assert!(app.bubble.pinned);
        assert!(app.trigger_config().follow_selection);

        let rev_before = app.window_revision;
        app.follow_selected_text("hello world".into(), 0);
        assert_eq!(app.mode, Mode::Bubble);
        assert!(app.bubble.pinned);
        assert_eq!(app.bubble.source, "hello world");
        assert_eq!(app.window_revision, rev_before);

        app.selection_paused = true;
        assert!(!app.trigger_config().follow_selection);
    }

    #[test]
    fn app_scene_applies_profile_unless_overridden_and_respects_toggle() {
        let mut app = GlosynApp::for_test();
        app.settings.llm_profile = "standard".into();
        app.settings.app_scene_presets = true;
        app.bubble.active_scene = crate::translate::scene::detect_for_executable("Code.exe");
        assert_eq!(app.active_llm_profile(), "technical");

        app.bubble.llm_profile_override = Some("academic".into());
        assert_eq!(app.active_llm_profile(), "academic");

        app.bubble.llm_profile_override = None;
        app.settings.app_scene_presets = false;
        assert_eq!(app.active_llm_profile(), "standard");
    }

    #[test]
    fn accepts_distinct_hotkeys() {
        let settings = with_hotkeys("Ctrl+Alt+A", "Ctrl+Alt+D", "Ctrl+Alt+S", "Ctrl+Alt+F");
        assert!(validate_hotkeys(&settings).is_ok());
    }

    #[test]
    fn hosted_hotkeys_wait_for_the_resident_before_saving() {
        let mut app = GlosynApp::for_test();
        let resident = app.attach_test_resident();
        config::save(&app.settings).unwrap();
        let before = std::fs::read(config::settings_path()).unwrap();
        app.open_settings();
        let editor = app.settings_ui.as_mut().unwrap();
        editor.draft.hotkeys.panel = "Alt+F7".into();
        validate_hotkeys(&editor.draft).unwrap();
        app.save_settings();
        assert_eq!(app.settings_ui.as_ref().unwrap().error, None);
        assert_eq!(app.settings.hotkeys.panel, "Ctrl+Alt+A");
        assert!(app.settings_ui.as_ref().unwrap().has_unsaved_changes());
        assert_eq!(std::fs::read(config::settings_path()).unwrap(), before);
        assert!(matches!(
            resident.receive().unwrap().1,
            Some(UiToResident::PrepareHotkeys(combos)) if combos.contains(&"Alt+F7".to_owned())
        ));
        app.finish_hotkey_change(Err("occupied".into()));
        assert_eq!(
            app.settings_ui.as_ref().unwrap().error.as_deref(),
            Some("occupied")
        );
        assert_eq!(std::fs::read(config::settings_path()).unwrap(), before);
        app.save_settings();
        app.settings_ui.as_mut().unwrap().draft.hotkeys.panel = "Alt+F6".into();
        app.finish_hotkey_change(Ok(()));
        assert_eq!(std::fs::read(config::settings_path()).unwrap(), before);
        app.save_and_close_settings();
        app.finish_hotkey_change(Ok(()));
        assert!(app.settings_ui.is_none());
        assert_eq!(config::load().unwrap().hotkeys.panel, "Alt+F6");
    }

    #[test]
    fn snip_region_survives_host_recreation_without_reusing_pixels_or_text() {
        let mut monitor = screen::MonitorInfo {
            x: -1920,
            y: -120,
            width: 1920,
            height: 1080,
            work_x: -1920,
            work_y: -120,
            work_width: 1920,
            work_height: 1040,
            scale: 1.5,
            is_primary: false,
        };
        for text_only in [false, true] {
            let mut original = GlosynApp::for_test();
            let resident = original.attach_test_resident();
            original.bubble.source = "not part of the capture metadata".into();
            original.snip.text_only = text_only;
            original.remember_last_snip(
                &monitor,
                (150, 40, 460, 300),
                gpui_kit::point(-921.5, 80.0),
            );
            let Some(UiToResident::RememberSnip(region)) = resident.receive().unwrap().1 else {
                panic!("missing capture metadata");
            };
            let message = serde_json::to_string(&region).unwrap();
            assert!(message.len() < 256 && !message.contains(&original.bubble.source));
            drop(original);
            drop(resident);
            let mut next = GlosynApp::for_test();
            next.handle_app_event(AppEvent::ResidentCommand(ResidentToUi::RestoreSnip(
                region.clone(),
            )));
            assert!(validate_snip_region(&region, &monitor).is_ok());
            next.mode = Mode::Snip;
            assert_eq!(
                next.repeat_snip_label(),
                Some(if text_only {
                    "上次区域提字"
                } else {
                    "上次区域重译"
                })
            );
            next.repeat_last_snip();
            assert_eq!(next.snip.text_only, text_only);
            assert_eq!(next.snip.pending_repeat.as_ref().unwrap().1, region);
            next.cancel_snip();
            assert!(next.snip.pending_repeat.is_none());
            assert_eq!(next.last_snip_region.as_ref(), Some(&region));
            next.mode = Mode::Snip;
            next.snip.text_only = true;
            assert_eq!(next.repeat_snip_label(), Some("上次区域提字"));
            next.repeat_last_snip();
            assert!(next.snip.text_only && next.active_run.is_none());
            assert!(next.last_snip_region.as_ref().unwrap().text_only);
            next.cancel_snip();
            next.mode = Mode::Hidden;
            next.snip.text_only = false;
            next.bubble.local_ocr = false;
            next.minimal.ocr_text = None;
            assert_eq!(next.repeat_snip_label(), Some("上次区域提字"));
            next.repeat_last_snip();
            assert!(next.snip.text_only);
            next.cancel_snip();
            let mut outside = region.clone();
            outside.crop.0 = 1919;
            assert!(validate_snip_region(&outside, &monitor).is_err());
            monitor.scale = 1.25;
            assert!(validate_snip_region(&region, &monitor).is_err());
            monitor.scale = 1.5;
            monitor.width = 2560;
            assert!(validate_snip_region(&region, &monitor).is_err());
            monitor.width = 1920;
        }
    }

    #[test]
    fn startup_requires_the_tray_and_only_enabled_global_shortcuts() {
        let mut settings = with_hotkeys("", "", "", "");
        assert!(check_startup_integrations(&settings, None, true).is_ok());
        let mut keys = build_hotkeys(&settings).unwrap();
        assert_eq!(
            check_startup_integrations(&settings, Some(&keys), false).unwrap_err(),
            TRAY_UNAVAILABLE
        );
        for &(id, label, action) in GLOBAL_SHORTCUTS {
            *settings.hotkeys.raw_combo_mut(id).unwrap() = "Alt+F7".into();
            assert!(
                check_startup_integrations(&settings, None, true)
                    .unwrap_err()
                    .contains(label)
            );
            assert!(check_startup_integrations(&settings, Some(&keys), true).is_err());
            keys.effective.insert(action, "Alt+F6".into());
            assert!(check_startup_integrations(&settings, Some(&keys), true).is_err());
            keys.effective.insert(action, "Alt+F7".into());
            assert!(check_startup_integrations(&settings, Some(&keys), true).is_ok());
            keys.errors.push("registration failed".into());
            assert!(check_startup_integrations(&settings, Some(&keys), true).is_err());
            keys.errors.clear();
            keys.effective.remove(&action);
            settings.hotkeys.set_enabled(id, false);
            assert!(check_startup_integrations(&settings, Some(&keys), true).is_ok());
        }
    }

    #[test]
    fn saving_unrelated_settings_preserves_registered_hotkey() {
        let mut app = GlosynApp::for_test();
        app.settings = with_hotkeys("Ctrl+Alt+Shift+F11", "", "", "");
        app.hotkeys = build_hotkeys(&app.settings);
        let panel = HotkeyAction::Panel;
        assert!(app.hotkeys.as_ref().unwrap().effective.contains_key(&panel));
        app.rebuild_hotkeys();
        assert!(app.hotkeys.as_ref().unwrap().effective.contains_key(&panel));
        let occupied = with_hotkeys("Ctrl+Alt+Shift+F10", "", "", "");
        let other = build_hotkeys(&occupied).unwrap();
        assert!(other.errors.is_empty());
        let keys = app.hotkeys.as_mut().unwrap();
        let original = keys.registered.clone();
        let prepare = keys.prepare(&["Ctrl+Alt+Shift+F8".into(), occupied.hotkeys.panel.clone()]);
        assert!(prepare.is_err());
        assert_eq!(keys.registered, original);
        keys.prepare(&["Ctrl+Alt+Shift+F8".into()]).unwrap();
        assert_eq!(keys.registered.len(), original.len() + 1);
        keys.cancel_prepared();
        assert_eq!(keys.registered, original);
        app.open_settings();
        app.settings_ui.as_mut().unwrap().draft.hotkeys.panel = occupied.hotkeys.panel.clone();
        app.save_settings();
        app.drain_events();
        let keys = app.hotkeys.as_ref().unwrap();
        assert!(!keys.suspended);
        assert_eq!(keys.registered, original);
        assert_eq!(keys.effective[&panel], "Ctrl+Alt+Shift+F11");
        let ui = app.settings_ui.as_ref().unwrap();
        assert!(ui.error.as_ref().unwrap().contains("占用"));
        assert_eq!(ui.draft.hotkeys.panel, occupied.hotkeys.panel);
        assert_eq!(app.settings.hotkeys.panel, "Ctrl+Alt+Shift+F11");
        app.close_settings();
        app.settings = occupied;
        app.rebuild_hotkeys();
        assert!(!app.hotkey_errors.is_empty());
        assert_eq!(
            app.hotkeys.as_ref().unwrap().effective[&panel],
            "Ctrl+Alt+Shift+F11"
        );
    }

    #[test]
    fn opening_history_replays_saved_text_without_starting_a_run() {
        let mut app = GlosynApp::for_test();
        app.load_history_entry(HistoryEntry {
            source: "hello".into(),
            translation: "保存的译文".into(),
            target_lang: "ja".into(),
            service: "retired-provider".into(),
            ..Default::default()
        });
        assert_eq!(app.bubble.target_lang, "ja");
        assert_eq!(app.bubble.cards[0].text, "保存的译文");
        assert!(!app.bubble.dirty && app.active_run.is_none());
        assert!(app.translation_handles.is_empty());
    }

    #[test]
    fn hidden_history_is_loaded_only_on_the_first_history_access() {
        let mut app = GlosynApp::for_test();
        let mut stored = HistoryStore::default();
        stored.record(HistoryEntry {
            source: "lazy history".into(),
            translation: "loaded on demand".into(),
            target_lang: "zh-HANS".into(),
            ..Default::default()
        });
        stored.save_to(&crate::history::history_path()).unwrap();
        app.history = Arc::default();
        app.history_loaded = false;

        app.show_bubble(None);
        app.close_panel();
        app.show_bubble(None);
        assert!(app.history.entries.is_empty());
        assert!(!app.history_loaded);
        app.toggle_history();

        assert!(app.history_loaded && app.bubble.show_history);
        assert_eq!(
            app.history
                .lookup("lazy history", "zh-HANS")
                .unwrap()
                .translation,
            "loaded on demand"
        );
        let mut replacement = HistoryStore::default();
        replacement.record(HistoryEntry {
            source: "later history".into(),
            translation: "must stay unread".into(),
            target_lang: "zh-HANS".into(),
            ..Default::default()
        });
        replacement
            .save_to(&crate::history::history_path())
            .unwrap();
        app.ensure_history_loaded();
        assert_eq!(app.history.entries.len(), 1);
    }

    #[test]
    fn drain_dirty_marks_only_visible_changes_and_applies_render_causes() {
        let mut app = GlosynApp::for_test();
        assert_eq!(app.drain_events_with_dirty(), DrainDirty::default());

        let system_dark = platform::is_dark_mode();
        app.settings.dark_mode = None;
        app.dark = !system_dark;
        app.event_tx
            .send(AppEvent::Wakeup {
                open_settings: false,
            })
            .unwrap();
        let dirty = app.drain_events_with_dirty();
        assert!(dirty.theme && dirty.geometry && dirty.ui);
        assert_eq!(app.dark, system_dark);

        app.probe_countdown = Some(3);
        app.event_tx
            .send(AppEvent::WindowProbeFinished(Ok("probe complete".into())))
            .unwrap();
        assert!(app.drain_events_with_dirty().ui);

        app.event_tx
            .send(AppEvent::Ocr {
                seq: app.capture_seq.wrapping_sub(1),
                result: Ok("stale result".into()),
            })
            .unwrap();
        assert_eq!(app.drain_events_with_dirty(), DrainDirty::default());
    }

    #[test]
    fn resident_commands_wake_hidden_host_and_clear_only_their_own_warnings() {
        let mut app = GlosynApp::for_test();
        let (wake, signals) = Wake::channel();
        app.wake = wake;
        app.mode = Mode::Hidden;
        let resident = app.attach_test_resident();
        assert_ne!(app.tray_popup_hwnd, 0);
        assert!(trigger::foreground_epoch().is_some());
        resident.send_resident(ResidentToUi::OpenPanel).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while signals.try_recv().is_err() {
            assert!(Instant::now() < deadline, "missing IPC wake");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(app.drain_events_with_dirty().ui);
        assert_eq!(app.mode, Mode::Bubble);
        app.toggle_pin();
        assert!(app.pinned_for_follow());
        app.handle_app_event(AppEvent::ResidentCommand(ResidentToUi::TogglePanel));
        assert_eq!(app.mode, Mode::Hidden);
        assert!(!app.pinned_for_follow());
        let warning = "快捷键被占用";
        let errors = |messages| AppEvent::ResidentCommand(ResidentToUi::HotkeyErrors(messages));
        app.handle_app_event(errors(vec![warning.into()]));
        assert_eq!(app.notice.as_ref().unwrap().text, warning);
        app.handle_app_event(errors(vec![]));
        assert!(app.notice.is_none());
        app.handle_app_event(errors(vec![warning.into()]));
        app.notify("其他错误".into(), true);
        app.handle_app_event(errors(vec![]));
        assert_eq!(app.notice.as_ref().unwrap().text, "其他错误");
    }

    #[test]
    fn visible_edits_coalesce_without_redrawing_on_background_wakes() {
        let mut app = GlosynApp::for_test();
        app.wake.send();
        assert_eq!(app.drain_events_with_dirty(), DrainDirty::default());
        app.request_ui_refresh();
        app.request_ui_refresh();
        let dirty = app.drain_events_with_dirty();
        assert!(dirty.ui);
        assert!(!dirty.theme && !dirty.geometry);
        assert_eq!(app.drain_events_with_dirty(), DrainDirty::default());
    }

    #[test]
    fn focus_changes_mark_ui_dirty_once() {
        let mut app = GlosynApp::for_test();
        app.last_focused = false;
        app.activation_changed(true);
        assert!(app.drain_events_with_dirty().ui);
        assert_eq!(app.drain_events_with_dirty(), DrainDirty::default());
    }

    #[test]
    fn editing_source_rejects_old_completions_and_lexical_results() {
        let mut app = GlosynApp::for_test();
        app.settings.history_enabled = false;
        app.active_run = Some(TranslationRun::fixture(1, "alpha", "en", "zh-HANS"));
        let mut card = CardState::new(Service::Google);
        card.run_id = 1;
        app.bubble.cards.push(card);
        app.on_source_edited("beta".into());
        app.handle_run_event(RunEvent::Done {
            run_id: 1,
            service: Service::Google,
            result: Box::new(translate::ProviderResult {
                text: "alpha 的译文".into(),
                detected_lang: "en".into(),
                dictionary: None,
                ..Default::default()
            }),
        });
        app.handle_app_event(AppEvent::Lexical {
            run_id: 1,
            card: None,
            result: Ok(Some(translate::DictionaryEntry::default())),
        });
        assert!(app.history.entries.is_empty() && app.bubble.cards.is_empty());
        assert!(app.bubble.lexical.is_none() && app.bubble.dirty);
    }

    #[test]
    fn offline_only_minimal_translation_finishes_without_a_network_lexical_task() {
        let mut app = GlosynApp::for_test();
        app.settings.services.enabled = vec![Service::Dictionary.name()];
        app.settings.history_enabled = false;
        app.mode = Mode::Minimal;
        app.runtime = Some(tokio::runtime::Runtime::new().unwrap());
        app.start_translation("hello".into(), "auto".into(), "zh-HANS".into());
        assert!(app.lexical_handle.is_none());
        assert_eq!(app.translation_handles.len(), 1);
        let task = app
            .translation_handles
            .remove(&Service::Dictionary)
            .unwrap();
        app.runtime.as_ref().unwrap().block_on(task).unwrap();
        while let Ok(event) = app.run_rx.try_recv() {
            app.handle_run_event(event);
        }
        assert!(app.minimal.dictionary.is_some() && !app.minimal_text().is_empty());
        assert_eq!(app.minimal.service, Some(Service::Dictionary));
        assert!(!app.minimal.loading);
    }

    #[test]
    fn online_lexical_keeps_local_forms_in_either_completion_order() {
        let online = translate::DictionaryEntry {
            headword: "hello".into(),
            meanings: "online meaning".into(),
            ..Default::default()
        };
        let offline = translate::DictionaryEntry {
            headword: "hello".into(),
            word_forms: vec![("plural".into(), "hellos".into())],
            ..Default::default()
        };
        for online_first in [false, true] {
            let mut app = GlosynApp::for_test();
            if online_first {
                app.merge_lexical(online.clone(), true);
            }
            app.merge_lexical(offline.clone(), false);
            if !online_first {
                app.merge_lexical(online.clone(), true);
            }
            let entry = app.minimal.dictionary.as_ref().unwrap();
            assert_eq!(entry.meanings, online.meanings);
            assert_eq!(entry.word_forms, offline.word_forms);
        }
    }

    #[test]
    fn parses_extended_hotkeys() {
        let settings = with_hotkeys(
            "Ctrl+Alt+Space",
            "Ctrl+Shift+/",
            "Alt+Shift+-",
            "Ctrl+Alt+Enter",
        );
        assert!(validate_hotkeys(&settings).is_ok());
    }

    #[test]
    fn tracks_unsaved_settings_changes() {
        let s = Settings::default();
        let mut ui = SettingsUi::new(&s, &Credentials::default(), Mode::Hidden);
        assert!(!ui.has_unsaved_changes());
        ui.draft.bubble.auto_hide = !ui.draft.bubble.auto_hide;
        assert!(ui.has_unsaved_changes());
    }

    #[test]
    fn clear_input_undo_is_short_lived_and_never_submits_or_reopens_a_local_session() {
        let mut app = GlosynApp::for_test();
        app.settings.auto_translate_ms = 100;
        app.on_source_edited("  testCase\n".into());
        app.clear_bubble();
        assert!(app.can_restore_input() && app.bubble.focus_composer);
        app.restore_input();
        assert_eq!(app.bubble.source, "  testCase\n");
        assert!(app.pending_translation().is_none());
        assert!(app.active_run.is_none() && !app.replacing());
        app.bubble.local_ocr = true;
        app.bubble.from_ocr = true;
        app.clear_bubble();
        app.restore_input();
        assert!(app.bubble.local_ocr && app.bubble.from_ocr);
        assert!(app.pending_translation().is_none());
        app.clear_bubble();
        app.on_source_edited("new".into());
        app.restore_input();
        assert_eq!(app.bubble.source, "new");
        app.clear_bubble();
        app.bubble.cleared_input.as_mut().unwrap().expires = Instant::now();
        assert!(!app.can_restore_input());
        app.on_source_edited("normal".into());
        app.clear_bubble();
        app.set_local_session(Some(uuid::Uuid::new_v4()));
        assert!(app.bubble.cleared_input.is_none());
        app.on_source_edited("local".into());
        app.clear_bubble();
        assert!(app.bubble.cleared_input.is_none());
        app.end_local_session();
        app.set_mode(Mode::Bubble);
        app.restore_input();
        assert!(app.bubble.source.is_empty() && app.pending_translation().is_none());
    }

    #[test]
    fn processed_source_uses_the_submitted_text_and_original_only_for_this_query() {
        let mut app = GlosynApp::for_test();
        app.runtime = Some(
            tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap(),
        );
        app.settings.history_enabled = false;
        app.settings.services.enabled = vec![Service::Google.name()];
        app.settings.identifier.strip_code_comments = true;
        app.settings.identifier.flatten_newlines = true;
        app.settings.identifier.strip_markdown = true;
        for (source, prepared) in [
            ("/// Run the test", "Run the test"),
            ("two lines\non paper", "two lines on paper"),
            ("[Read](https://example.org/docs)", "Read"),
        ] {
            app.on_source_edited(source.into());
            app.submit();
            assert_eq!(app.bubble.source, source);
            assert_eq!(app.processed_source(), Some(prepared));
            app.use_original_for_query();
            assert!(app.processed_source().is_none());
            assert_eq!(app.active_run.as_ref().unwrap().request.text, source);
            assert_eq!(app.refinement_source().unwrap(), source);
            assert!(app.settings.identifier.strip_markdown);
        }
        app.on_source_edited("plain text".into());
        app.submit();
        assert!(app.processed_source().is_none());
        app.set_local_session(Some(uuid::Uuid::new_v4()));
        app.on_source_edited("/// hello".into());
        app.submit();
        assert_eq!(app.processed_source(), Some("hello"));
        app.use_original_for_query();
        assert!(app.active_run.is_none() && app.processed_source().is_none());
        app.end_local_session();
        assert!(app.bubble.local_prepared.is_none());
    }

    #[test]
    fn clearing_source_resets_dirty_and_stale_cards() {
        let mut app = GlosynApp::for_test();
        app.on_source_edited("hello".into());
        assert!(app.bubble.dirty);
        app.bubble
            .cards
            .push(CardState::new(Service::IndexTranslate));

        app.on_source_edited("   ".into());
        assert!(!app.bubble.dirty);
        assert!(app.bubble.last_edit.is_none());
        assert!(app.bubble.cards.is_empty());
    }

    #[test]
    fn minimal_waits_for_remaining_services_before_showing_error() {
        let mut app = GlosynApp::for_test();
        app.mode = Mode::Minimal;
        app.settings.history_enabled = false;
        app.active_run = Some(TranslationRun::fixture(7, "hello", "en", "zh-HANS"));
        app.minimal.loading = true;

        let mut c1 = CardState::new(Service::OpenAI);
        c1.run_id = 7;
        c1.streaming = true;
        let mut c2 = CardState::new(Service::IndexTranslate);
        c2.run_id = 7;
        c2.streaming = true;
        app.bubble.cards = vec![c1, c2];

        app.handle_run_event(RunEvent::Failed {
            run_id: 7,
            service: Service::OpenAI,
            message: "未配置，请先在设置中填写密钥。".into(),
            partial: String::new(),
        });
        assert!(app.minimal.error.is_none());
        assert!(app.minimal.loading);

        app.handle_run_event(RunEvent::Done {
            run_id: 7,
            service: Service::IndexTranslate,
            result: Box::new(translate::ProviderResult {
                text: "你好".into(),
                detected_lang: "en".into(),
                dictionary: None,
                ..Default::default()
            }),
        });
        assert_eq!(app.minimal_text(), "你好");
        assert!(app.minimal.error.is_none());
        assert!(!app.minimal.loading);
    }

    #[test]
    fn stale_badge_commands_cannot_recapture_the_current_foreground() {
        let mut app = GlosynApp::for_test();
        let original_seq = app.capture_seq;
        app.previous_foreground = 55;
        app.bubble.source = "已有内容".into();
        for text in [Some("原选区".to_owned()), None] {
            let badge = BadgeSelection::new(0, text);
            for command in [
                ResidentToUi::TranslateBadge(badge.clone()),
                ResidentToUi::ReplaceBadge(badge),
            ] {
                app.handle_app_event(AppEvent::ResidentCommand(command));
                assert_eq!(app.capture_seq, original_seq);
                assert_eq!(app.previous_foreground, 55);
                assert_eq!(app.bubble.source, "已有内容");
                assert!(app.selection_cancel.is_none());
                assert!(!app.replacing());
            }
        }
    }

    #[test]
    fn badge_capture_preserves_recovery_and_does_not_consume_newer_requests() {
        let mut app = GlosynApp::for_test();
        let seq = app.next_capture_seq();
        app.badge_capture = Some(BadgeSelection::new(0, None));
        app.handle_app_event(AppEvent::Selection {
            seq: seq.wrapping_sub(1),
            result: Ok("旧结果".into()),
            target: None,
        });
        assert!(app.badge_capture.is_some());
        let captured = selection::CaptureResult {
            text: "过期的选区".into(),
            warning: Some("需要恢复剪贴板".into()),
        };
        let result = app.check_badge_capture(seq, Ok(captured), |capture| {
            (&capture.text, capture.warning.as_deref())
        });
        assert!(matches!(
            result,
            Err(selection::CaptureError::RecoveryRequired(_))
        ));
        assert!(app.badge_capture.is_none());
        app.badge_capture = Some(BadgeSelection::new(0, None));
        app.next_capture_seq();
        assert!(app.badge_capture.is_none());
    }

    #[test]
    fn high_dpi_badge_never_drifts_while_approaching_or_hovering_badge() {
        // 250% DPI monitor: anchor at (1000, 1000), badge placed at (+25, +30) size 75x75 -> (1025, 1030, 1100, 1105)
        let anchor = (1000, 1000);
        let badge_rect = (1025, 1030, 1100, 1105);
        // Bottom-right corner of badge (previously 145px > 130px bug!) must NOT drift:
        assert!(!badge_cursor_drifted((1098, 1102), anchor, badge_rect, 2.5));
        // Nearby hover within 110pt * 2.5 (= 275px) outside safe box must NOT drift:
        assert!(!badge_cursor_drifted((1250, 1150), anchor, badge_rect, 2.5));
        // Far movement beyond 275px outside safe box MUST drift:
        assert!(badge_cursor_drifted((1500, 1500), anchor, badge_rect, 2.5));
    }

    #[test]
    fn language_swap_handles_auto() {
        let mut app = GlosynApp::for_test();
        app.bubble.source_lang = "auto".into();
        app.bubble.target_lang = "zh-HANS".into();
        app.bubble.source = "hello".into();
        app.runtime = Some(tokio::runtime::Runtime::new().unwrap());
        app.settings.history_enabled = false;
        app.settings.services.enabled = vec![Service::Dictionary.name()];
        app.bubble.detected = "en".into();
        let next = app.next_run_id;
        assert!(app.swap_languages());
        assert_eq!(app.bubble.source_lang, "zh-HANS");
        assert_eq!(app.bubble.target_lang, "en");
        assert_eq!(app.next_run_id, next + 1);
    }

    #[test]
    fn rejects_duplicate_hotkeys() {
        let settings = with_hotkeys("Ctrl+Alt+K", "Ctrl+Alt+K", "Ctrl+Alt+S", "Ctrl+Alt+F");
        assert!(validate_hotkeys(&settings).is_err());
    }

    #[test]
    fn rejects_hotkey_without_modifier() {
        let settings = with_hotkeys("A", "Ctrl+Alt+D", "Ctrl+Alt+S", "Ctrl+Alt+F");
        assert!(validate_hotkeys(&settings).is_err());
    }

    #[test]
    fn shortcut_conflicts_name_both_actions_and_every_numbered_slot() {
        let mut settings = Settings::default();
        for number in 1..=9 {
            settings.hotkeys.panel = format!("Control+{number}");
            let issues = hotkey_issues(&settings.hotkeys);
            assert!(issues[config::HK_PANEL].contains("按序号复制译文"));
            assert!(issues[config::HK_APP_COPY_NUMBERED].contains("打开翻译面板"));
            assert!(validate_hotkeys(&settings).is_err());
        }
        settings
            .hotkeys
            .set_enabled(config::HK_APP_COPY_NUMBERED, false);
        assert!(hotkey_issues(&settings.hotkeys).is_empty());
        settings.hotkeys.panel = settings.hotkeys.app.pin.clone();
        assert!(hotkey_issues(&settings.hotkeys)[config::HK_PANEL].contains("固定浮窗"));
        settings.hotkeys.set_enabled(config::HK_PANEL, false);
        settings.hotkeys.app.copy_numbered = "Ctrl+6".into();
        settings
            .hotkeys
            .set_enabled(config::HK_APP_COPY_NUMBERED, true);
        assert!(hotkey_issues(&settings.hotkeys)[config::HK_APP_COPY_NUMBERED].contains("数字 1"));
    }

    #[test]
    fn allows_disabled_or_cleared_hotkeys_and_catches_panel_conflicts() {
        let mut s = with_hotkeys("", "Ctrl+Alt+D", "Ctrl+Alt+D", "");
        // Duplicate active selection & ocr -> rejected
        assert!(validate_hotkeys(&s).is_err());
        // Disabling ocr resolves conflict and empty panel/minimal are allowed!
        s.hotkeys.set_enabled(config::HK_OCR, false);
        assert!(validate_hotkeys(&s).is_ok());

        // Duplicate active in-panel shortcuts -> rejected
        s.hotkeys.app.copy_primary = s.hotkeys.app.pin.clone();
        assert!(validate_hotkeys(&s).is_err());
        s.hotkeys.set_enabled(config::HK_APP_COPY_PRIMARY, false);
        assert!(validate_hotkeys(&s).is_ok());

        s.hotkeys.app.pin = "Alt+6".into();
        s.hotkeys.app.copy_numbered = "Alt+1".into();
        assert!(validate_hotkeys(&s).is_err());
        s.hotkeys.set_enabled(config::HK_APP_COPY_NUMBERED, false);
        assert!(validate_hotkeys(&s).is_ok());
    }

    #[test]
    fn minimal_keeps_a_complete_result_over_an_earlier_preview() {
        let mut state = MinimalState::default();
        let mut cards = [
            CardState::new(Service::OpenAI),
            CardState::new(Service::Google),
        ];
        cards[0].text = "partial".into();
        cards[0].streaming = true;
        cards[1].text = "complete".into();
        cards[1].finished = true;
        state.select_result(&cards);
        assert_eq!(state.service, Some(Service::Google));
        cards[0].error = Some("interrupted".into());
        cards[0].streaming = false;
        cards[0].finished = true;
        state.select_result(&cards);
        assert_eq!(state.service, Some(Service::Google));
    }

    #[test]
    fn bubble_temp_llm_profile_overrides_without_mutating_saved_default() {
        let mut app = GlosynApp::for_test();
        assert_eq!(app.settings.llm_profile, "standard");
        assert_eq!(app.active_llm_profile(), "standard");
        assert!(app.bubble.llm_profile_override.is_none());

        app.set_temp_llm_profile("academic");
        assert_eq!(app.active_llm_profile(), "academic");
        assert_eq!(app.settings.llm_profile, "standard");
        assert_eq!(app.bubble.llm_profile_override.as_deref(), Some("academic"));

        // Selecting the saved default clears the temporary override flag cleanly.
        app.set_temp_llm_profile("standard");
        assert_eq!(app.active_llm_profile(), "standard");
        assert!(app.bubble.llm_profile_override.is_none());

        // Hiding the Bubble resets any active temporary style override.
        app.mode = Mode::Bubble;
        app.set_temp_llm_profile("natural");
        assert_eq!(app.active_llm_profile(), "natural");
        app.request_hide();
        assert_eq!(app.active_llm_profile(), "standard");
        assert!(app.bubble.llm_profile_override.is_none());
    }

    #[test]
    fn save_result_term_commits_only_confirmed_mapping_and_preserves_settings_draft() {
        let mut app = refine_fixture();
        app.settings.glossary = "# 保留注释\nAPI => 接口".into();
        let mut ui = SettingsUi::new(&app.settings, &app.credentials, Mode::Bubble);
        ui.draft.glossary.push_str("\ndraft = 草稿");
        ui.draft.hotkeys.panel = "Alt+F13".into();
        app.settings_ui = Some(ui);
        let service = Service::IndexTranslate;
        let run_id = app
            .bubble
            .cards
            .iter()
            .find(|card| card.service == service)
            .unwrap()
            .run_id;
        assert!(app.save_result_term(service, run_id, "  viewport ", " 视口 "));
        let saved = config::load().unwrap();
        assert_eq!(saved.glossary, "# 保留注释\nAPI => 接口\nviewport = 视口");
        assert_eq!(app.settings.glossary, saved.glossary);
        assert_ne!(saved.hotkeys.panel, "Alt+F13");
        let ui = app.settings_ui.as_ref().unwrap();
        assert_eq!(ui.draft.hotkeys.panel, "Alt+F13");
        assert_eq!(ui.original_draft.glossary, saved.glossary);
        assert_eq!(
            ui.draft.glossary,
            "# 保留注释\nAPI => 接口\ndraft = 草稿\nviewport = 视口"
        );
        assert!(
            translate::matched_glossary_prompt("resize the viewport", &saved.glossary, true)
                .contains("视口")
        );
        app.undo_result_term();
        let saved = config::load().unwrap();
        assert_eq!(saved.glossary, "# 保留注释\nAPI => 接口");
        let ui = app.settings_ui.as_ref().unwrap();
        assert_eq!(ui.draft.glossary, "# 保留注释\nAPI => 接口\ndraft = 草稿");
        assert_eq!(ui.original_draft.glossary, saved.glossary);
        assert_eq!(ui.draft.hotkeys.panel, "Alt+F13");
    }

    #[test]
    fn copy_feedback_expires_per_button_without_clearing_repeat_clicks() {
        let Some(_clipboard) = selection::isolated_clipboard() else {
            return;
        };
        let mut app = GlosynApp::for_test();
        assert!(app.copy_text("第一份", Some("source")));
        assert!(app.copy_text("第二份", Some("card")));
        let first = app.copied_until["card"];
        app.copied_until
            .insert("source".into(), first + Duration::from_millis(500));
        assert_eq!(app.next_deadline(), Some(first));
        assert!(app.expire_copy_feedback(first));
        assert!(!app.copy_feedback_active("card"));
        assert!(app.copy_feedback_active("source"));
        assert!(app.expire_copy_feedback(first + Duration::from_millis(500)));
        assert!(!app.copy_feedback_active("source"));
    }

    #[test]
    fn result_term_undo_survives_successful_and_failed_copy_and_other_notices() {
        let Some(mut clipboard) = selection::isolated_clipboard() else {
            return;
        };
        for busy in [false, true] {
            let mut app = refine_fixture();
            clipboard.set_text("旧值").unwrap();
            let service = app.bubble.cards[0].service;
            let run_id = app.bubble.cards[0].run_id;
            app.settings.glossary = "API = 接口\n".into();
            let mut ui = SettingsUi::new(&app.settings, &app.credentials, Mode::Bubble);
            ui.draft.glossary.push_str("draft = 草稿\n");
            app.settings_ui = Some(ui);
            assert!(app.save_result_term(service, run_id, "release", "发布"));
            let deadline = app.next_deadline().unwrap();
            let mut copy = || app.copy_text("复制内容", Some("copy-result"));
            if busy {
                assert!(!selection::with_busy_clipboard(copy));
            } else {
                assert!(copy());
            }
            app.notify("已收藏至生词本".into(), false);
            assert_eq!(app.pending_result_term(), Some("release = 发布"));
            assert_eq!(app.term_undo.as_ref().unwrap().expires, deadline);
            app.undo_result_term();
            assert!(app.pending_result_term().is_none());
            assert_eq!(config::load().unwrap().glossary, "API = 接口\n");
            assert_eq!(
                app.settings_ui.as_ref().unwrap().draft.glossary,
                "API = 接口\ndraft = 草稿\n"
            );
            assert_eq!(
                clipboard.get_text().unwrap(),
                if busy { "旧值" } else { "复制内容" }
            );
        }
    }

    #[test]
    fn result_term_undo_refuses_expired_or_externally_changed_glossaries() {
        let mut app = refine_fixture();
        let service = app.bubble.cards[0].service;
        let run_id = app.bubble.cards[0].run_id;
        assert!(app.save_result_term(service, run_id, "release", "发布"));
        app.term_undo.as_mut().unwrap().expires = Instant::now();
        app.undo_result_term();
        assert!(app.pending_result_term().is_none());
        assert_eq!(config::load().unwrap().glossary, "release = 发布");
        assert!(app.save_result_term(service, run_id, "deploy", "部署"));
        let mut edited = config::load().unwrap();
        edited.glossary.push_str("\nsync = 同步");
        config::save(&edited).unwrap();
        app.undo_result_term();
        assert_eq!(config::load().unwrap().glossary, edited.glossary);
        assert!(
            app.notice
                .as_ref()
                .is_some_and(|notice| notice.error && notice.text.contains("核对"))
        );
    }

    #[test]
    fn result_term_undo_preserves_a_draft_differing_only_by_its_last_newline() {
        for (saved, draft) in [
            ("API = 接口", "API = 接口\n"),
            ("API = 接口\n", "API = 接口"),
        ] {
            let mut app = refine_fixture();
            let service = app.bubble.cards[0].service;
            let run_id = app.bubble.cards[0].run_id;
            app.settings.glossary = saved.to_owned();
            let mut ui = SettingsUi::new(&app.settings, &app.credentials, Mode::Bubble);
            ui.draft.glossary = draft.to_owned();
            app.settings_ui = Some(ui);
            assert!(app.save_result_term(service, run_id, "release", "发布"));
            app.undo_result_term();
            let ui = app.settings_ui.as_ref().unwrap();
            assert_eq!(ui.draft.glossary, draft);
            assert_eq!(ui.original_draft.glossary, saved);
            assert_eq!(config::load().unwrap().glossary, saved);
        }
    }

    #[test]
    fn result_term_undo_never_discards_a_newer_draft_or_existing_newline() {
        let mut app = refine_fixture();
        let service = app.bubble.cards[0].service;
        let run_id = app.bubble.cards[0].run_id;
        app.settings.glossary = "API = 接口\n".into();
        assert!(app.save_result_term(service, run_id, "release", "发布"));
        let saved = config::load().unwrap();
        assert_eq!(
            service.glossary_matches("Release notes", &saved.glossary),
            1
        );
        assert_eq!(service.glossary_matches("prerelease", &saved.glossary), 0);
        assert_eq!(
            Service::Google.glossary_matches("release", &saved.glossary),
            0
        );
        app.undo_result_term();
        assert_eq!(app.settings.glossary, "API = 接口\n");
        assert!(app.save_result_term(service, run_id, "release", "发布"));
        let mut ui = SettingsUi::new(&app.settings, &app.credentials, Mode::Bubble);
        ui.draft.glossary.push_str("\ndraft = 草稿");
        app.settings_ui = Some(ui);
        app.undo_result_term();
        assert!(app.notice.as_ref().is_some_and(|notice| notice.error));
        assert_eq!(config::load().unwrap().glossary, saved.glossary);
        assert!(
            app.settings_ui
                .as_ref()
                .unwrap()
                .draft
                .glossary
                .ends_with("draft = 草稿")
        );
    }

    #[test]
    fn save_result_term_refuses_conflicts_stale_results_and_extra_rules() {
        let mut app = refine_fixture();
        let service = app.bubble.cards[0].service;
        let run_id = app.bubble.cards[0].run_id;
        app.settings.glossary = "# 保留\nGPU\nViewport -> 视口".into();
        let mut ui = SettingsUi::new(&app.settings, &app.credentials, Mode::Bubble);
        ui.draft.glossary.push_str("\nAPI = 接口");
        app.settings_ui = Some(ui);
        let before = app.settings.glossary.clone();
        assert!(app.save_result_term(service, run_id, "viewport", "视口"));
        assert_eq!(
            app.existing_term("viewport", "窗口").as_deref(),
            Some("Viewport → 视口")
        );
        assert_eq!(
            app.existing_term("api", "其他").as_deref(),
            Some("API → 接口")
        );
        for (source, target) in [
            ("viewport", "窗口"),
            ("gpu", "显卡"),
            ("API", "其他接口"),
            ("x = extra", "y"),
            ("x", "y\nother = z"),
            ("#disabled", "disabled"),
            ("", "empty"),
        ] {
            assert!(!app.save_result_term(service, run_id, source, target));
            assert!(app.notice.as_ref().is_some_and(|notice| notice.error));
        }
        assert!(!app.save_result_term(service, run_id + 1, "other", "其他"));
        app.bubble.dirty = true;
        assert!(!app.save_result_term(service, run_id, "other", "其他"));
        assert_eq!(app.settings.glossary, before);
        assert!(!config::settings_path().exists());
    }

    #[test]
    fn save_result_term_propagates_storage_failure_without_mutating_state() {
        let mut app = refine_fixture();
        let service = app.bubble.cards[0].service;
        let run_id = app.bubble.cards[0].run_id;
        std::fs::create_dir_all(config::settings_path()).unwrap();
        assert!(!app.save_result_term(service, run_id, "viewport", "视口"));
        assert!(app.notice.as_ref().is_some_and(|notice| notice.error));
        assert!(app.settings.glossary.is_empty());
    }

    #[test]
    fn instant_setting_persists_without_dropping_unsaved_drafts() {
        let mut app = GlosynApp::for_test();
        let mut ui = SettingsUi::new(&app.settings, &app.credentials, Mode::Bubble);
        ui.draft
            .services
            .add_custom_preset("草稿服务", "https://draft.example/v1", "draft-model");
        ui.creds.insert("openai".into(), "sk-unsaved-secret".into());
        ui.storage_draft.data_dir = "D:\\GlosynDraftData".into();
        ui.storage_draft.dictionary_dir = "D:\\GlosynDraftDict".into();
        ui.draft.hotkeys.panel = "Alt+F13".into();
        ui.draft.glossary = "draft = 草稿".into();
        app.settings_ui = Some(ui);

        app.apply_instant_setting(|s| {
            s.ui_scale = 1.10;
            s.dark_mode = Some(false);
        });

        assert_eq!(app.settings.ui_scale, 1.10);
        assert_eq!(app.settings.dark_mode, Some(false));
        assert_eq!(config::load().unwrap().ui_scale, 1.10);
        let ui = app.settings_ui.as_ref().unwrap();
        assert_eq!(ui.draft.ui_scale, 1.10);
        assert_eq!(ui.original_draft.ui_scale, 1.10);
        assert_eq!(ui.draft.services.custom.len(), 1);
        assert_eq!(ui.draft.services.custom[0].name, "草稿服务");
        assert_eq!(
            ui.draft.services.custom[0].api.base_url,
            "https://draft.example/v1"
        );
        assert_eq!(ui.draft.services.custom[0].api.model, "draft-model");
        assert_eq!(
            ui.creds.get("openai").map(String::as_str),
            Some("sk-unsaved-secret")
        );
        assert_eq!(ui.storage_draft.data_dir, "D:\\GlosynDraftData");
        assert_eq!(ui.storage_draft.dictionary_dir, "D:\\GlosynDraftDict");
        assert_eq!(ui.draft.hotkeys.panel, "Alt+F13");
        assert_eq!(ui.draft.glossary, "draft = 草稿");
        assert!(ui.has_unsaved_changes());
        assert!(ui.saved_at.is_some());
    }

    #[test]
    fn pending_credentials_and_service_deletion_restore_or_roll_back_with_storage() {
        let mut app = GlosynApp::for_test();
        app.open_settings();
        let ui = app.settings_ui.as_mut().unwrap();
        let service = ui
            .draft
            .services
            .add_custom_preset("Test", "http://127.0.0.1:1/v1", "test");
        let Service::Custom(id) = service else {
            unreachable!()
        };
        let key = service.name();
        ui.creds.insert(key.clone(), "saved-test".into());
        app.save_settings();
        assert_eq!(app.credentials.get(&key), "saved-test");
        let ui = app.settings_ui.as_mut().unwrap();
        let order = ui.draft.services.order.clone();
        ui.visible_secrets.insert(key.clone());
        ui.creds.insert(key.clone(), "replacement-test".into());
        ui.toggle_secret_clear(service, &key);
        assert!(!ui.visible_secrets.contains(&key));
        assert!(ui.edited_credentials(&app.credentials).get(&key).is_empty());
        ui.toggle_service_removal(id);
        assert!(ui.draft_for_save().services.resolve(&key).is_none());
        let pending = SettingsSave::new(ui);
        ui.toggle_service_removal(id);
        assert!(!pending.is_current(ui));
        assert!(ui.cleared.contains(&key));
        assert_eq!(ui.draft.services.order, order);
        ui.toggle_secret_clear(service, &key);
        assert_eq!(
            ui.edited_credentials(&app.credentials).get(&key),
            "replacement-test"
        );
        ui.toggle_service_removal(id);
        app.close_panel();
        assert!(app.settings_ui.as_ref().unwrap().confirm_discard);
        app.close_settings();
        assert!(app.settings.services.resolve(&key).is_some());
        assert_eq!(app.credentials.get(&key), "saved-test");

        app.open_settings();
        let old_dir = config::data_dir();
        let destination = tempfile::tempdir().unwrap();
        let path = destination.path().join("settings.json");
        std::fs::write(&path, "{invalid").unwrap();
        let ui = app.settings_ui.as_mut().unwrap();
        ui.storage_draft.data_dir = destination.path().display().to_string();
        ui.toggle_service_removal(id);
        app.save_settings();
        let ui = app.settings_ui.as_mut().unwrap();
        assert!(ui.error.is_some() && ui.saved_at.is_none());
        assert!(ui.removed_services.contains(&id) && ui.has_unsaved_changes());
        assert_eq!(ui.storage_draft.effective_data_dir(), destination.path());
        assert_eq!(config::data_dir(), old_dir);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{invalid");
        assert_eq!(
            Credentials::load(&app.settings.services).get(&key),
            "saved-test"
        );
        let original = app.settings.services.clone();
        ui.storage_draft = ui.original_storage.clone();
        app.save_settings();
        assert!(app.settings.services.resolve(&key).is_none());
        assert!(Credentials::load(&original).get(&key).is_empty());
        assert!(!app.settings_ui.as_ref().unwrap().has_unsaved_changes());
    }

    #[test]
    fn probe_events_are_inert_until_requested_and_finish_in_place() {
        let mut app = GlosynApp::for_test();
        app.handle_app_event(AppEvent::WindowProbeCountdown(1));
        assert!(app.probe_countdown.is_none() && app.probe_status.is_none());
        app.probe_countdown = Some(3);
        for remaining in [2, 1, 0] {
            app.handle_app_event(AppEvent::WindowProbeCountdown(remaining));
            assert_eq!(app.probe_countdown, Some(remaining));
        }
        app.handle_app_event(AppEvent::WindowProbeFinished(Err("测试窗口已关闭".into())));
        assert!(app.probe_countdown.is_none() && app.notice.is_none());
        assert_eq!(app.probe_status, Some(Err("测试窗口已关闭".into())));
    }

    #[test]
    fn resetting_storage_dir_preserves_other_settings_drafts() {
        let mut app = GlosynApp::for_test();
        let mut ui = SettingsUi::new(&app.settings, &app.credentials, Mode::Bubble);
        ui.storage_draft.data_dir = "D:\\GlosynDraftData".into();
        ui.storage_draft.dictionary_dir = "D:\\GlosynDraftDict".into();
        ui.draft.glossary = "draft = 草稿".into();
        ui.draft.hotkeys.panel = "Alt+F13".into();
        ui.draft.dark_mode = Some(false);
        app.settings.dark_mode = Some(true);
        app.dark = false;
        app.settings_ui = Some(ui);

        app.reset_storage_dir_to_default();

        let ui = app.settings_ui.as_ref().unwrap();
        assert!(ui.storage_draft.data_dir.is_empty());
        assert_eq!(ui.storage_draft.dictionary_dir, "D:\\GlosynDraftDict");
        assert_eq!(ui.draft.glossary, "draft = 草稿");
        assert_eq!(ui.draft.hotkeys.panel, "Alt+F13");
        assert_eq!(ui.draft.dark_mode, Some(false));
        assert!(!app.dark);
        assert!(ui.has_unsaved_changes());
    }

    #[test]
    fn instant_setting_on_clean_draft_leaves_nothing_to_save() {
        let mut app = GlosynApp::for_test();
        app.settings_ui = Some(SettingsUi::new(
            &app.settings,
            &app.credentials,
            Mode::Bubble,
        ));
        app.apply_instant_setting(|s| s.auto_translate_ms = 350);
        let ui = app.settings_ui.as_ref().unwrap();
        assert_eq!(ui.draft.auto_translate_ms, 350);
        assert_eq!(ui.original_draft.auto_translate_ms, 350);
        assert!(!ui.has_unsaved_changes());
        assert!(ui.error.is_none());
        assert!(ui.saved_at.is_some());
    }

    #[test]
    fn instant_setting_rejects_invalid_language_pair_without_saving() {
        let mut app = GlosynApp::for_test();
        app.settings_ui = Some(SettingsUi::new(
            &app.settings,
            &app.credentials,
            Mode::Bubble,
        ));
        app.apply_instant_setting(|s| {
            s.language_pair = Some(languages::LanguagePair {
                native: "zh-HANS".into(),
                foreign: "zh-HANS".into(),
            });
            s.ui_scale = 1.10;
        });
        assert_eq!(app.settings.ui_scale, 1.0);
        assert!(app.settings.language_pair.is_none());
        let ui = app.settings_ui.as_ref().unwrap();
        assert!(ui.error.is_some());
        assert_eq!(ui.draft.ui_scale, 1.0);
        assert!(ui.saved_at.is_none());
    }

    #[test]
    fn translation_settings_changed_ignores_ui_only_settings() {
        let base = Settings::default();
        let mut next = base.clone();
        next.ui_scale = 1.22;
        next.dark_mode = Some(false);
        next.bubble_width = 600.0;
        next.diagnostics_logging = true;
        next.update.include_prerelease = true;
        assert!(!translation_settings_changed(&base, &next));

        let mut next = base.clone();
        next.llm_profile = "academic".into();
        assert!(translation_settings_changed(&base, &next));

        let mut next = base.clone();
        next.identifier.strip_markdown = !base.identifier.strip_markdown;
        assert!(translation_settings_changed(&base, &next));

        let mut next = base.clone();
        next.services.enabled.clear();
        assert!(translation_settings_changed(&base, &next));

        let mut next = base.clone();
        next.services.order.reverse();
        next.direct_replacement = !base.direct_replacement;
        assert!(!translation_settings_changed(&base, &next));
    }

    #[test]
    fn settings_refresh_prunes_deferred_services_and_preserves_active_profile_override() {
        let mut app = GlosynApp::for_test();
        app.settings.services.enabled = vec![Service::Google.name()];
        app.bubble.llm_profile_override = Some("academic".into());
        let mut run = TranslationRun::fixture(9, "hello", "en", "zh-HANS");
        run.deferred_services = vec![Service::Google, Service::YoudaoWeb];
        app.active_run = Some(run);
        app.refresh_active_run_settings();
        let run = app.active_run.as_ref().unwrap();
        assert_eq!(run.deferred_services, vec![Service::Google]);
        assert_eq!(run.settings.llm_profile, "academic");
    }

    #[test]
    fn deferred_services_use_cache_before_runtime_and_never_leave_stuck_cards() {
        let mut cached = GlosynApp::for_test();
        cached.settings.history_enabled = true;
        let mut run = TranslationRun::fixture(10, "hello", "en", "zh-HANS");
        run.deferred_services = vec![Service::Google];
        let key = QueryKey::new(&run.request, Service::Google, &run.settings);
        cached.translation_cache.insert(
            key,
            &translate::ProviderResult {
                text: "你好".into(),
                ..Default::default()
            },
        );
        cached.active_run = Some(run);
        cached.dispatch_deferred_services();
        assert!(cached.bubble.cards.iter().any(|card| {
            card.service == Service::Google && card.complete() && card.text == "你好"
        }));
        assert!(!cached.bubble.cards.iter().any(|card| card.streaming));
        assert!(cached.translation_handles.is_empty());

        let mut no_runtime = GlosynApp::for_test();
        no_runtime.settings.history_enabled = false;
        let mut run = TranslationRun::fixture(11, "hello", "en", "zh-HANS");
        run.deferred_services = vec![Service::Google];
        no_runtime.active_run = Some(run);
        no_runtime.dispatch_deferred_services();
        assert!(no_runtime.bubble.cards.is_empty());
        assert_eq!(
            no_runtime.active_run.as_ref().unwrap().deferred_services,
            vec![Service::Google]
        );
    }

    #[test]
    fn bubble_width_clamps_and_syncs_drafts_without_persisting_on_drag() {
        let mut app = GlosynApp::for_test();
        app.settings_ui = Some(SettingsUi::new(
            &app.settings,
            &app.credentials,
            Mode::Bubble,
        ));

        app.set_bubble_width(9999.0, false);
        assert_eq!(app.settings.bubble_width, 820.0);
        app.set_bubble_width(300.0, false);
        assert_eq!(app.settings.bubble_width, 400.0);
        assert_eq!(app.bubble_width(), 400.0);
        let ui = app.settings_ui.as_ref().unwrap();
        assert_eq!(ui.draft.bubble_width, 400.0);
        assert_eq!(ui.original_draft.bubble_width, 400.0);
        assert!(!ui.has_unsaved_changes());

        app.set_bubble_width(520.0, true);
        assert_eq!(app.settings.bubble_width, 520.0);
        assert_eq!(app.bubble_width(), 520.0);
        assert_eq!(config::load().unwrap().bubble_width, 520.0);
        let ui = app.settings_ui.as_ref().unwrap();
        assert_eq!(ui.draft.bubble_width, 520.0);
        assert_eq!(ui.original_draft.bubble_width, 520.0);
        assert!(!ui.has_unsaved_changes());

        app.reset_bubble_width();
        assert_eq!(app.settings.bubble_width, config::DEFAULT_BUBBLE_WIDTH);
        assert_eq!(
            config::load().unwrap().bubble_width,
            config::DEFAULT_BUBBLE_WIDTH
        );
    }

    #[test]
    fn pause_selection_is_runtime_only_and_updates_trigger_config() {
        let mut app = GlosynApp::for_test();
        app.settings.pin_follow_selection = true;
        let saved = app.settings.clone();
        assert!(!app.selection_paused);
        assert!(!app.trigger_config().paused);

        app.toggle_pause_selection();
        assert!(app.selection_paused);
        assert!(app.trigger_config().paused);
        assert_eq!(app.settings, saved);
        let paused = app.tray_menu_state.lock().unwrap().clone();
        assert!(paused.selection_paused && paused.pin_follow_selection);

        app.toggle_pause_selection();
        assert!(!app.selection_paused);
        assert!(!app.trigger_config().paused);
        let resumed = app.tray_menu_state.lock().unwrap().clone();
        assert!(!resumed.selection_paused && resumed.pin_follow_selection);
        assert_eq!(app.settings, saved);
    }

    #[test]
    fn slash_commands_chain_language_and_style_and_ignore_paths() {
        let mut app = GlosynApp::for_test();
        app.mode = Mode::Bubble;
        app.bubble.source = "/ja /tech hello".into();
        app.bubble.dirty = true;
        app.submit();
        assert_eq!(app.bubble.target_lang, "ja");
        assert!(app.bubble.target_lang_manual);
        assert_eq!(
            app.bubble.llm_profile_override.as_deref(),
            Some("technical")
        );
        assert_eq!(app.bubble.source, "hello");

        app.bubble.source = "/usr/local/bin".into();
        app.bubble.dirty = true;
        app.submit();
        assert_eq!(app.bubble.source, "/usr/local/bin");

        app.apply_slash_suggestion("/en", true);
        assert_eq!(app.bubble.source, "/en ");
        assert!(app.bubble.dirty);

        app.bubble.source = "/settings".into();
        app.bubble.dirty = true;
        app.submit();
        assert_eq!(app.mode, Mode::Settings);
        assert!(app.bubble.source.is_empty());

        // Deeply repeated chain must reject cleanly without mutating state or forwarding `/ja ...`.
        app.mode = Mode::Bubble;
        app.bubble.target_lang = "en".into();
        let huge = format!("{}tail", "/ja ".repeat(200));
        app.bubble.source = huge.clone();
        app.bubble.dirty = true;
        app.submit();
        assert_eq!(app.bubble.target_lang, "en");
        assert_eq!(app.bubble.source, huge);
        assert!(
            app.notice
                .as_ref()
                .is_some_and(|n| n.error && n.text.contains("过长"))
        );

        // Standalone `/polish` without text prompts user instead of pretending state switched.
        app.bubble.source = "/polish".into();
        app.bubble.dirty = true;
        app.submit();
        assert_eq!(app.bubble.source, "/polish");
        assert!(
            app.notice
                .as_ref()
                .is_some_and(|n| !n.error && n.text.contains("/polish"))
        );
    }

    #[test]
    fn blocked_slash_submit_preserves_input_and_ui_direction() {
        let mut app = GlosynApp::for_test();
        app.bubble.source = "/ja /tech hello".into();
        app.bubble.dirty = true;
        app.bubble.target_lang = "en".into();
        app.bubble.target_lang_manual = false;
        app.bubble.llm_profile_override = Some("academic".into());
        app.history_busy = true;

        app.submit();

        assert_eq!(app.bubble.source, "/ja /tech hello");
        assert_eq!(app.bubble.target_lang, "en");
        assert!(!app.bubble.target_lang_manual);
        assert_eq!(app.bubble.llm_profile_override.as_deref(), Some("academic"));
        assert!(app.active_run.is_none());
    }

    #[test]
    fn disabled_anki_slash_consumes_command_before_redirecting_to_settings() {
        let mut app = GlosynApp::for_test();
        app.settings.anki.enabled = false;
        app.mode = Mode::Bubble;
        app.bubble.source = "/anki ".into();
        app.bubble.dirty = true;

        app.run_slash_action(crate::slash::SlashAction::Anki);

        assert_eq!(app.mode, Mode::Settings);
        assert!(app.bubble.source.is_empty());
        assert!(!app.bubble.dirty);
        app.settings.anki.enabled = true;
        app.mode = Mode::Bubble;
        app.set_target_language("fr");
        assert!(app.bubble.source.is_empty());
        assert!(!app.anki_syncing);
        assert!(app.anki_status.is_none());
    }
}
