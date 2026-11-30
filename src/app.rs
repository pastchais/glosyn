//! Application state, event loop, tray icon, global hotkeys and window modes.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, mpsc as std_mpsc};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver as CrossbeamReceiver, unbounded as crossbeam_unbounded};
use egui::{Pos2, Vec2, ViewportCommand};
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tray_icon::{TrayIcon, TrayIconBuilder};

use crate::audio;
use crate::config::{self, Settings};
use crate::history::{HistoryEntry, HistoryStore};
use crate::keys::Credentials;
use crate::langdetect;
use crate::languages;
use crate::platform;
use crate::screen;
use crate::selection;
use crate::theme::{self, Palette};
use crate::translate::{self, Request, RunEvent, Service, TranslateError, providers};
use crate::trigger::{self, TriggerConfig, TriggerEvent, TriggerHandle};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Hidden,
    Badge,
    Bubble,
    Settings,
    Snip,
    Minimal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsTab {
    General,
    Services,
    Hotkeys,
    About,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HotkeyAction {
    Panel,
    Ocr,
    Selection,
    Minimal,
}

/// Width of the transient minimal translation window.
pub const MINIMAL_WIDTH: f32 = 420.0;
/// Keep the minimal window below this height; longer content scrolls.
pub const MINIMAL_MAX_HEIGHT: f32 = 560.0;
/// Logical size of the non-activating selection micro-badge.
pub const BADGE_SIZE: f32 = 30.0;

pub struct CardState {
    pub service: Service,
    pub run_id: u64,
    pub text: String,
    pub streaming: bool,
    pub error: Option<String>,
    pub detected_lang: String,
    pub dictionary: Option<translate::DictionaryEntry>,
    pub collapsed: bool,
    pub copied_at: Option<Instant>,
    pub copied_style: Option<String>,
    pub finished: bool,
    pub started_at: Option<Instant>,
    pub elapsed: Option<Duration>,
}

impl CardState {
    pub fn new(service: Service) -> Self {
        Self {
            service,
            run_id: 0,
            text: String::new(),
            streaming: false,
            error: None,
            detected_lang: String::new(),
            dictionary: None,
            collapsed: false,
            copied_at: None,
            copied_style: None,
            finished: false,
            started_at: None,
            elapsed: None,
        }
    }

    pub fn is_terminal(&self) -> bool {
        self.finished || (!self.streaming && (self.error.is_some() || !self.text.is_empty()))
    }

    /// Provider skipped this request (e.g. dictionary lookup with no entry).
    pub fn is_suppressed(&self) -> bool {
        self.finished && !self.streaming && self.text.is_empty() && self.error.is_none()
    }
}

#[derive(Default)]
pub struct BubbleState {
    pub source: String,
    pub source_lang: String,
    pub target_lang: String,
    pub target_lang_manual: bool,
    pub detected: String,
    pub cards: Vec<CardState>,
    pub pinned: bool,
    pub last_edit: Option<Instant>,
    pub dirty: bool,
    pub show_services: bool,
    pub show_history: bool,
    pub history_starred_only: bool,
    pub history_query: String,
    pub focus_composer: bool,
    pub recognizing: bool,
    pub source_copied_at: Option<Instant>,
    pub source_copied_style: Option<String>,
    pub lexical: Option<translate::DictionaryEntry>,
    /// Temporary translation style override for the active Bubble session (`None` uses Settings default).
    pub llm_profile_override: Option<String>,
    pub height_anim_gen: u64,
}

pub struct BadgeState {
    pub text: String,
    pub anchor_phys: (i32, i32),
    pub badge_phys_rect: (i32, i32, i32, i32),
    pub monitor_scale: f32,
    pub source_hwnd: isize,
    pub shown_at: Instant,
}

impl Default for BadgeState {
    fn default() -> Self {
        Self {
            text: String::new(),
            anchor_phys: (0, 0),
            badge_phys_rect: (0, 0, 0, 0),
            monitor_scale: 1.0,
            source_hwnd: 0,
            shown_at: Instant::now(),
        }
    }
}

#[derive(Default)]
pub struct MinimalState {
    pub text: String,
    pub error: Option<String>,
    pub loading: bool,
    pub recognizing: bool,
    pub streaming: bool,
    pub best_rank: Option<usize>,
    pub best_finalized: bool,
    pub pinned: bool,
    pub copied_at: Option<Instant>,
    pub copied_style: Option<String>,
    pub dictionary: Option<translate::DictionaryEntry>,
    pub service: Option<Service>,
    pub elapsed: Option<Duration>,
    pub height_anim_gen: u64,
}

#[derive(Default)]
pub struct SnipState {
    pub screenshot: Option<screen::Screenshot>,
    pub texture: Option<egui::TextureHandle>,
    pub start: Option<Pos2>,
    pub current: Option<Pos2>,
    pub busy: bool,
    pub return_mode: Mode,
    pub anchor_in_place: bool,
}

pub struct TestState {
    pub request_id: u64,
    pub running: bool,
    pub ok: bool,
    pub message: String,
}

pub struct SettingsUi {
    pub tab: SettingsTab,
    pub return_mode: Mode,
    pub draft: Settings,
    pub original_draft_json: String,
    pub storage_draft: config::StoragePaths,
    pub original_storage: config::StoragePaths,
    pub creds: HashMap<String, String>,
    pub cleared: HashSet<String>,
    pub expanded: Option<Service>,
    pub scroll_to_service: Option<Service>,
    pub tests: HashMap<Service, TestState>,
    pub error: Option<String>,
    pub recording: Option<String>,
    pub configured: HashSet<String>,
    pub saved_at: Option<Instant>,
    pub confirm_discard: bool,
    pub visible_secrets: HashSet<String>,
    pub copied_path_at: Option<Instant>,
    pub copied_dict_path_at: Option<Instant>,
    pub copied_version_at: Option<Instant>,
}

impl SettingsUi {
    fn new(settings: &Settings, credentials: &Credentials, return_mode: Mode) -> Self {
        let cur_storage = config::storage_paths();
        Self {
            tab: SettingsTab::General,
            return_mode,
            draft: settings.clone(),
            original_draft_json: serde_json::to_string(settings).unwrap_or_default(),
            storage_draft: cur_storage.clone(),
            original_storage: cur_storage,
            creds: HashMap::new(),
            cleared: HashSet::new(),
            expanded: None,
            scroll_to_service: None,
            tests: HashMap::new(),
            error: None,
            recording: None,
            configured: credentials.configured(),
            saved_at: None,
            confirm_discard: false,
            visible_secrets: HashSet::new(),
            copied_path_at: None,
            copied_dict_path_at: None,
            copied_version_at: None,
        }
    }

    pub fn has_unsaved_changes(&self) -> bool {
        let draft_changed =
            serde_json::to_string(&self.draft).unwrap_or_default() != self.original_draft_json;
        let storage_changed = self.storage_draft.normalized() != self.original_storage;
        let creds_changed = self.creds.values().any(|v| !v.trim().is_empty());
        draft_changed || storage_changed || creds_changed || !self.cleared.is_empty()
    }
}

pub struct Hotkeys {
    manager: GlobalHotKeyManager,
    registered: Vec<HotKey>,
    suspended: bool,
    map: HashMap<u32, HotkeyAction>,
    pub effective: HashMap<HotkeyAction, String>,
    pub errors: Vec<String>,
}

impl Hotkeys {
    fn suspend(&mut self) {
        if self.suspended {
            return;
        }
        for hotkey in &self.registered {
            let _ = self.manager.unregister(*hotkey);
        }
        self.suspended = true;
    }

    fn resume(&mut self) {
        if !self.suspended {
            return;
        }
        self.registered.retain(|key| {
            if self.manager.register(*key).is_ok() {
                return true;
            }
            if let Some(action) = self.map.remove(&key.id())
                && let Some(text) = self.effective.remove(&action)
            {
                self.errors
                    .push(format!("快捷键 {text} 无法恢复注册，请在设置中修改。"));
            }
            false
        });
        self.suspended = false;
    }
}

impl Hotkeys {
    fn action(&self, id: u32) -> Option<HotkeyAction> {
        self.map.get(&id).copied()
    }
}

pub struct Notice {
    pub text: String,
    pub error: bool,
    pub created: Instant,
}

pub enum AppEvent {
    Selection {
        seq: u64,
        result: Result<String, String>,
    },
    Ocr {
        seq: u64,
        result: Result<String, String>,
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
        entry: Option<translate::DictionaryEntry>,
    },
    UpdateChecked {
        manual: bool,
        result: Result<Option<crate::updater::ReleaseInfo>, String>,
    },
    UpdateProgress {
        downloaded: u64,
        total: Option<u64>,
        source: String,
    },
    UpdateStaged {
        info: crate::updater::ReleaseInfo,
        manual: bool,
        result: Result<crate::updater::StagedUpdate, String>,
    },
    UpdateInstalled {
        info: crate::updater::ReleaseInfo,
        result: Result<(), String>,
    },
    Wakeup {
        open_settings: bool,
    },
}

enum TrayEvent {
    Action(platform::TrayMenuAction),
}

struct TranslationRun {
    id: u64,
    source: String,
    source_lang: String,
    target_lang: String,
}

pub struct GlosynApp {
    pub settings: Settings,
    pub credentials: Credentials,
    pub history: HistoryStore,
    pub mode: Mode,
    pub badge: BadgeState,
    pub bubble: BubbleState,
    pub minimal: MinimalState,
    pub snip: SnipState,
    pub settings_ui: Option<SettingsUi>,
    pub update_state: crate::updater::UpdateState,
    pub dismissed_update_tag: Option<String>,
    pub notice: Option<Notice>,
    pub dark: bool,
    pub dwm_rounded: bool,
    pub hotkey_errors: Vec<String>,
    pub runtime: Option<tokio::runtime::Runtime>,
    ctx: egui::Context,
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
    tray_menu_state: Arc<Mutex<platform::TrayMenuState>>,
    tray_rx: CrossbeamReceiver<TrayEvent>,
    hotkey_rx: CrossbeamReceiver<GlobalHotKeyEvent>,
    next_run_id: u64,
    capture_seq: u64,
    active_run: Option<TranslationRun>,
    active_is_minimal: bool,
    quitting: bool,
    translation_handles: HashMap<Service, tokio::task::JoinHandle<()>>,
    lexical_handle: Option<tokio::task::JoinHandle<()>>,
    next_auto_update_check: Option<Instant>,
    applied_mode: Option<Mode>,
    last_sent_size: Option<(Mode, Vec2)>,
    last_pixels_per_point: f32,
    pub bubble_height: f32,
    pub minimal_height: f32,
    pub minimal_scroll_generation: u64,
    reveal_pending: bool,
    reveal_started: Option<Instant>,
    pending_resize_frames: u8,
    resize_queued_pass: Option<u64>,
    suppress_focus_restore_once: bool,
    settings_refocus_at: Option<Instant>,
    hide_after: Option<Instant>,
    last_focused: bool,
    last_focused_at: Option<Instant>,
    focus_grace: Instant,
    previous_foreground: isize,
}

impl Drop for GlosynApp {
    fn drop(&mut self) {
        platform::destroy_window(self.tray_popup_hwnd);
    }
}

impl GlosynApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let settings = config::load();
        let dark = settings.dark_mode.unwrap_or_else(platform::is_dark_mode);
        theme::install_scaled(&cc.egui_ctx, dark, settings.ui_scale);
        let credentials = Credentials::load(&settings.services);
        let history = HistoryStore::load();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .ok();
        let (run_tx, run_rx) = unbounded_channel();
        let (event_tx, event_rx) = std_mpsc::channel();
        let (tray_tx, tray_rx) = crossbeam_unbounded();
        let (hotkey_tx, hotkey_rx) = crossbeam_unbounded();
        {
            let wake_tx = event_tx.clone();
            let wake_ctx = cc.egui_ctx.clone();
            platform::spawn_wakeup_listener(move |open_settings| {
                let _ = wake_tx.send(AppEvent::Wakeup { open_settings });
                wake_ctx.request_repaint();
            });
        }
        {
            let hotkey_ctx = cc.egui_ctx.clone();
            std::thread::spawn(move || {
                let receiver = GlobalHotKeyEvent::receiver();
                while let Ok(event) = receiver.recv() {
                    let _ = hotkey_tx.send(event);
                    hotkey_ctx.request_repaint();
                }
            });
        }
        let (trigger_handle, trigger_rx) = {
            let trig_ctx = cc.egui_ctx.clone();
            trigger::spawn(
                build_trigger_config(&settings),
                Arc::new(move || trig_ctx.request_repaint()),
            )
        };
        let hotkeys = build_hotkeys(&settings);
        let mut hotkey_errors = hotkeys
            .as_ref()
            .map(|h| h.errors.clone())
            .unwrap_or_default();
        let tray_menu_state = Arc::new(Mutex::new(build_tray_menu_state(
            hotkeys.as_ref(),
            &hotkey_errors,
            &crate::updater::UpdateState::Idle,
        )));
        let tray_popup_hwnd = platform::create_tray_popup_host();
        {
            use std::sync::atomic::{AtomicBool, Ordering};
            let icon_ctx = cc.egui_ctx.clone();
            let menu_state_ref = tray_menu_state.clone();
            let menu_open = Arc::new(AtomicBool::new(false));
            tray_icon::TrayIconEvent::set_event_handler(Some(
                move |event: tray_icon::TrayIconEvent| match event {
                    tray_icon::TrayIconEvent::Click {
                        button: tray_icon::MouseButton::Left,
                        button_state: tray_icon::MouseButtonState::Up,
                        ..
                    } => {
                        let _ = tray_tx.send(TrayEvent::Action(platform::TrayMenuAction::Open));
                        icon_ctx.request_repaint();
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
                            icon_ctx.request_repaint();
                        }
                    }
                    _ => {}
                },
            ));
        }
        let tray_dark = platform::is_system_dark_mode();
        let tray = build_tray(&hotkey_errors, tray_dark);
        if tray.is_none() {
            hotkey_errors.push("托盘图标创建失败，请重启 Glosyn 后重试。".into());
        }
        let _ = platform::set_autostart(settings.open_at_login);

        let hidden = std::env::args().any(|arg| arg == "--hidden");
        let start_settings = std::env::args().any(|arg| arg == "--settings");
        let initial_update_due = settings
            .update
            .auto_check
            .then(|| Instant::now() + Duration::from_secs(6));
        let mut app = Self {
            settings,
            credentials,
            history,
            mode: if hidden {
                Mode::Hidden
            } else if start_settings {
                Mode::Settings
            } else {
                Mode::Bubble
            },
            badge: BadgeState::default(),
            bubble: BubbleState {
                source_lang: "auto".into(),
                target_lang: String::new(),
                ..Default::default()
            },
            minimal: MinimalState::default(),
            snip: SnipState::default(),
            settings_ui: None,
            update_state: crate::updater::UpdateState::Idle,
            dismissed_update_tag: None,
            notice: None,
            dark,
            dwm_rounded: false,
            hotkey_errors,
            runtime,
            ctx: cc.egui_ctx.clone(),
            run_tx,
            run_rx,
            event_tx,
            event_rx,
            hotkeys,
            hotkey_recording: false,
            trigger_handle: Some(trigger_handle),
            trigger_rx,
            _tray: tray,
            tray_dark,
            tray_popup_hwnd,
            tray_menu_state,
            tray_rx,
            hotkey_rx,
            next_run_id: 1,
            capture_seq: 0,
            active_run: None,
            active_is_minimal: false,
            quitting: false,
            translation_handles: HashMap::new(),
            lexical_handle: None,
            next_auto_update_check: initial_update_due,
            applied_mode: None,
            last_sent_size: None,
            last_pixels_per_point: cc.egui_ctx.pixels_per_point(),
            bubble_height: 156.0,
            minimal_height: 112.0,
            minimal_scroll_generation: 0,
            reveal_pending: false,
            reveal_started: None,
            pending_resize_frames: 0,
            resize_queued_pass: None,
            suppress_focus_restore_once: false,
            settings_refocus_at: None,
            hide_after: None,
            last_focused: false,
            last_focused_at: None,
            focus_grace: Instant::now(),
            previous_foreground: 0,
        };
        app.bubble.target_lang = app.settings.target_language.clone();
        app.bubble.focus_composer = !hidden && !start_settings;
        if app.settings.service_enabled("dictionary") {
            translate::dictionary::warm_up();
        }
        if let Some(warning) = app.hotkey_errors.first() {
            app.notify(warning.clone(), true);
        } else if !hidden && std::env::args().any(|arg| arg == "--updated-from") {
            app.notify(
                format!("已自动更新至 v{}", env!("CARGO_PKG_VERSION")),
                false,
            );
        }
        if start_settings {
            app.settings_ui = Some(SettingsUi::new(
                &app.settings,
                &app.credentials,
                Mode::Hidden,
            ));
        }
        app
    }

    #[cfg(test)]
    pub(crate) fn for_test(ctx: egui::Context) -> Self {
        let settings = Settings::default();
        let (run_tx, run_rx) = unbounded_channel();
        let (event_tx, event_rx) = std_mpsc::channel();
        let (_tray_tx, tray_rx) = crossbeam_unbounded();
        let (_hotkey_tx, hotkey_rx) = crossbeam_unbounded();
        let (_trigger_tx, trigger_rx) = crossbeam_unbounded();
        let mut app = Self {
            settings,
            credentials: Credentials::default(),
            history: HistoryStore::default(),
            mode: Mode::Bubble,
            badge: BadgeState::default(),
            bubble: BubbleState {
                source_lang: "auto".into(),
                target_lang: "zh-HANS".into(),
                ..Default::default()
            },
            minimal: MinimalState::default(),
            snip: SnipState::default(),
            settings_ui: None,
            update_state: crate::updater::UpdateState::Idle,
            dismissed_update_tag: None,
            notice: None,
            dark: true,
            dwm_rounded: false,
            hotkey_errors: Vec::new(),
            runtime: None,
            ctx,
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
            tray_menu_state: Arc::new(Mutex::new(platform::TrayMenuState::default())),
            tray_rx,
            hotkey_rx,
            next_run_id: 1,
            capture_seq: 0,
            active_run: None,
            active_is_minimal: false,
            quitting: false,
            translation_handles: HashMap::new(),
            lexical_handle: None,
            next_auto_update_check: None,
            applied_mode: Some(Mode::Bubble),
            last_sent_size: None,
            last_pixels_per_point: 1.0,
            bubble_height: 156.0,
            minimal_height: 112.0,
            minimal_scroll_generation: 0,
            reveal_pending: false,
            reveal_started: None,
            pending_resize_frames: 0,
            resize_queued_pass: None,
            suppress_focus_restore_once: false,
            settings_refocus_at: None,
            hide_after: None,
            last_focused: true,
            last_focused_at: Some(Instant::now()),
            focus_grace: Instant::now(),
            previous_foreground: 0,
        };
        app.bubble.target_lang = app.settings.target_language.clone();
        app
    }

    pub fn palette(&self) -> Palette {
        theme::palette(self.dark)
    }

    pub fn active_ui_scale(&self) -> f32 {
        let raw = self
            .settings_ui
            .as_ref()
            .map(|s| s.draft.ui_scale)
            .unwrap_or(self.settings.ui_scale);
        theme::clamp_scale(raw)
    }

    pub fn bubble_width(&self) -> f32 {
        (480.0 * self.active_ui_scale()).round()
    }

    pub fn minimal_width(&self) -> f32 {
        (MINIMAL_WIDTH * self.active_ui_scale()).round()
    }

    pub fn badge_size(&self) -> f32 {
        (BADGE_SIZE * self.active_ui_scale()).round().max(28.0)
    }

    pub fn max_bubble_height(&self) -> f32 {
        active_monitor_work_height()
            .map(|h| (h - 28.0).clamp(260.0, 760.0))
            .unwrap_or(760.0)
    }

    pub fn max_minimal_height(&self) -> f32 {
        let cap = (MINIMAL_MAX_HEIGHT * self.active_ui_scale().max(1.0)).round();
        active_monitor_work_height()
            .map(|h| (h - 28.0).clamp(180.0, cap))
            .unwrap_or(cap)
    }

    /// Software corner radius for outer window backgrounds and borders.
    /// When Windows 11 DWM (`DWMWCP_ROUND`) is active, DWM already clips the
    /// rounded perimeter and renders the native border, so egui paints flush
    /// (`0`) to avoid double borders and mismatched corner curves.
    pub fn panel_corner_radius(&self, fallback: u8) -> u8 {
        if self.dwm_rounded { 0 } else { fallback }
    }

    /// Inner container corner radius kept concentric with the outer panel frame
    /// (`R_inner <= R_outer`) so cards never appear rounder than a Win11 8pt window.
    pub fn card_corner_radius(&self, fallback: u8) -> u8 {
        if self.dwm_rounded {
            fallback.min(8)
        } else {
            fallback
        }
    }

    pub fn effective_hotkeys(&self) -> Option<&HashMap<HotkeyAction, String>> {
        self.hotkeys.as_ref().map(|hotkeys| &hotkeys.effective)
    }

    /// Short content fade used when a panel is revealed. Starts at `0.24` (never
    /// `0.0`) on the first frame after geometry settles to avoid a blank blink.
    pub fn reveal_opacity(&mut self, ctx: &egui::Context) -> f32 {
        if self.reveal_pending {
            self.reveal_pending = false;
            self.reveal_started = Some(Instant::now());
        }
        let Some(start) = self.reveal_started else {
            return 1.0;
        };
        let t = (start.elapsed().as_secs_f32() / 0.13).clamp(0.0, 1.0);
        if t >= 1.0 {
            self.reveal_started = None;
            return 1.0;
        }
        ctx.request_repaint_after(Duration::from_millis(16));
        let inv = 1.0 - t;
        0.24 + 0.76 * (1.0 - inv * inv * inv)
    }

    fn viewport_ready(&mut self, ctx: &egui::Context) -> bool {
        if self.pending_resize_frames == 0 {
            return true;
        }
        // `ViewportCommand::InnerSize` queued earlier in this same `update()` pass
        // will only be processed after `update()` returns; wait for the next pass.
        let pass = ctx.cumulative_pass_nr();
        if self.resize_queued_pass == Some(pass) {
            ctx.request_repaint();
            return false;
        }
        let rect = ctx.screen_rect();
        let matches = match (self.mode, self.last_sent_size) {
            (Mode::Hidden, _) => true,
            (mode, Some((sent_mode, target))) if sent_mode == mode => {
                (rect.width() - target.x).abs() <= 28.0
                    && rect.height() >= (target.y - 48.0).max(24.0)
            }
            (Mode::Badge, _) => (rect.width() - self.badge_size()).abs() <= 16.0,
            (Mode::Bubble, _) => {
                (rect.width() - self.bubble_width()).abs() <= 28.0 && rect.height() >= 100.0
            }
            (Mode::Minimal, _) => {
                (rect.width() - self.minimal_width()).abs() <= 28.0 && rect.height() >= 70.0
            }
            (Mode::Settings, _) => rect.width() >= 600.0 && rect.height() >= 380.0,
            (Mode::Snip, _) => rect.width() >= 320.0 && rect.height() >= 240.0,
        };
        if matches {
            self.pending_resize_frames = 0;
            self.resize_queued_pass = None;
            true
        } else {
            self.pending_resize_frames = self.pending_resize_frames.saturating_sub(1);
            ctx.request_repaint();
            false
        }
    }

    pub fn preview_appearance(
        &mut self,
        ctx: &egui::Context,
        dark_mode: Option<bool>,
        ui_scale: f32,
    ) {
        self.dark = dark_mode.unwrap_or_else(platform::is_dark_mode);
        theme::install_scaled(ctx, self.dark, ui_scale);
        let hwnd = platform::main_window();
        if matches!(
            self.mode,
            Mode::Bubble | Mode::Minimal | Mode::Settings | Mode::Badge
        ) {
            self.dwm_rounded = platform::apply_dwm_panel_frame(hwnd, true, self.dark);
        }
        if self.mode == Mode::Settings {
            let (size, min_size, _) = settings_window_geometry(ui_scale);
            ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(min_size));
            let cur = ctx.screen_rect();
            if cur.width() < min_size.x - 2.0 || cur.height() < min_size.y - 2.0 {
                let target = Vec2::new(cur.width().max(size.x), cur.height().max(size.y));
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(target));
            }
        }
    }

    fn cleanup_settings_overlay(&mut self, ctx: &egui::Context) {
        if self.settings_ui.take().is_some() {
            self.settings_refocus_at = None;
            self.dark = self
                .settings
                .dark_mode
                .unwrap_or_else(platform::is_dark_mode);
            theme::install_scaled(ctx, self.dark, self.settings.ui_scale);
            let hwnd = platform::main_window();
            if hwnd != 0 && matches!(self.mode, Mode::Bubble | Mode::Minimal | Mode::Badge) {
                self.dwm_rounded = platform::apply_dwm_panel_frame(hwnd, true, self.dark);
            }
        }
    }

    /// Active translation style for the Bubble panel: temporary session override
    /// when set, otherwise the persisted default from Settings.
    pub fn active_llm_profile(&self) -> &str {
        self.bubble
            .llm_profile_override
            .as_deref()
            .unwrap_or(self.settings.llm_profile.as_str())
    }

    /// Temporarily adjust the translation style for the active Bubble session
    /// without mutating or overwriting the saved default in `settings.json`.
    pub fn set_temp_llm_profile(&mut self, code: &str) {
        if code == self.settings.llm_profile {
            self.bubble.llm_profile_override = None;
        } else {
            self.bubble.llm_profile_override = Some(code.to_owned());
        }
    }

    pub fn reset_temp_llm_profile(&mut self) {
        self.bubble.llm_profile_override = None;
    }

    pub fn swap_languages(&mut self) -> bool {
        let detected_canon = languages::canonical(&self.bubble.detected).to_owned();
        let detected_swappable = self.bubble.source_lang == "auto"
            && !detected_canon.is_empty()
            && languages::list().iter().any(|l| l == &detected_canon);
        let can_swap = self.bubble.source_lang != "auto" || detected_swappable;
        if !can_swap {
            return false;
        }
        if self.bubble.source_lang == "auto" && detected_swappable {
            self.bubble.source_lang = self.bubble.target_lang.clone();
            self.bubble.target_lang = detected_canon;
        } else {
            std::mem::swap(&mut self.bubble.source_lang, &mut self.bubble.target_lang);
        }
        self.bubble.target_lang_manual = true;
        if !self.bubble.source.trim().is_empty() {
            let text = self.bubble.source.clone();
            let source = self.bubble.source_lang.clone();
            let target = self.bubble.target_lang.clone();
            self.start_translation(text, source, target);
        }
        true
    }

    pub fn load_history_entry(&mut self, entry: HistoryEntry) {
        self.abort_translations();
        audio::stop(Some(&self.ctx));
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
        self.bubble.detected.clear();
        self.bubble.lexical = None;
        self.bubble.dirty = false;
        self.bubble.last_edit = None;
        self.bubble.recognizing = false;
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
        let src = self.bubble.source.trim().to_owned();
        if src.is_empty() {
            return;
        }
        let target = self.bubble.target_lang.clone();
        let best_card = self
            .bubble
            .cards
            .iter()
            .find(|c| !c.is_suppressed() && !c.text.trim().is_empty());
        let phonetic = self
            .bubble
            .cards
            .iter()
            .filter_map(|c| c.dictionary.as_ref())
            .chain(self.bubble.lexical.iter())
            .chain(self.minimal.dictionary.iter())
            .find_map(|d| {
                if !d.us_phonetic.is_empty() {
                    Some(d.us_phonetic.clone())
                } else if !d.uk_phonetic.is_empty() {
                    Some(d.uk_phonetic.clone())
                } else if !d.phonetic.is_empty() {
                    Some(d.phonetic.clone())
                } else {
                    None
                }
            })
            .unwrap_or_default();
        let fallback = best_card
            .map(|c| HistoryEntry {
                source: src.clone(),
                translation: c.text.clone(),
                phonetic: phonetic.clone(),
                source_lang: self.bubble.source_lang.clone(),
                target_lang: target.clone(),
                service: c.service.name(),
                starred: true,
                ..Default::default()
            })
            .or_else(|| {
                (!self.minimal.text.trim().is_empty()).then(|| HistoryEntry {
                    source: src.clone(),
                    translation: self.minimal.text.clone(),
                    phonetic,
                    source_lang: self.bubble.source_lang.clone(),
                    target_lang: target.clone(),
                    service: self.minimal.service.map(Service::name).unwrap_or_default(),
                    starred: true,
                    ..Default::default()
                })
            });
        let starred = self.history.toggle_star(&src, &target, fallback);
        if let Err(err) = self.history.save() {
            self.notify(err, true);
            return;
        }
        if starred {
            self.notify("已收藏至生词本".into(), false);
        } else {
            self.notify("已从生词本移除".into(), false);
        }
    }

    pub fn show_selection_badge(
        &mut self,
        ctx: &egui::Context,
        text: String,
        cursor_phys: (i32, i32),
        source_hwnd: isize,
    ) {
        if !matches!(self.mode, Mode::Hidden | Mode::Badge) {
            return;
        }
        let Some(info) = screen::monitor_at_point(cursor_phys.0, cursor_phys.1) else {
            return;
        };
        let badge_sz = self.badge_size();
        let (lx, ly) = info.physical_to_logical(cursor_phys.0, cursor_phys.1);
        let placed = clamp_in_monitor(&info, lx + 10.0, ly + 12.0, badge_sz, badge_sz);
        let scale = info.scale.max(0.5);
        let bx = info.x + ((placed.x - info.logical_x()) * scale).round() as i32;
        let by = info.y + ((placed.y - info.logical_y()) * scale).round() as i32;
        let bpx = (badge_sz * scale).round() as i32;

        self.previous_foreground = source_hwnd;
        self.badge = BadgeState {
            text,
            anchor_phys: cursor_phys,
            badge_phys_rect: (bx, by, bx + bpx, by + bpx),
            monitor_scale: scale,
            source_hwnd,
            shown_at: Instant::now(),
        };
        if let Some(trig) = &self.trigger_handle {
            trig.set_badge_visible(true);
        }
        ctx.send_viewport_cmd(ViewportCommand::OuterPosition(placed));
        self.set_mode(ctx, Mode::Badge);
    }

    pub fn activate_selection_badge(&mut self, ctx: &egui::Context) {
        if let Some(trig) = &self.trigger_handle {
            trig.set_badge_visible(false);
        }
        let text = std::mem::take(&mut self.badge.text);
        if self.badge.source_hwnd != 0 {
            self.previous_foreground = self.badge.source_hwnd;
        }
        if !text.trim().is_empty() {
            self.open_with_text(ctx, text, self.settings.minimal_translation);
        } else {
            self.request_hide(ctx);
        }
    }

    pub fn clear_bubble(&mut self) {
        audio::stop(Some(&self.ctx));
        self.abort_translations();
        self.minimal = MinimalState::default();
        self.bubble.source.clear();
        self.bubble.cards.clear();
        self.bubble.lexical = None;
        self.bubble.dirty = false;
        self.bubble.last_edit = None;
        self.bubble.recognizing = false;
        self.bubble.source_copied_at = None;
        self.bubble.source_copied_style = None;
        self.bubble.detected.clear();
        self.bubble.target_lang_manual = false;
        self.bubble.target_lang = self.settings.target_language.clone();
        self.bubble.height_anim_gen = self.bubble.height_anim_gen.wrapping_add(1);
        self.bubble_height = 156.0;
        self.bubble.focus_composer = true;
    }

    pub fn on_source_edited(&mut self) {
        self.abort_translations();
        self.bubble.cards.clear();
        self.bubble.lexical = None;
        self.minimal = MinimalState::default();
        self.bubble.recognizing = false;
        self.bubble.source_copied_style = None;
        if self.bubble.source.trim().is_empty() {
            audio::stop(Some(&self.ctx));
            self.bubble.detected.clear();
            self.bubble.dirty = false;
            self.bubble.last_edit = None;
            self.bubble.target_lang_manual = false;
            self.bubble.target_lang = self.settings.target_language.clone();
            self.bubble.height_anim_gen = self.bubble.height_anim_gen.wrapping_add(1);
            self.bubble_height = 156.0;
        } else {
            self.bubble.dirty = true;
            self.bubble.last_edit = Some(Instant::now());
        }
    }

    pub fn paste_and_translate(&mut self, ctx: &egui::Context) {
        let pasted = arboard::Clipboard::new()
            .ok()
            .and_then(|mut cb| cb.get_text().ok())
            .map(|s| s.trim().to_owned())
            .unwrap_or_default();
        if pasted.is_empty() {
            self.notify("剪贴板中没有可用的文本内容。".into(), true);
            return;
        }
        self.bubble.source = pasted.clone();
        self.bubble.focus_composer = true;
        let source = self.bubble.source_lang.clone();
        let target = if source == "auto" {
            String::new()
        } else {
            self.bubble.target_lang.clone()
        };
        self.start_translation(pasted, source, target);
        ctx.request_repaint();
    }

    fn remember_foreground(&mut self) {
        let hwnd = platform::foreground_window();
        if hwnd != 0 && platform::window_process_id(hwnd) != std::process::id() {
            self.previous_foreground = hwnd;
        }
    }

    fn wake_callback(&self) -> std::sync::Arc<dyn Fn() + Send + Sync> {
        let ctx = self.ctx.clone();
        std::sync::Arc::new(move || ctx.request_repaint())
    }

    fn next_capture_seq(&mut self) -> u64 {
        self.capture_seq = self.capture_seq.wrapping_add(1);
        self.capture_seq
    }

    fn sync_system_theme(&mut self, ctx: &egui::Context) {
        if self.settings.dark_mode.is_none() {
            let system_dark = platform::is_dark_mode();
            if system_dark != self.dark {
                self.dark = system_dark;
                theme::install_scaled(ctx, self.dark, self.settings.ui_scale);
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

    pub fn cancel_snip(&mut self, ctx: &egui::Context) {
        self.next_capture_seq();
        let return_mode = self.snip.return_mode;
        self.snip.texture = None;
        self.snip.screenshot = None;
        self.snip.start = None;
        self.snip.current = None;
        self.snip.busy = false;
        self.snip.anchor_in_place = false;
        if return_mode == Mode::Bubble {
            let w = self.bubble_width();
            let max_h = self.max_bubble_height();
            position_bubble(ctx, w, self.bubble_height.clamp(110.0, max_h));
            self.set_mode(ctx, Mode::Bubble);
        } else {
            self.set_mode(ctx, Mode::Hidden);
        }
    }

    pub fn start_ocr_from_snip(
        &mut self,
        ctx: &egui::Context,
        crop: image::RgbaImage,
        anchor_logical: Pos2,
        monitor: &screen::MonitorInfo,
    ) {
        let seq = self.next_capture_seq();
        let use_minimal = self.settings.screenshot_minimal();
        self.abort_translations();
        self.snip.texture = None;
        self.snip.screenshot = None;
        self.snip.busy = true;
        self.snip.anchor_in_place = true;
        self.focus_grace = Instant::now();
        self.last_focused = false;

        if use_minimal {
            let next_gen = self.minimal.height_anim_gen.wrapping_add(1);
            self.active_is_minimal = true;
            self.minimal_height = 108.0;
            self.minimal = MinimalState {
                loading: true,
                recognizing: true,
                height_anim_gen: next_gen,
                ..Default::default()
            };
            self.minimal_scroll_generation = self.minimal_scroll_generation.wrapping_add(1);
            let min_w = self.minimal_width();
            position_in_monitor(
                ctx,
                monitor,
                anchor_logical.x,
                anchor_logical.y,
                min_w,
                self.minimal_height,
            );
            self.set_mode(ctx, Mode::Minimal);
        } else {
            self.active_is_minimal = false;
            self.bubble.source.clear();
            self.bubble.cards.clear();
            self.bubble.detected.clear();
            self.bubble.dirty = false;
            self.bubble.last_edit = None;
            self.bubble.recognizing = true;
            self.bubble.show_services = false;
            self.bubble.focus_composer = false;
            self.bubble.height_anim_gen = self.bubble.height_anim_gen.wrapping_add(1);
            self.bubble_height = 228.0;
            let bub_w = self.bubble_width();
            position_in_monitor(
                ctx,
                monitor,
                anchor_logical.x,
                anchor_logical.y,
                bub_w,
                self.bubble_height,
            );
            self.set_mode(ctx, Mode::Bubble);
        }

        let tx = self.event_sender();
        let wake_ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(AppEvent::Ocr {
                seq,
                result: crate::ocr::recognize(&crop),
            });
            wake_ctx.request_repaint();
        });
    }

    pub(crate) fn set_mode(&mut self, ctx: &egui::Context, mode: Mode) {
        if mode != Mode::Hidden {
            self.hide_after = None;
        }
        self.mode = mode;
        self.applied_mode = None;
        self.last_sent_size = None;
        self.apply_mode(ctx);
    }

    /// Only dispatch `InnerSize` when the requested dimensions actually changed,
    /// avoiding redundant win32 resize commands every animation/streaming frame.
    pub fn sync_window_size(&mut self, ctx: &egui::Context, mode: Mode, size: Vec2) {
        let changed = match self.last_sent_size {
            Some((prev_mode, prev_size)) if prev_mode == mode => {
                (prev_size.x - size.x).abs() > 0.5 || (prev_size.y - size.y).abs() > 0.5
            }
            _ => true,
        };
        if changed {
            self.last_sent_size = Some((mode, size));
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(size));
        }
    }

    /// Hide in two passes: first present a transparent frame at the old size,
    /// then shrink the viewport. Shrinking in the same frame leaves the last
    /// opaque swap-chain buffer on screen as a black rectangle.
    pub(crate) fn request_hide(&mut self, ctx: &egui::Context) {
        if self.mode == Mode::Hidden {
            return;
        }
        let was_badge = self.mode == Mode::Badge;
        if let Some(trig) = &self.trigger_handle {
            trig.set_badge_visible(false);
        }
        audio::stop(None);
        if !was_badge {
            self.remember_foreground();
        }
        self.mode = Mode::Hidden;
        self.bubble.llm_profile_override = None;
        self.reveal_pending = false;
        self.reveal_started = None;
        self.pending_resize_frames = 0;
        self.resize_queued_pass = None;
        if was_badge {
            // Badge never activated the window; don't steal focus when dismissing it.
            self.suppress_focus_restore_once = true;
        }
        // Keep apply_mode from shrinking this frame; the transparent frame is
        // committed first, then the next update applies the 1x1 geometry.
        self.applied_mode = Some(Mode::Hidden);
        self.settings_refocus_at = None;
        self.hide_after = Some(Instant::now() + Duration::from_millis(20));
        if self.settings.update.auto_update
            && matches!(
                &self.update_state,
                crate::updater::UpdateState::ReadyToRestart { staged, .. }
                    if !staged.needs_elevation
            )
        {
            self.apply_ready_update(ctx, true);
        }
        ctx.request_repaint();
        ctx.request_repaint_after(Duration::from_millis(20));
    }

    pub fn apply_mode(&mut self, ctx: &egui::Context) {
        if self.applied_mode == Some(self.mode) {
            return;
        }
        self.applied_mode = Some(self.mode);
        let hwnd = platform::main_window();
        if let Some(trig) = &self.trigger_handle {
            trig.set_badge_visible(self.mode == Mode::Badge);
        }
        if matches!(self.mode, Mode::Bubble | Mode::Minimal | Mode::Settings) {
            self.reveal_pending = true;
            self.reveal_started = None;
            self.pending_resize_frames = 2;
            self.resize_queued_pass = Some(ctx.cumulative_pass_nr());
        } else {
            self.reveal_pending = false;
            self.reveal_started = None;
            self.pending_resize_frames = if matches!(self.mode, Mode::Snip | Mode::Badge) {
                self.resize_queued_pass = Some(ctx.cumulative_pass_nr());
                1
            } else {
                self.resize_queued_pass = None;
                0
            };
        }
        match self.mode {
            Mode::Hidden => {
                // Keep the event loop alive while hiding: a truly invisible
                // or fully off-screen viewport stops receiving redraws on
                // Windows, which also stops tray and global-hotkey events.
                // Park a tiny click-through window in the top-left corner.
                self.dwm_rounded = platform::apply_dwm_panel_frame(hwnd, false, self.dark);
                platform::set_window_passthrough(hwnd, true);
                ctx.send_viewport_cmd(ViewportCommand::Decorations(false));
                ctx.send_viewport_cmd(ViewportCommand::Resizable(false));
                ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(Vec2::new(1.0, 1.0)));
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(Vec2::new(1.0, 1.0)));
                ctx.send_viewport_cmd(ViewportCommand::OuterPosition(Pos2::new(0.0, 0.0)));
                ctx.send_viewport_cmd(ViewportCommand::WindowLevel(egui::WindowLevel::Normal));
                let suppress_restore = std::mem::take(&mut self.suppress_focus_restore_once);
                if !suppress_restore && self.previous_foreground != 0 {
                    platform::focus_window(self.previous_foreground);
                }
            }
            Mode::Badge => {
                self.dwm_rounded = platform::apply_dwm_panel_frame(hwnd, true, self.dark);
                platform::set_window_noactivate(hwnd, true);
                let size = Vec2::splat(self.badge_size());
                self.last_sent_size = Some((Mode::Badge, size));
                ctx.send_viewport_cmd(ViewportCommand::Decorations(false));
                ctx.send_viewport_cmd(ViewportCommand::Resizable(false));
                ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(Vec2::new(1.0, 1.0)));
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(size));
                ctx.send_viewport_cmd(ViewportCommand::WindowLevel(egui::WindowLevel::AlwaysOnTop));
                if hwnd != 0 {
                    platform::raise_window(hwnd);
                }
            }
            Mode::Bubble | Mode::Minimal => {
                self.dwm_rounded = platform::apply_dwm_panel_frame(hwnd, true, self.dark);
                platform::set_window_noactivate(hwnd, false);
                platform::set_window_passthrough(hwnd, false);
                let size = if self.mode == Mode::Minimal {
                    let max_h = self.max_minimal_height();
                    Vec2::new(self.minimal_width(), self.minimal_height.clamp(92.0, max_h))
                } else {
                    let max_h = self.max_bubble_height();
                    Vec2::new(self.bubble_width(), self.bubble_height.clamp(110.0, max_h))
                };
                self.last_sent_size = Some((self.mode, size));
                // Set the final geometry before showing, otherwise Windows
                // briefly reveals the window at its previous size/position.
                ctx.send_viewport_cmd(ViewportCommand::Decorations(false));
                ctx.send_viewport_cmd(ViewportCommand::Resizable(false));
                ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(Vec2::new(340.0, 90.0)));
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(size));
                ctx.send_viewport_cmd(ViewportCommand::WindowLevel(egui::WindowLevel::AlwaysOnTop));
                ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(ViewportCommand::Focus);
                if hwnd != 0 {
                    platform::focus_window(hwnd);
                }
            }
            Mode::Settings => {
                self.dwm_rounded = platform::apply_dwm_panel_frame(hwnd, true, self.dark);
                platform::set_window_noactivate(hwnd, false);
                platform::set_window_passthrough(hwnd, false);
                let (size, min_size, pos) = settings_window_geometry(self.active_ui_scale());
                self.last_sent_size = Some((Mode::Settings, size));
                ctx.send_viewport_cmd(ViewportCommand::Decorations(false));
                ctx.send_viewport_cmd(ViewportCommand::Resizable(true));
                ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(min_size));
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(size));
                ctx.send_viewport_cmd(ViewportCommand::WindowLevel(egui::WindowLevel::AlwaysOnTop));
                if let Some(pos) = pos {
                    ctx.send_viewport_cmd(ViewportCommand::OuterPosition(pos));
                }
                ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(ViewportCommand::Focus);
                if hwnd != 0 {
                    platform::raise_window(hwnd);
                    platform::focus_window(hwnd);
                }
            }
            Mode::Snip => {
                self.dwm_rounded = platform::apply_dwm_panel_frame(hwnd, false, self.dark);
                platform::set_window_noactivate(hwnd, false);
                platform::set_window_passthrough(hwnd, false);
                if let Some(shot) = &self.snip.screenshot {
                    let info = &shot.monitor;
                    let size = Vec2::new(info.logical_width(), info.logical_height());
                    self.last_sent_size = Some((Mode::Snip, size));
                    ctx.send_viewport_cmd(ViewportCommand::Decorations(false));
                    ctx.send_viewport_cmd(ViewportCommand::Resizable(false));
                    ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(Vec2::new(1.0, 1.0)));
                    ctx.send_viewport_cmd(ViewportCommand::InnerSize(size));
                    ctx.send_viewport_cmd(ViewportCommand::OuterPosition(Pos2::new(
                        info.logical_x(),
                        info.logical_y(),
                    )));
                    ctx.send_viewport_cmd(ViewportCommand::WindowLevel(
                        egui::WindowLevel::AlwaysOnTop,
                    ));
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                }
            }
        }
    }

    pub fn show_bubble(&mut self, ctx: &egui::Context, text: Option<String>) {
        self.cleanup_settings_overlay(ctx);
        self.sync_system_theme(ctx);
        self.remember_foreground();
        self.next_capture_seq();
        self.snip.anchor_in_place = false;
        self.bubble.pinned = false;
        self.bubble.show_services = false;
        self.bubble.show_history = false;
        self.bubble.recognizing = false;
        self.bubble.focus_composer = true;
        self.active_is_minimal = false;
        if let Some(text) = text {
            self.abort_translations();
            self.bubble.lexical = None;
            self.minimal = MinimalState::default();
            self.bubble.source = text;
            self.bubble.cards.clear();
            self.bubble.height_anim_gen = self.bubble.height_anim_gen.wrapping_add(1);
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
            self.bubble.height_anim_gen = self.bubble.height_anim_gen.wrapping_add(1);
            self.bubble_height = 156.0;
        }
        let w = self.bubble_width();
        let max_h = self.max_bubble_height();
        position_bubble(ctx, w, self.bubble_height.clamp(110.0, max_h));
        self.focus_grace = Instant::now();
        self.last_focused = false;
        self.set_mode(ctx, Mode::Bubble);
    }

    pub fn expand_minimal_to_bubble(&mut self, ctx: &egui::Context) {
        self.active_is_minimal = false;
        self.bubble.pinned = self.minimal.pinned;
        self.bubble.recognizing = self.minimal.recognizing;
        if self.bubble.lexical.is_none() && self.minimal.dictionary.is_some() {
            self.bubble.lexical = self.minimal.dictionary.clone();
        }
        self.bubble.show_services = false;
        self.bubble.show_history = false;
        self.bubble.focus_composer = true;
        self.bubble.height_anim_gen = self.bubble.height_anim_gen.wrapping_add(1);
        let max_h = self.max_bubble_height();
        self.bubble_height = if self.bubble.cards.is_empty() {
            156.0
        } else {
            340.0_f32.min(max_h)
        };
        let w = self.bubble_width();
        if let Some((info, origin)) = current_window_logical_origin() {
            position_in_monitor(ctx, &info, origin.x, origin.y, w, self.bubble_height);
        } else {
            position_bubble(ctx, w, self.bubble_height);
        }
        self.focus_grace = Instant::now();
        self.last_focused = false;
        self.set_mode(ctx, Mode::Bubble);
    }

    pub fn collapse_bubble_to_minimal(&mut self, ctx: &egui::Context) {
        self.active_is_minimal = true;
        let next_gen = self.minimal.height_anim_gen.wrapping_add(1);
        let dict_from_cards = self
            .bubble
            .cards
            .iter()
            .find_map(|c| c.dictionary.clone())
            .or_else(|| self.bubble.lexical.clone());
        let mut min_state = MinimalState {
            pinned: self.bubble.pinned,
            recognizing: self.bubble.recognizing,
            dictionary: dict_from_cards,
            height_anim_gen: next_gen,
            ..Default::default()
        };
        if let Some((idx, card)) = self
            .bubble
            .cards
            .iter()
            .enumerate()
            .find(|(_, c)| !c.is_suppressed() && (!c.text.is_empty() || c.streaming))
        {
            min_state.text = card.text.clone();
            min_state.service = Some(card.service);
            min_state.elapsed = card.elapsed;
            min_state.streaming = card.streaming;
            min_state.loading = card.streaming && card.text.is_empty();
            min_state.best_rank = Some(idx);
            min_state.best_finalized = card.finished && !card.streaming;
        } else if let Some(err_card) = self.bubble.cards.iter().find(|c| c.error.is_some()) {
            min_state.error = err_card.error.clone();
            min_state.service = Some(err_card.service);
        } else if self.bubble.recognizing {
            min_state.loading = true;
        }
        self.minimal_height = 112.0;
        self.minimal = min_state;
        self.minimal_scroll_generation = self.minimal_scroll_generation.wrapping_add(1);
        let min_w = self.minimal_width();
        if let Some((info, origin)) = current_window_logical_origin() {
            position_in_monitor(ctx, &info, origin.x, origin.y, min_w, self.minimal_height);
        } else {
            position_bubble(ctx, min_w, self.minimal_height);
        }
        self.focus_grace = Instant::now();
        self.last_focused = false;
        self.set_mode(ctx, Mode::Minimal);
    }

    pub fn open_with_text(&mut self, ctx: &egui::Context, text: String, minimal: bool) {
        self.cleanup_settings_overlay(ctx);
        self.sync_system_theme(ctx);
        self.remember_foreground();
        let trimmed = text.trim().to_owned();
        if trimmed.is_empty() {
            return;
        }
        let in_place = std::mem::take(&mut self.snip.anchor_in_place);
        self.bubble.recognizing = false;
        self.minimal.recognizing = false;
        self.bubble.source_lang = "auto".into();
        self.bubble.target_lang_manual = false;

        if minimal {
            self.active_is_minimal = true;
            self.minimal_scroll_generation = self.minimal_scroll_generation.wrapping_add(1);
            let next_gen = self.minimal.height_anim_gen.wrapping_add(1);
            self.minimal = MinimalState {
                loading: true,
                pinned: if in_place { self.minimal.pinned } else { false },
                height_anim_gen: next_gen,
                ..Default::default()
            };
            if !in_place || self.mode != Mode::Minimal {
                self.minimal_height = 108.0;
                let min_w = self.minimal_width();
                position_bubble(ctx, min_w, self.minimal_height);
                self.set_mode(ctx, Mode::Minimal);
            }
        } else {
            self.active_is_minimal = false;
            self.bubble.source = trimmed.clone();
            self.bubble.target_lang = self.settings.target_language.clone();
            self.bubble.focus_composer = true;
            if !in_place || self.mode != Mode::Bubble {
                self.bubble.height_anim_gen = self.bubble.height_anim_gen.wrapping_add(1);
                self.bubble_height = 280.0_f32.min(self.max_bubble_height());
                let bub_w = self.bubble_width();
                position_bubble(ctx, bub_w, self.bubble_height);
                self.set_mode(ctx, Mode::Bubble);
            }
        }
        self.focus_grace = Instant::now();
        self.last_focused = false;
        self.start_translation(trimmed, "auto".into(), String::new());
    }

    pub fn start_translation(
        &mut self,
        raw_text: String,
        source_lang: String,
        target_lang: String,
    ) {
        audio::stop(Some(&self.ctx));
        self.active_is_minimal = self.mode == Mode::Minimal;
        let prepared = translate::prepare_source(&raw_text, &self.settings);
        if let Err(err) = translate::validate_input(&prepared) {
            self.abort_translations();
            self.bubble.cards.clear();
            self.bubble.lexical = None;
            self.minimal.loading = false;
            if self.active_is_minimal {
                self.minimal.error = Some(err.user_message());
            }
            self.cancel_pending_translation();
            self.notify(err.user_message(), true);
            return;
        }
        let detected = langdetect::detect(&prepared);
        let display_detected = if detected == "latin" || detected == "unknown" {
            String::new()
        } else {
            languages::canonical(&detected).to_string()
        };
        let effective_requested = if source_lang == "auto" && !self.bubble.target_lang_manual {
            ""
        } else {
            target_lang.as_str()
        };
        let resolved_target = languages::resolve_target(
            &detected,
            effective_requested,
            &self.settings.target_language,
        );
        let req = Request {
            text: prepared,
            source_lang: source_lang.clone(),
            target_lang: resolved_target.clone(),
            translation_only: self.active_is_minimal,
        };

        let cards: Vec<_> = self
            .settings
            .services
            .active()
            .map(CardState::new)
            .collect();
        if cards.is_empty() {
            self.abort_translations();
            self.bubble.cards.clear();
            self.cancel_pending_translation();
            self.minimal.loading = false;
            if self.active_is_minimal {
                self.minimal.error = Some("请先在设置中启用至少一个翻译服务。".into());
            }
            self.notify("请先在设置中启用至少一个翻译服务。".into(), true);
            return;
        }
        self.bubble.source = raw_text.clone();
        self.bubble.source_lang = source_lang;
        self.bubble.target_lang = resolved_target.clone();
        self.bubble.detected = display_detected;
        self.bubble.cards = cards;
        self.bubble.lexical = None;
        self.bubble.dirty = false;
        self.bubble.last_edit = None;
        self.bubble.recognizing = false;

        let run_id = self.next_run_id;
        self.next_run_id += 1;
        self.abort_translations();
        self.active_run = Some(TranslationRun {
            id: run_id,
            source: raw_text.clone(),
            source_lang: req.source_lang.clone(),
            target_lang: resolved_target.clone(),
        });
        self.minimal.dictionary = None;
        for card in &mut self.bubble.cards {
            card.run_id = run_id;
            card.streaming = true;
            card.started_at = Some(Instant::now());
        }
        if self.active_is_minimal || self.mode == Mode::Minimal {
            self.minimal.text.clear();
            self.minimal.error = None;
            self.minimal.dictionary = None;
            self.minimal.copied_style = None;
            self.minimal.loading = true;
            self.minimal.recognizing = false;
            self.minimal.streaming = false;
            self.minimal.best_rank = None;
            self.minimal.best_finalized = false;
            self.minimal.service = None;
            self.minimal.elapsed = None;
        }
        let wake = self.wake_callback();
        let Some(runtime) = &self.runtime else {
            self.cancel_pending_translation();
            self.notify("异步运行时初始化失败，无法翻译。".into(), true);
            return;
        };
        let _guard = runtime.enter();
        let mut run_settings = self.settings.clone();
        if !(self.active_is_minimal || self.mode == Mode::Minimal) {
            run_settings.llm_profile = self.active_llm_profile().to_owned();
        }
        let handles = translate::run(
            run_id,
            req,
            run_settings,
            self.credentials.clone(),
            self.run_tx.clone(),
            wake,
        );
        self.translation_handles.extend(handles);

        // Concurrent non-blocking lexical POS & word-form enrichment for single words
        // (supports both English -> Chinese and short Chinese -> English in Bubble & Minimal).
        if !self.settings.service_enabled("dictionary")
            && (translate::dictionary::is_english_word_query(&raw_text)
                || (translate::dictionary::is_short_cjk_word_query(&raw_text)
                    && resolved_target == "en"))
        {
            let lex_tx = self.event_tx.clone();
            let lex_ctx = self.ctx.clone();
            let lex_word = raw_text;
            let lex_target = resolved_target;
            self.lexical_handle = Some(runtime.spawn_blocking(move || {
                let entry = if translate::dictionary::is_english_word_query(&lex_word) {
                    translate::dictionary::lookup(&lex_word).ok()
                } else if lex_target == "en" {
                    translate::dictionary::lookup_cjk_pos(&lex_word)
                } else {
                    None
                };
                let _ = lex_tx.send(AppEvent::Lexical { run_id, entry });
                lex_ctx.request_repaint();
            }));
        }
    }

    pub fn retry_card(&mut self, service: Service) {
        if self.settings.services.resolve(&service.name()).is_none() {
            self.notify("原翻译服务已移除，请重新翻译。".into(), true);
            return;
        }
        let prepared = translate::prepare_source(&self.bubble.source, &self.settings);
        if let Err(err) = translate::validate_input(&prepared) {
            self.notify(err.user_message(), true);
            return;
        }
        let detected = langdetect::detect(&prepared);
        let resolved_target = languages::resolve_target(
            &detected,
            &self.bubble.target_lang,
            &self.settings.target_language,
        );
        let req = Request {
            text: prepared,
            source_lang: self.bubble.source_lang.clone(),
            target_lang: resolved_target.clone(),
            translation_only: false,
        };

        let Some(card) = self.bubble.cards.iter_mut().find(|c| c.service == service) else {
            return;
        };
        let run_id = self.next_run_id;
        self.next_run_id += 1;
        *card = CardState::new(service);
        card.run_id = run_id;
        card.streaming = true;
        card.started_at = Some(Instant::now());
        if let Some(handle) = self.translation_handles.remove(&service) {
            handle.abort();
        }
        self.bubble.target_lang = resolved_target;
        self.active_is_minimal = false;
        if self.active_run.is_none() {
            self.active_run = Some(TranslationRun {
                id: run_id,
                source: self.bubble.source.clone(),
                source_lang: req.source_lang.clone(),
                target_lang: req.target_lang.clone(),
            });
        }

        let mut settings = self.settings.clone();
        settings.llm_profile = self.active_llm_profile().to_owned();
        settings.services.order = vec![service.name()];
        settings.services.enabled = vec![service.name()];
        let wake = self.wake_callback();
        let Some(runtime) = &self.runtime else {
            self.notify("异步运行时初始化失败，无法翻译。".into(), true);
            return;
        };
        let _guard = runtime.enter();
        let handles = translate::run(
            run_id,
            req,
            settings,
            self.credentials.clone(),
            self.run_tx.clone(),
            wake,
        );
        self.translation_handles.extend(handles);
    }

    pub fn stop_card(&mut self, service: Service) {
        if let Some(handle) = self.translation_handles.remove(&service) {
            handle.abort();
        }
        if let Some(card) = self.bubble.cards.iter_mut().find(|c| c.service == service) {
            card.streaming = false;
            card.finished = true;
            if let Some(start) = card.started_at {
                card.elapsed = Some(start.elapsed());
            }
            if card.text.is_empty() && card.error.is_none() {
                card.error = Some("已停止生成".into());
            }
        }
    }

    pub fn toggle_service_enabled(&mut self, name: &str) {
        if self.settings.service_enabled(name) {
            self.settings.services.enabled.retain(|s| s != name);
        } else {
            self.settings.services.enabled.push(name.to_string());
            if name == "dictionary" {
                translate::dictionary::warm_up();
            }
        }
        self.settings.normalize();
        let _ = config::save(&self.settings);
    }

    fn abort_translations(&mut self) {
        self.active_run = None;
        for (_, handle) in self.translation_handles.drain() {
            handle.abort();
        }
        if let Some(lex) = self.lexical_handle.take() {
            lex.abort();
        }
    }

    fn cancel_pending_translation(&mut self) {
        // A rejected auto-translation must not be retried on every frame. The
        // next edit sets dirty/last_edit again.
        self.bubble.dirty = false;
        self.bubble.last_edit = None;
    }

    fn handle_run_event(&mut self, event: RunEvent) {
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
        let is_active = self.active_run.as_ref().is_some_and(|run| run.id == run_id);
        let minimal_run = self.active_is_minimal && is_active;
        let card_index = self
            .bubble
            .cards
            .iter()
            .position(|card| card.service == service && card.run_id == run_id);
        let rank = card_index.unwrap_or(usize::MAX);
        if card_index.is_none() && !minimal_run {
            return;
        }

        match event {
            RunEvent::Started { .. } => {
                if let Some(index) = card_index {
                    let card = &mut self.bubble.cards[index];
                    card.streaming = true;
                    card.finished = false;
                    card.started_at.get_or_insert_with(Instant::now);
                }
            }
            RunEvent::Streaming { text, .. } => {
                if let Some(index) = card_index {
                    let card = &mut self.bubble.cards[index];
                    card.text = text.clone();
                    card.streaming = true;
                    card.finished = false;
                }
                if minimal_run
                    && !text.is_empty()
                    && minimal_prefers(
                        self.minimal.best_rank,
                        self.minimal.best_finalized,
                        rank,
                        false,
                    )
                {
                    self.minimal.text = text;
                    self.minimal.best_rank = Some(rank);
                    self.minimal.best_finalized = false;
                    self.minimal.streaming = true;
                    self.minimal.error = None;
                    self.minimal.loading = false;
                    self.minimal.service = Some(service);
                    self.minimal.elapsed = None;
                }
            }
            RunEvent::Done { result, .. } => {
                let text = result.text;
                let detected = languages::canonical(&result.detected_lang).to_string();
                let res_dict = result.dictionary;
                if let Some(index) = card_index {
                    let card = &mut self.bubble.cards[index];
                    card.text = text.clone();
                    card.detected_lang = detected.clone();
                    card.dictionary = res_dict.clone();
                    card.streaming = false;
                    card.error = None;
                    card.finished = true;
                    card.elapsed = card.started_at.map(|s| s.elapsed());
                }
                if self.bubble.detected.is_empty() && !detected.is_empty() {
                    self.bubble.detected = detected;
                }
                if is_active {
                    if let Some(dict) = res_dict {
                        self.merge_lexical(dict, service == Service::YoudaoWeb);
                    } else if self.bubble.lexical.is_none()
                        && self.minimal.dictionary.is_none()
                        && self.bubble.target_lang == "en"
                        && translate::dictionary::is_english_word_query(&text)
                        && !text.trim().contains(' ')
                        && let Ok(reverse_hit) = translate::dictionary::lookup(&text)
                    {
                        // When CJK -> English translates into a single English word (e.g.
                        // `"反序列化"` -> `"Deserialize"`), enrich POS & derivatives offline!
                        self.minimal.dictionary = Some(reverse_hit.clone());
                        self.bubble.lexical = Some(reverse_hit);
                    }
                }
                if minimal_run
                    && !text.is_empty()
                    && minimal_prefers(
                        self.minimal.best_rank,
                        self.minimal.best_finalized,
                        rank,
                        true,
                    )
                {
                    self.minimal.text = text;
                    self.minimal.best_rank = Some(rank);
                    self.minimal.best_finalized = true;
                    self.minimal.streaming = false;
                    self.minimal.error = None;
                    self.minimal.loading = false;
                    self.minimal.service = Some(service);
                    self.minimal.elapsed = card_index.and_then(|i| self.bubble.cards[i].elapsed);
                }
                if self.settings.history_enabled && (is_active || card_index.is_some()) {
                    self.sync_active_run_history();
                }
            }
            RunEvent::Failed {
                message, partial, ..
            } => {
                if let Some(index) = card_index {
                    let card = &mut self.bubble.cards[index];
                    card.text = partial;
                    card.streaming = false;
                    card.finished = true;
                    card.elapsed = card.started_at.map(|s| s.elapsed());
                    card.error = if message.is_empty() {
                        None
                    } else {
                        Some(message.clone())
                    };
                }
                if minimal_run && self.minimal.service == Some(service) {
                    self.minimal.streaming = false;
                }
            }
        }
        let all_done =
            !self.bubble.cards.is_empty() && self.bubble.cards.iter().all(|c| c.is_terminal());
        if all_done {
            self.minimal.loading = false;
            self.minimal.streaming = false;
            if minimal_run && self.minimal.text.is_empty() && self.minimal.error.is_none() {
                // Only surface an error in Minimal once every concurrent service
                // has finished without producing a translation, avoiding red flashes
                // when an earlier unconfigured provider fails before a working one finishes.
                let preferred_err = self
                    .bubble
                    .cards
                    .iter()
                    .filter_map(|c| c.error.as_deref())
                    .find(|msg| !msg.starts_with("未配置"))
                    .or_else(|| self.bubble.cards.iter().find_map(|c| c.error.as_deref()));
                if let Some(err) = preferred_err {
                    self.minimal.error = Some(err.to_owned());
                }
            }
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

    fn sync_active_run_history(&mut self) {
        let Some(run) = &self.active_run else { return };
        let Some(best) = self
            .bubble
            .cards
            .iter()
            .find(|c| {
                c.finished
                    && !c.streaming
                    && !c.text.trim().is_empty()
                    && c.service != Service::Dictionary
            })
            .or_else(|| {
                self.bubble
                    .cards
                    .iter()
                    .find(|c| c.finished && !c.streaming && !c.text.trim().is_empty())
            })
        else {
            return;
        };
        let phonetic = self
            .bubble
            .cards
            .iter()
            .filter_map(|c| c.dictionary.as_ref())
            .chain(self.bubble.lexical.iter())
            .chain(self.minimal.dictionary.iter())
            .find_map(|d| {
                if !d.us_phonetic.is_empty() {
                    Some(d.us_phonetic.clone())
                } else if !d.uk_phonetic.is_empty() {
                    Some(d.uk_phonetic.clone())
                } else if !d.phonetic.is_empty() {
                    Some(d.phonetic.clone())
                } else {
                    None
                }
            })
            .unwrap_or_default();
        self.history.record(HistoryEntry {
            source: run.source.clone(),
            translation: best.text.clone(),
            phonetic,
            source_lang: run.source_lang.clone(),
            target_lang: run.target_lang.clone(),
            service: best.service.name(),
            starred: false,
            ..Default::default()
        });
        if let Err(err) = self.history.save() {
            self.notify(err, true);
        }
    }

    fn handle_app_event(&mut self, ctx: &egui::Context, event: AppEvent) {
        match event {
            AppEvent::Selection { seq, result } => {
                if seq != self.capture_seq {
                    return;
                }
                match result {
                    Ok(text) => self.open_with_text(ctx, text, self.settings.minimal_translation),
                    Err(err) => {
                        if self.settings.minimal_translation {
                            let next_gen = self.minimal.height_anim_gen.wrapping_add(1);
                            self.minimal = MinimalState {
                                error: Some(err),
                                height_anim_gen: next_gen,
                                ..Default::default()
                            };
                            self.minimal_height = 96.0;
                            let min_w = self.minimal_width();
                            position_bubble(ctx, min_w, self.minimal_height);
                            self.focus_grace = Instant::now();
                            self.last_focused = false;
                            self.set_mode(ctx, Mode::Minimal);
                        } else {
                            self.show_bubble(ctx, Some(String::new()));
                            self.notify(err, true);
                        }
                    }
                }
            }
            AppEvent::Lexical { run_id, entry } => {
                if self.active_run.as_ref().is_some_and(|run| run.id == run_id)
                    && let Some(entry) = entry
                {
                    self.merge_lexical(entry, false);
                    if self.settings.history_enabled {
                        self.sync_active_run_history();
                    }
                }
            }
            AppEvent::UpdateChecked { manual, result } => match result {
                Ok(Some(info)) => {
                    if !manual && self.settings.update.skipped_version == info.tag {
                        self.update_state = crate::updater::UpdateState::UpToDate {
                            checked_at: Instant::now(),
                        };
                    } else {
                        let effective_auto_update = self
                            .settings_ui
                            .as_ref()
                            .map(|u| u.draft.update.auto_update)
                            .unwrap_or(self.settings.update.auto_update);
                        let should_auto_dl = effective_auto_update && info.asset_url.is_some();
                        if self.dismissed_update_tag.as_deref() != Some(info.tag.as_str()) {
                            self.dismissed_update_tag = None;
                        }
                        self.update_state = crate::updater::UpdateState::Available(info.clone());
                        self.refresh_tray_state();
                        if manual {
                            let msg = if should_auto_dl {
                                format!("发现新版本 {}，正在自动下载并更新…", info.tag)
                            } else if info.asset_url.is_some() {
                                format!("发现新版本 {}，可直接一键更新。", info.tag)
                            } else {
                                format!("发现新版本 {}，可在关于页面查看更新日志。", info.tag)
                            };
                            self.notify(msg, false);
                        }
                        if should_auto_dl {
                            self.start_update_download(info, false);
                        }
                    }
                }
                Ok(None) => {
                    self.update_state = crate::updater::UpdateState::UpToDate {
                        checked_at: Instant::now(),
                    };
                    self.refresh_tray_state();
                    if manual {
                        self.notify(
                            format!("当前已是最新版本（v{}）。", env!("CARGO_PKG_VERSION")),
                            false,
                        );
                    }
                }
                Err(err) => {
                    if manual {
                        self.update_state = crate::updater::UpdateState::Failed {
                            message: err,
                            info: None,
                        };
                    } else {
                        self.update_state = crate::updater::UpdateState::Idle;
                    }
                    self.refresh_tray_state();
                }
            },
            AppEvent::UpdateProgress {
                downloaded,
                total,
                source,
            } => {
                if let crate::updater::UpdateState::Downloading {
                    downloaded: cur_dl,
                    total: cur_tot,
                    source: cur_src,
                    ..
                } = &mut self.update_state
                {
                    *cur_dl = downloaded;
                    *cur_tot = total;
                    if !source.is_empty() {
                        *cur_src = source;
                    }
                }
            }
            AppEvent::UpdateStaged {
                info,
                manual,
                result,
            } => match result {
                Ok(staged) => {
                    let needs_elevation = staged.needs_elevation;
                    self.update_state = crate::updater::UpdateState::ReadyToRestart {
                        info: info.clone(),
                        staged,
                    };
                    self.refresh_tray_state();
                    // If user clicked "Download & Update" manually, or if `auto_update` is ON
                    // while Glosyn is quietly parked in the tray (`Mode::Hidden`), apply immediately!
                    if manual
                        || (self.settings.update.auto_update
                            && self.mode == Mode::Hidden
                            && !needs_elevation)
                    {
                        self.apply_ready_update(ctx, self.mode == Mode::Hidden);
                    } else {
                        self.notify(
                            format!(
                                "新版本 {} 已下载校验就绪，可在「关于」页重启生效。",
                                info.tag
                            ),
                            false,
                        );
                    }
                }
                Err(err) => {
                    self.update_state = crate::updater::UpdateState::Failed {
                        message: err.clone(),
                        info: Some(info),
                    };
                    self.refresh_tray_state();
                    if manual {
                        self.notify(err, true);
                    }
                }
            },
            AppEvent::UpdateInstalled { info, result } => match result {
                Ok(()) => {
                    self.quitting = true;
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
                Err(err) => {
                    self.update_state = crate::updater::UpdateState::Failed {
                        message: err.clone(),
                        info: Some(info),
                    };
                    self.refresh_tray_state();
                    self.notify(err, true);
                }
            },
            AppEvent::Ocr { seq, result } => {
                if seq != self.capture_seq {
                    return;
                }
                self.snip.busy = false;
                self.bubble.recognizing = false;
                self.minimal.recognizing = false;
                match result {
                    Ok(text) if text.trim().is_empty() => {
                        self.snip.anchor_in_place = false;
                        let msg = "没有识别到文字，请重新框选。".to_owned();
                        if self.mode == Mode::Minimal {
                            self.minimal.loading = false;
                            self.minimal.error = Some(msg);
                        } else {
                            self.notify(msg, true);
                        }
                    }
                    Ok(text) => self.open_with_text(ctx, text, self.settings.screenshot_minimal()),
                    Err(err) => {
                        self.snip.anchor_in_place = false;
                        if self.mode == Mode::Minimal {
                            self.minimal.loading = false;
                            self.minimal.error = Some(err);
                        } else {
                            self.notify(err, true);
                        }
                    }
                }
            }
            AppEvent::SnipReady { seq, result } => {
                if seq != self.capture_seq {
                    return;
                }
                match result {
                    Ok(shot) => {
                        let image = egui::ColorImage::from_rgba_unmultiplied(
                            [shot.image.width() as usize, shot.image.height() as usize],
                            shot.image.as_raw(),
                        );
                        self.snip.texture = Some(ctx.load_texture(
                            "glosyn-snip",
                            image,
                            egui::TextureOptions::LINEAR,
                        ));
                        self.snip.screenshot = Some(shot);
                        self.snip.start = None;
                        self.snip.current = None;
                        self.snip.busy = false;
                        self.set_mode(ctx, Mode::Snip);
                    }
                    Err(err) => {
                        self.show_bubble(ctx, Some(String::new()));
                        self.notify(err, true);
                    }
                }
            }
            AppEvent::Wakeup { open_settings } => {
                if open_settings {
                    self.open_settings(ctx);
                } else {
                    self.show_bubble(ctx, None);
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
                            state.message = err.user_message();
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
            created: Instant::now(),
        });
    }

    fn begin_snip(&mut self, ctx: &egui::Context) {
        self.cleanup_settings_overlay(ctx);
        let seq = self.next_capture_seq();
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
            self.request_hide(ctx);
        }
        let tx = self.event_tx.clone();
        let wake_ctx = self.ctx.clone();
        std::thread::spawn(move || {
            if was_visible {
                std::thread::sleep(Duration::from_millis(140));
            }
            let _ = tx.send(AppEvent::SnipReady {
                seq,
                result: screen::capture_at_cursor(),
            });
            wake_ctx.request_repaint();
        });
    }

    fn capture_selection(&mut self, ctx: &egui::Context) {
        // Fast path: if the passive UIA selection badge is already holding the
        // current selection, activate it immediately without clipboard fallback.
        if self.mode == Mode::Badge && !self.badge.text.trim().is_empty() {
            self.activate_selection_badge(ctx);
            return;
        }
        self.cleanup_settings_overlay(ctx);
        let seq = self.next_capture_seq();
        // Resolve the target before hiding: hiding our foreground window leaves
        // Windows with no foreground window to query.
        let mut target = platform::foreground_window();
        if target == 0 || platform::window_process_id(target) == std::process::id() {
            target = self.previous_foreground;
        }
        if self.mode != Mode::Hidden {
            // Shrink immediately before spawning the selection thread so the
            // delayed hide timer does not race with `focus_window(target)`.
            self.remember_foreground();
            self.hide_after = None;
            self.settings_refocus_at = None;
            self.set_mode(ctx, Mode::Hidden);
        }
        let tx = self.event_tx.clone();
        let wake_ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(AppEvent::Selection {
                seq,
                result: selection::capture_selected_text(target),
            });
            wake_ctx.request_repaint();
        });
    }

    fn toggle_minimal(&mut self, ctx: &egui::Context) {
        self.settings.minimal_translation = !self.settings.minimal_translation;
        let _ = config::save(&self.settings);
        let status = if self.settings.minimal_translation {
            "已切换为默认极简浮窗模式"
        } else {
            "已切换为默认完整面板模式"
        };
        self.notify(status.into(), false);

        if self.mode == Mode::Minimal && !self.settings.minimal_translation {
            self.expand_minimal_to_bubble(ctx);
        } else if self.mode == Mode::Bubble
            && self.settings.minimal_translation
            && (!self.bubble.cards.is_empty() || self.bubble.recognizing)
        {
            self.collapse_bubble_to_minimal(ctx);
        }
    }

    pub fn open_settings(&mut self, ctx: &egui::Context) {
        audio::stop(Some(ctx));
        let return_mode = if self.mode == Mode::Bubble {
            Mode::Bubble
        } else {
            Mode::Hidden
        };
        self.sync_system_theme(ctx);
        self.remember_foreground();
        self.settings_ui = Some(SettingsUi::new(
            &self.settings,
            &self.credentials,
            return_mode,
        ));
        self.settings_refocus_at = Some(Instant::now() + Duration::from_millis(160));
        self.set_mode(ctx, Mode::Settings);
    }

    pub fn open_settings_about(&mut self, ctx: &egui::Context) {
        self.open_settings(ctx);
        if let Some(ui) = &mut self.settings_ui {
            ui.tab = SettingsTab::About;
        }
    }

    pub fn check_updates(&mut self, manual: bool) {
        if self.update_state.is_busy() {
            return;
        }
        if self.runtime.is_none() {
            if manual {
                self.update_state = crate::updater::UpdateState::Failed {
                    message: "异步运行时未就绪，无法检查更新。".into(),
                    info: None,
                };
            }
            return;
        }
        self.update_state = crate::updater::UpdateState::Checking;
        self.next_auto_update_check = self
            .settings
            .update
            .auto_check
            .then(|| Instant::now() + Duration::from_secs(12 * 3600));
        self.refresh_tray_state();

        let include_pre = self
            .settings_ui
            .as_ref()
            .map(|u| u.draft.update.include_prerelease)
            .unwrap_or(self.settings.update.include_prerelease);
        let mirror = self
            .settings_ui
            .as_ref()
            .map(|u| u.draft.update.mirror.clone())
            .unwrap_or_else(|| self.settings.update.mirror.clone());
        let tx = self.event_tx.clone();
        let wake_ctx = self.ctx.clone();
        let Some(runtime) = &self.runtime else {
            return;
        };
        runtime.spawn(async move {
            let result = crate::updater::check_for_updates(include_pre, &mirror).await;
            let _ = tx.send(AppEvent::UpdateChecked { manual, result });
            wake_ctx.request_repaint();
        });
    }

    pub fn start_update_download(&mut self, info: crate::updater::ReleaseInfo, manual: bool) {
        if self.update_state.is_busy() || self.runtime.is_none() {
            return;
        }
        self.update_state = crate::updater::UpdateState::Downloading {
            info: info.clone(),
            downloaded: 0,
            total: None,
            source: String::new(),
        };
        self.refresh_tray_state();

        let mirror = self
            .settings_ui
            .as_ref()
            .map(|u| u.draft.update.mirror.clone())
            .unwrap_or_else(|| self.settings.update.mirror.clone());
        let tx = self.event_tx.clone();
        let wake_ctx = self.ctx.clone();
        let Some(runtime) = &self.runtime else {
            return;
        };
        runtime.spawn(async move {
            let prog_tx = tx.clone();
            let prog_ctx = wake_ctx.clone();
            let res = crate::updater::download_and_stage(&info, &mirror, move |dl, tot, src| {
                let _ = prog_tx.send(AppEvent::UpdateProgress {
                    downloaded: dl,
                    total: tot,
                    source: src.to_owned(),
                });
                prog_ctx.request_repaint();
            })
            .await;
            let _ = tx.send(AppEvent::UpdateStaged {
                info,
                manual,
                result: res,
            });
            wake_ctx.request_repaint();
        });
    }

    pub fn apply_ready_update(&mut self, ctx: &egui::Context, start_hidden: bool) {
        let crate::updater::UpdateState::ReadyToRestart { info, staged } =
            self.update_state.clone()
        else {
            return;
        };
        self.update_state = crate::updater::UpdateState::Installing;
        self.refresh_tray_state();
        let tx = self.event_tx.clone();
        let wake = ctx.clone();
        std::thread::spawn(move || {
            let result = crate::updater::apply_staged_and_restart(&staged, &info.tag, start_hidden);
            let _ = tx.send(AppEvent::UpdateInstalled { info, result });
            wake.request_repaint();
        });
    }

    pub fn skip_update_version(&mut self, tag: &str) {
        self.settings.update.skipped_version = tag.to_owned();
        let _ = config::save(&self.settings);
        if let Some(ui) = &mut self.settings_ui {
            ui.draft.update.skipped_version = tag.to_owned();
            ui.original_draft_json = serde_json::to_string(&self.settings).unwrap_or_default();
        }
        self.update_state = crate::updater::UpdateState::UpToDate {
            checked_at: Instant::now(),
        };
        self.refresh_tray_state();
    }

    pub fn open_settings_for_service(&mut self, ctx: &egui::Context, service: Service) {
        self.open_settings(ctx);
        if let Some(ui) = &mut self.settings_ui {
            ui.tab = SettingsTab::Services;
            ui.expanded = Some(service);
            ui.scroll_to_service = Some(service);
        }
    }

    pub fn close_settings(&mut self, ctx: &egui::Context) {
        let return_mode = self
            .settings_ui
            .as_ref()
            .map(|ui| ui.return_mode)
            .unwrap_or(Mode::Hidden);
        self.cleanup_settings_overlay(ctx);
        if return_mode == Mode::Bubble {
            let w = self.bubble_width();
            let max_h = self.max_bubble_height();
            position_bubble(ctx, w, self.bubble_height.clamp(110.0, max_h));
            self.focus_grace = Instant::now();
            self.last_focused = false;
            self.set_mode(ctx, Mode::Bubble);
        } else {
            self.request_hide(ctx);
        }
    }

    pub fn save_settings(&mut self, ctx: &egui::Context) {
        let Some(ui) = &mut self.settings_ui else {
            return;
        };
        let mut draft = ui.draft.clone();
        draft.normalize();
        if let Err((service, err)) = draft.services.validate_models() {
            ui.error = Some(format!("{} · {err}", service.label(&draft.services)));
            ui.tab = SettingsTab::Services;
            ui.expanded = Some(service);
            ui.scroll_to_service = Some(service);
            ui.saved_at = None;
            return;
        }
        if let Err(err) = validate_hotkeys(&draft) {
            ui.error = Some(err);
            ui.saved_at = None;
            return;
        }

        let next_storage = ui.storage_draft.normalized();
        let storage_changed = next_storage != ui.original_storage;
        let old_data_dir = config::data_dir();
        let old_dict_dir = config::dictionary_dir();
        let new_data_dir = next_storage.effective_data_dir();
        let mut migrated_history = None;
        if storage_changed {
            let new_dict_dir = next_storage.effective_dictionary_dir();
            if let Err(err) = config::ensure_writable_dir(&new_data_dir)
                .and_then(|()| config::ensure_writable_dir(&new_dict_dir))
                .and_then(|()| config::migrate_storage_files(&ui.original_storage, &next_storage))
                .and_then(|()| {
                    if new_data_dir != old_data_dir {
                        let path = new_data_dir.join("history.json");
                        let mut history = HistoryStore::try_load_from(&path)?;
                        history.merge_missing_from(&self.history);
                        history.save_to(&path)?;
                        migrated_history = Some(history);
                    }
                    Ok(())
                })
            {
                ui.error = Some(err);
                ui.saved_at = None;
                return;
            }
        }

        let global_keys_changed = GLOBAL_SHORTCUTS.iter().any(|(id, _, _)| {
            self.settings.hotkeys.active_combo(id) != draft.hotkeys.active_combo(id)
        });
        if global_keys_changed {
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
                ui.saved_at = None;
                return;
            }
        }
        let persist = || -> Result<(), String> {
            config::save_to(&draft, &new_data_dir.join("settings.json"))?;
            if storage_changed {
                config::save_storage_paths(&next_storage)?;
            }
            Ok(())
        };
        if let Err(err) = crate::keys::save_with_edits(&ui.creds, &ui.cleared, persist) {
            if global_keys_changed && let Some(keys) = &mut self.hotkeys {
                keys.configure(&self.settings, true);
            }
            ui.error = Some(err);
            ui.saved_at = None;
            return;
        }
        ui.error = None;
        ui.recording = None;
        ui.confirm_discard = false;
        ui.cleared.clear();
        self.credentials = Credentials::load(&draft.services);
        ui.creds.clear();
        ui.configured = self.credentials.configured();
        ui.saved_at = Some(Instant::now());
        ui.original_draft_json = serde_json::to_string(&draft).unwrap_or_default();
        ui.original_storage = next_storage.clone();
        ui.storage_draft = next_storage;
        ui.draft = draft.clone();
        let was_auto_check = self.settings.update.auto_check;
        let was_auto_update = self.settings.update.auto_update;
        self.settings = draft;
        self.bubble.llm_profile_override = None;

        if self.settings.update.auto_check && !was_auto_check {
            self.next_auto_update_check = Some(Instant::now() + Duration::from_secs(2));
        }
        if self.settings.update.auto_update && !was_auto_update {
            if let crate::updater::UpdateState::Available(info) = self.update_state.clone()
                && info.asset_url.is_some()
            {
                self.start_update_download(info, false);
            } else if !self.update_state.is_busy() {
                self.next_auto_update_check = Some(Instant::now() + Duration::from_secs(1));
            }
        }

        if storage_changed {
            if let Some(history) = migrated_history {
                self.history = history;
            }
            if config::dictionary_dir() != old_dict_dir {
                translate::dictionary::reload();
            }
        }
        if self.settings.service_enabled("dictionary") {
            translate::dictionary::warm_up();
        }
        if self.bubble.source.trim().is_empty() || !self.bubble.target_lang_manual {
            self.bubble.target_lang = self.settings.target_language.clone();
        }
        self.dark = self
            .settings
            .dark_mode
            .unwrap_or_else(platform::is_dark_mode);
        theme::install_scaled(ctx, self.dark, self.settings.ui_scale);
        let hwnd = platform::main_window();
        self.dwm_rounded = platform::apply_dwm_panel_frame(hwnd, true, self.dark);
        if self.mode == Mode::Settings {
            let (_, min_size, _) = settings_window_geometry(self.settings.ui_scale);
            ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(min_size));
        }
        self.rebuild_hotkeys();
        if let Some(trig) = &self.trigger_handle {
            trig.update_config(build_trigger_config(&self.settings));
        }
        let _ = platform::set_autostart(self.settings.open_at_login);
        if let Some(warning) = self.hotkey_errors.first() {
            self.notify(warning.clone(), true);
        }
        ctx.request_repaint();
    }

    fn rebuild_hotkeys(&mut self) {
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
            );
        }
        if let Some(tray) = &self._tray {
            let ver = env!("CARGO_PKG_VERSION");
            let mut tooltip = format!("Glosyn v{ver} — 桌面翻译");
            if let Some(info) = self.update_state.available_info() {
                tooltip.push_str(&format!("\n发现新版本 {}", info.tag));
            }
            if let Some(error) = self.hotkey_errors.first() {
                tooltip.push_str(&format!("\n{error}"));
            }
            let _ = tray.set_tooltip(Some(tooltip));
        }
    }

    pub fn test_service(&mut self, service: Service) {
        let Some(ui) = &mut self.settings_ui else {
            return;
        };
        let Some(runtime) = &self.runtime else {
            ui.error = Some("异步运行时初始化失败，无法测试连接。".into());
            return;
        };
        let credentials = self.credentials.with_edits(&ui.creds, &ui.cleared);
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
        let wake_ctx = self.ctx.clone();
        runtime.spawn(async move {
            let req = Request {
                text: "Hello".into(),
                source_lang: "en".into(),
                target_lang: "zh-HANS".into(),
                translation_only: false,
            };
            let emit = |_: String| {};
            let result = providers::translate(service, &req, &settings, &credentials, &emit)
                .await
                .map(|result| result.text);
            let _ = tx.send(AppEvent::TestConnection {
                service,
                request_id,
                result,
            });
            wake_ctx.request_repaint();
        });
    }

    fn apply_hotkey(&mut self, ctx: &egui::Context, action: HotkeyAction) {
        // Fullscreen DND: mute non-OCR hotkeys while a fullscreen game/presentation
        // is active and Glosyn is hidden, while keeping screenshot OCR reachable.
        if action != HotkeyAction::Ocr
            && self.mode == Mode::Hidden
            && self.settings.fullscreen_dnd
            && platform::is_fullscreen_busy()
        {
            return;
        }
        match action {
            HotkeyAction::Panel => {
                if self.mode == Mode::Bubble {
                    self.request_hide(ctx);
                } else {
                    self.show_bubble(ctx, None);
                }
            }
            HotkeyAction::Selection => self.capture_selection(ctx),
            HotkeyAction::Ocr => self.begin_snip(ctx),
            HotkeyAction::Minimal => self.toggle_minimal(ctx),
        }
    }

    fn poll_tray(&mut self, ctx: &egui::Context) {
        while let Ok(TrayEvent::Action(action)) = self.tray_rx.try_recv() {
            match action {
                platform::TrayMenuAction::Open => {
                    let recently_focused = self.last_focused
                        || self
                            .last_focused_at
                            .is_some_and(|t| t.elapsed() < Duration::from_millis(550));
                    let should_hide = (self.mode == Mode::Bubble
                        && (recently_focused
                            || self.bubble.pinned
                            || !self.settings.bubble.auto_hide))
                        || (self.mode == Mode::Minimal
                            && (recently_focused
                                || self.minimal.pinned
                                || !self.settings.bubble.auto_hide));
                    if should_hide {
                        self.suppress_focus_restore_once = true;
                        self.request_hide(ctx);
                    } else {
                        self.show_bubble(ctx, None);
                    }
                    ctx.request_repaint();
                }
                platform::TrayMenuAction::Selection => {
                    self.capture_selection(ctx);
                    ctx.request_repaint();
                }
                platform::TrayMenuAction::Ocr => {
                    self.begin_snip(ctx);
                    ctx.request_repaint();
                }
                platform::TrayMenuAction::Settings => {
                    self.open_settings(ctx);
                    ctx.request_repaint();
                }
                platform::TrayMenuAction::CheckUpdate => {
                    match self.update_state.clone() {
                        crate::updater::UpdateState::ReadyToRestart { .. } => {
                            self.apply_ready_update(ctx, false);
                        }
                        crate::updater::UpdateState::Available(info)
                            if info.asset_url.is_some() =>
                        {
                            self.open_settings_about(ctx);
                            self.start_update_download(info, true);
                        }
                        crate::updater::UpdateState::Idle
                        | crate::updater::UpdateState::UpToDate { .. }
                        | crate::updater::UpdateState::Failed { .. } => {
                            self.open_settings_about(ctx);
                            self.check_updates(true);
                        }
                        _ => {
                            self.open_settings_about(ctx);
                        }
                    }
                    ctx.request_repaint();
                }
                platform::TrayMenuAction::Quit => {
                    self.quitting = true;
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                    ctx.request_repaint();
                }
            }
        }
    }
}

impl eframe::App for GlosynApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_tray(ctx);

        let recording = self
            .settings_ui
            .as_ref()
            .is_some_and(|ui| ui.recording.is_some());
        if recording != self.hotkey_recording {
            self.hotkey_recording = recording;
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
            if recording {
                continue;
            }
            match trig_ev {
                TriggerEvent::DoubleCtrl => self.capture_selection(ctx),
                TriggerEvent::HoverSelection {
                    text,
                    cursor_phys,
                    source_hwnd,
                } => self.show_selection_badge(ctx, text, cursor_phys, source_hwnd),
                TriggerEvent::DismissBadge => {
                    if self.mode == Mode::Badge {
                        self.request_hide(ctx);
                    }
                }
            }
        }

        // Cross-DPI multi-monitor adaptation: smoothly refresh typography metrics
        // and logical sizing when dragged across monitors with different DPI scales.
        let ppp = ctx.pixels_per_point();
        if (ppp - self.last_pixels_per_point).abs() > 0.05 {
            self.last_pixels_per_point = ppp;
            let active_scale = self.active_ui_scale();
            theme::install_scaled(ctx, self.dark, active_scale);
            self.last_sent_size = None;
        }

        // Auto-dismiss the passive selection micro-badge on timeout or DPI-scaled cursor drift.
        if self.mode == Mode::Badge {
            let timed_out = self.badge.shown_at.elapsed() > Duration::from_millis(3600);
            let drifted = screen::cursor_position().is_some_and(|(cx, cy)| {
                badge_cursor_drifted(
                    (cx, cy),
                    self.badge.anchor_phys,
                    self.badge.badge_phys_rect,
                    self.badge.monitor_scale,
                )
            });
            if timed_out || drifted {
                self.request_hide(ctx);
            }
        }

        while let Ok(event) = self.hotkey_rx.try_recv() {
            if event.state == HotKeyState::Pressed
                && !recording
                && let Some(action) = self.hotkeys.as_ref().and_then(|h| h.action(event.id))
            {
                self.apply_hotkey(ctx, action);
            }
        }

        while let Ok(event) = self.run_rx.try_recv() {
            self.handle_run_event(event);
        }
        while let Ok(event) = self.event_rx.try_recv() {
            self.handle_app_event(ctx, event);
        }

        if self.settings.update.auto_check {
            match self.next_auto_update_check {
                Some(due) if Instant::now() >= due => {
                    self.check_updates(false);
                }
                None => {
                    self.next_auto_update_check = Some(Instant::now() + Duration::from_secs(6));
                }
                _ => {}
            }
        } else {
            self.next_auto_update_check = None;
        }

        // Auto-hide when the bubble or minimal overlay loses focus (unless pinned).
        let focused = ctx.input(|i| i.viewport().focused.unwrap_or(true));
        if focused {
            self.last_focused_at = Some(Instant::now());
        }
        let auto_hide_mode = (self.mode == Mode::Bubble && !self.bubble.pinned)
            || (self.mode == Mode::Minimal && !self.minimal.pinned);
        if auto_hide_mode
            && self.settings.bubble.auto_hide
            && !focused
            && self.last_focused
            && self.focus_grace.elapsed() > Duration::from_millis(260)
        {
            // Another window already received foreground focus on click; suppress
            // delayed `focus_window` so we never disrupt child focus or open menus there.
            self.remember_foreground();
            self.suppress_focus_restore_once = true;
            self.request_hide(ctx);
        }
        self.last_focused = focused;

        // Debounced translation while typing.
        if self.mode == Mode::Bubble
            && self.bubble.dirty
            && let Some(last) = self.bubble.last_edit
            && last.elapsed() > Duration::from_millis(650)
            && !self.bubble.source.trim().is_empty()
        {
            let text = self.bubble.source.clone();
            let source = self.bubble.source_lang.clone();
            let target = self.bubble.target_lang.clone();
            self.start_translation(text, source, target);
        }

        if let Some(at) = self.hide_after {
            if Instant::now() >= at {
                self.hide_after = None;
                self.applied_mode = None;
                self.apply_mode(ctx);
                // Paint one more transparent frame at the final 1x1 size.
                ctx.request_repaint();
            } else {
                ctx.request_repaint_after(Duration::from_millis(8));
            }
        }

        if self.applied_mode.is_none() && self.mode == Mode::Bubble {
            let w = self.bubble_width();
            let max_h = self.max_bubble_height();
            position_bubble(ctx, w, self.bubble_height.clamp(110.0, max_h));
        }
        self.apply_mode(ctx);
        if self.mode == Mode::Settings
            && let Some(at) = self.settings_refocus_at
        {
            if Instant::now() >= at {
                self.settings_refocus_at = None;
                // Re-assert top-level focus once after the native tray menu
                // has fully dismissed without re-triggering the reveal animation
                // or resetting the window's position.
                ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(ViewportCommand::Focus);
                let hwnd = platform::main_window();
                if hwnd != 0 {
                    platform::raise_window(hwnd);
                    platform::focus_window(hwnd);
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(40));
            }
        }
        if self.viewport_ready(ctx) {
            match self.mode {
                Mode::Hidden => {}
                Mode::Badge => crate::ui::draw_badge(self, ctx),
                Mode::Bubble => crate::ui::draw_bubble(self, ctx),
                Mode::Minimal => crate::ui::draw_minimal(self, ctx),
                Mode::Settings => crate::ui::draw_settings(self, ctx),
                Mode::Snip => crate::ui::draw_snip(self, ctx),
            }
        }

        if let Some(notice) = &self.notice
            && notice.created.elapsed() > Duration::from_secs(5)
        {
            self.notice = None;
        }
        let skeleton_animating = self.bubble.recognizing
            || self.minimal.recognizing
            || self
                .bubble
                .cards
                .iter()
                .any(|card| card.streaming && card.text.is_empty())
            || (self.minimal.loading && self.minimal.text.is_empty());
        if self.quitting {
            ctx.request_repaint();
        } else if self.mode == Mode::Badge {
            ctx.request_repaint_after(Duration::from_millis(90));
        } else if self.mode == Mode::Hidden {
            // All background event sources wake the viewport directly; keep a
            // gentle 250ms fallback tick in case eframe drops a hidden repaint.
            ctx.request_repaint_after(Duration::from_millis(250));
        } else if skeleton_animating {
            ctx.request_repaint_after(Duration::from_millis(33));
        } else if self.bubble.dirty
            && let Some(last) = self.bubble.last_edit
        {
            let remaining = Duration::from_millis(660).saturating_sub(last.elapsed());
            ctx.request_repaint_after(remaining.max(Duration::from_millis(20)));
        } else if let Some(notice) = &self.notice {
            let remaining = Duration::from_secs(5).saturating_sub(notice.created.elapsed());
            ctx.request_repaint_after(remaining.max(Duration::from_millis(50)));
        }
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        // The whole window is transparent; panels paint their own glass.
        [0.0, 0.0, 0.0, 0.0]
    }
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

fn build_hotkeys(settings: &Settings) -> Option<Hotkeys> {
    let mut hotkeys = Hotkeys {
        manager: GlobalHotKeyManager::new().ok()?,
        registered: Vec::new(),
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
    (config::HK_OCR, "截图翻译", HotkeyAction::Ocr),
    (config::HK_MINIMAL, "切换极简模式", HotkeyAction::Minimal),
];
impl Hotkeys {
    fn configure(&mut self, settings: &Settings, keep_previous_on_error: bool) {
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

fn validate_hotkey_group(
    entries: &[(&str, Option<&str>)],
    scope_label: &str,
) -> Result<(), String> {
    let mut seen: Vec<(Modifiers, Code, &str)> = Vec::new();
    for &(label, opt_text) in entries {
        let Some(text) = opt_text else {
            // Disabled via toggle switch or left blank ("未设置"): valid!
            continue;
        };
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let Some((modifiers, code)) = parse_hotkey(text) else {
            return Err(format!("{scope_label}「{label}」的快捷键格式无效：{text}"));
        };
        if modifiers.is_empty() {
            return Err(format!(
                "{scope_label}「{label}」至少需要包含一个修饰键（Ctrl / Alt / Shift / Win）"
            ));
        }
        if let Some((_, _, previous)) = seen
            .iter()
            .find(|(mods, key, _)| *mods == modifiers && *key == code)
        {
            return Err(format!(
                "{scope_label}「{label}」与「{previous}」的快捷键冲突"
            ));
        }
        seen.push((modifiers, code, label));
    }
    Ok(())
}

fn validate_hotkeys(settings: &Settings) -> Result<(), String> {
    let hk = &settings.hotkeys;
    let mut entries: Vec<_> = GLOBAL_SHORTCUTS
        .iter()
        .map(|&(id, label, _)| (label, hk.active_combo(id)))
        .collect();
    entries.extend(
        config::PANEL_SHORTCUTS
            .iter()
            .map(|&(id, label)| (label, hk.active_combo(id))),
    );
    if hk.active_combo(config::HK_APP_COPY_NUMBERED).is_some() && hk.numbered_copy(1).is_none() {
        return Err("按序号复制需使用修饰键和数字 1。".into());
    }
    let numbers: Vec<_> = (2..=9)
        .filter_map(|number| hk.numbered_copy(number))
        .collect();
    entries.extend(
        numbers
            .iter()
            .map(|combo| ("按序号复制译文", Some(combo.as_str()))),
    );
    validate_hotkey_group(&entries, "")
}

fn parse_hotkey(text: &str) -> Option<(Modifiers, Code)> {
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

fn build_trigger_config(settings: &Settings) -> TriggerConfig {
    TriggerConfig {
        double_ctrl: settings.hotkeys.double_ctrl,
        selection_badge: settings.hotkeys.selection_badge,
        fullscreen_dnd: settings.fullscreen_dnd,
        excluded_apps: settings.hotkeys.excluded_apps.clone(),
    }
}

fn build_tray_menu_state(
    hotkeys: Option<&Hotkeys>,
    errors: &[String],
    update_state: &crate::updater::UpdateState,
) -> platform::TrayMenuState {
    let eff = hotkeys.map(|h| &h.effective);
    let resolve = |action| {
        eff.and_then(|m| m.get(&action))
            .cloned()
            .unwrap_or_default()
    };
    let update_label = match update_state {
        crate::updater::UpdateState::ReadyToRestart { info, .. } => {
            Some(format!("新版本 {} 已就绪（点击重启）", info.tag))
        }
        crate::updater::UpdateState::Available(info) => {
            Some(format!("发现新版本 {}（点击更新）", info.tag))
        }
        crate::updater::UpdateState::Downloading { info, .. } => {
            Some(format!("正在下载 {}…", info.tag))
        }
        _ => None,
    };
    platform::TrayMenuState {
        panel_hotkey: resolve(HotkeyAction::Panel),
        selection_hotkey: resolve(HotkeyAction::Selection),
        ocr_hotkey: resolve(HotkeyAction::Ocr),
        update_label,
        warning: errors.first().cloned(),
    }
}

fn current_window_logical_origin() -> Option<(screen::MonitorInfo, Pos2)> {
    let hwnd = platform::main_window();
    let (left, top, right, bottom) = platform::window_rect(hwnd)?;
    if right - left < 80 || bottom - top < 40 {
        return None;
    }
    let info = screen::monitor_at_point((left + right) / 2, (top + bottom) / 2)?;
    let (lx, ly) = info.physical_to_logical(left, top);
    Some((info, Pos2::new(lx, ly)))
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
) -> Pos2 {
    let left = info.logical_work_x() + 12.0;
    let top = info.logical_work_y() + 12.0;
    let right = info.logical_work_x() + info.logical_work_width() - width - 12.0;
    let bottom = info.logical_work_y() + info.logical_work_height() - height - 12.0;
    Pos2::new(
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

pub fn position_bubble(ctx: &egui::Context, width: f32, height: f32) {
    let Some(info) = screen::monitor_at_cursor() else {
        return;
    };
    let (cx, cy) = screen::cursor_position().unwrap_or((info.work_x, info.work_y));
    let (lx, ly) = info.physical_to_logical(cx, cy);
    position_in_monitor(ctx, &info, lx + 16.0, ly + 16.0, width, height);
}

pub fn position_in_monitor(
    ctx: &egui::Context,
    info: &screen::MonitorInfo,
    desired_x: f32,
    desired_y: f32,
    width: f32,
    height: f32,
) {
    let pos = clamp_in_monitor(info, desired_x, desired_y, width, height);
    ctx.send_viewport_cmd(ViewportCommand::OuterPosition(pos));
}

fn settings_window_geometry(ui_scale: f32) -> (Vec2, Vec2, Option<Pos2>) {
    let scale = theme::clamp_scale(ui_scale);
    let desired_w = (780.0 * scale.max(1.0)).round();
    let desired_h = (620.0 * scale.max(1.0)).round();
    let base_min_w = (680.0 * scale.clamp(0.92, 1.15)).round();
    let base_min_h = (460.0 * scale.clamp(0.92, 1.15)).round();
    let Some(info) = screen::monitor_at_cursor() else {
        return (
            Vec2::new(desired_w, desired_h),
            Vec2::new(base_min_w, base_min_h),
            None,
        );
    };
    let avail_w = (info.logical_work_width() - 28.0).max(560.0);
    let avail_h = (info.logical_work_height() - 28.0).max(400.0);
    let width = desired_w.min(avail_w);
    let height = desired_h.min(avail_h);
    let min_size = Vec2::new(width.min(base_min_w), height.min(base_min_h));
    let x = info.logical_work_x() + (info.logical_work_width() - width).max(0.0) * 0.5;
    let y = info.logical_work_y() + (info.logical_work_height() - height).max(0.0) * 0.5;
    (Vec2::new(width, height), min_size, Some(Pos2::new(x, y)))
}

fn truncate(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push('…');
    }
    out
}

fn minimal_prefers(
    current: Option<usize>,
    current_finalized: bool,
    candidate: usize,
    final_result: bool,
) -> bool {
    match current {
        None => true,
        Some(best) if candidate < best => true,
        Some(best) if candidate == best => final_result || !current_finalized,
        Some(_) => false,
    }
}

#[cfg(test)]
mod workflow_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Settings;

    fn with_hotkeys(panel: &str, selection: &str, ocr: &str, minimal: &str) -> Settings {
        let mut settings = Settings::default();
        settings.hotkeys.panel = panel.to_owned();
        settings.hotkeys.selection = selection.to_owned();
        settings.hotkeys.ocr = ocr.to_owned();
        settings.hotkeys.minimal_translation = minimal.to_owned();
        settings
    }

    #[test]
    fn accepts_distinct_hotkeys() {
        let settings = with_hotkeys("Ctrl+Alt+A", "Ctrl+Alt+D", "Ctrl+Alt+S", "Ctrl+Alt+F");
        assert!(validate_hotkeys(&settings).is_ok());
    }

    #[test]
    fn saving_unrelated_settings_preserves_registered_hotkey() {
        let mut app = GlosynApp::for_test(egui::Context::default());
        app.settings = with_hotkeys("Ctrl+Alt+Shift+F11", "", "", "");
        app.hotkeys = build_hotkeys(&app.settings);
        let panel = HotkeyAction::Panel;
        assert!(app.effective_hotkeys().unwrap().contains_key(&panel));
        app.rebuild_hotkeys();
        assert!(app.effective_hotkeys().unwrap().contains_key(&panel));
        let occupied = with_hotkeys("Ctrl+Alt+Shift+F10", "", "", "");
        let other = build_hotkeys(&occupied).unwrap();
        assert!(other.errors.is_empty());
        app.settings = occupied;
        app.rebuild_hotkeys();
        assert!(!app.hotkey_errors.is_empty());
        assert_eq!(
            app.effective_hotkeys().unwrap()[&panel],
            "Ctrl+Alt+Shift+F11"
        );
    }

    #[test]
    fn opening_history_replays_saved_text_without_starting_a_run() {
        let mut app = GlosynApp::for_test(egui::Context::default());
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
    fn editing_source_rejects_old_completions_and_lexical_results() {
        let ctx = egui::Context::default();
        let mut app = GlosynApp::for_test(ctx.clone());
        app.settings.history_enabled = false;
        app.active_run = Some(TranslationRun {
            id: 1,
            source: "alpha".into(),
            source_lang: "en".into(),
            target_lang: "zh-HANS".into(),
        });
        let mut card = CardState::new(Service::Google);
        card.run_id = 1;
        app.bubble.cards.push(card);
        app.bubble.source = "beta".into();
        app.on_source_edited();
        app.handle_run_event(RunEvent::Done {
            run_id: 1,
            service: Service::Google,
            result: Box::new(translate::ProviderResult {
                text: "alpha 的译文".into(),
                detected_lang: "en".into(),
                dictionary: None,
            }),
        });
        app.handle_app_event(
            &ctx,
            AppEvent::Lexical {
                run_id: 1,
                entry: Some(translate::DictionaryEntry::default()),
            },
        );
        assert!(app.history.entries.is_empty() && app.bubble.cards.is_empty());
        assert!(app.bubble.lexical.is_none() && app.bubble.dirty);
    }

    #[test]
    fn offline_only_minimal_translation_finishes_without_a_network_lexical_task() {
        let mut app = GlosynApp::for_test(egui::Context::default());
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
        assert!(app.minimal.dictionary.is_some() && !app.minimal.text.is_empty());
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
            let mut app = GlosynApp::for_test(egui::Context::default());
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
    fn clearing_source_resets_dirty_and_stale_cards() {
        let ctx = egui::Context::default();
        let mut app = GlosynApp::for_test(ctx);
        app.bubble.source = "hello".into();
        app.on_source_edited();
        assert!(app.bubble.dirty);
        app.bubble
            .cards
            .push(CardState::new(Service::IndexTranslate));

        app.bubble.source = "   ".into();
        app.on_source_edited();
        assert!(!app.bubble.dirty);
        assert!(app.bubble.last_edit.is_none());
        assert!(app.bubble.cards.is_empty());
    }

    #[test]
    fn minimal_waits_for_remaining_services_before_showing_error() {
        let ctx = egui::Context::default();
        let mut app = GlosynApp::for_test(ctx);
        app.mode = Mode::Minimal;
        app.active_is_minimal = true;
        app.settings.history_enabled = false;
        app.active_run = Some(TranslationRun {
            id: 7,
            source: "hello".into(),
            source_lang: "en".into(),
            target_lang: "zh-HANS".into(),
        });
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
            }),
        });
        assert_eq!(app.minimal.text, "你好");
        assert!(app.minimal.error.is_none());
        assert!(!app.minimal.loading);
    }

    #[test]
    fn renders_all_views_cleanly_without_id_clashes() {
        let ctx = egui::Context::default();
        theme::install(&ctx, true);
        let mut app = GlosynApp::for_test(ctx.clone());

        // 1. Bubble with identifier translation, LLM profile bar, history drawer & error card
        app.settings.services.enabled.push("openai".into());
        app.history.record(HistoryEntry {
            source: "ephemeral".into(),
            translation: "短暂的".into(),
            phonetic: "ɪˈfemərəl".into(),
            starred: true,
            ..Default::default()
        });
        app.bubble.show_history = true;
        app.bubble.source = "获取用户配置".into();
        let mut ok_card = CardState::new(Service::IndexTranslate);
        ok_card.text = "Get user configuration".into();
        ok_card.finished = true;
        let mut dict_card = CardState::new(Service::Dictionary);
        dict_card.text = "/ɡet/\nv. 获取".into();
        dict_card.dictionary = Some(translate::DictionaryEntry {
            headword: "configured".into(),
            base_lemma: Some("configure".into()),
            meanings: "vt. 配置\nn. 配置项".into(),
            phonetic: "kənˈfɪɡjərd".into(),
            uk_phonetic: "kənˈfɪɡəd".into(),
            us_phonetic: "kənˈfɪɡjərd".into(),
            pos_items: vec![
                translate::PosItem::simple("vt.", "配置；设定"),
                translate::PosItem::simple("n.", "配置项"),
            ],
            word_forms: vec![("过去式".into(), "configured".into())],
            derivatives: vec![("n.".into(), "configuration 配置".into())],
        });
        dict_card.finished = true;
        let mut err_card = CardState::new(Service::OpenAI);
        err_card.error = Some("未配置，请先在设置中填写密钥。".into());
        err_card.finished = true;
        app.bubble.cards = vec![ok_card, dict_card, err_card];
        let _ = ctx.run(egui::RawInput::default(), |c| {
            crate::ui::draw_bubble(&mut app, c);
        });
        app.bubble.history_starred_only = true;
        let _ = ctx.run(egui::RawInput::default(), |c| {
            crate::ui::draw_bubble(&mut app, c);
        });

        // 1b. Selection micro-badge view
        app.mode = Mode::Badge;
        app.badge.text = "selected".into();
        let _ = ctx.run(egui::RawInput::default(), |c| {
            crate::ui::draw_badge(&mut app, c);
        });

        // 2. Minimal view (with lexical dictionary entry & naming conversion)
        app.mode = Mode::Minimal;
        app.minimal.text = "Get user configuration".into();
        app.minimal.dictionary = app.bubble.cards[1].dictionary.clone();
        app.minimal.service = Some(Service::IndexTranslate);
        let _ = ctx.run(egui::RawInput::default(), |c| {
            crate::ui::draw_minimal(&mut app, c);
        });

        // 3. Settings tabs and update states at 122% scale
        app.mode = Mode::Settings;
        app.settings.ui_scale = 1.22;
        theme::install_scaled(&ctx, true, 1.22);
        app.update_state = crate::updater::UpdateState::Available(crate::updater::ReleaseInfo {
            tag: "v0.1.0".into(),
            version: "0.1.0".into(),
            prerelease: false,
            published_at: "2026-11-30".into(),
            html_url: "https://github.com/pastchais/glosyn/releases/tag/v0.1.0".into(),
            notes: "- 新增词性与词形展示\n- 支持自动与手动更新".into(),
            asset_url: Some(
                "https://github.com/pastchais/glosyn/releases/download/v0.1.1/glosyn.exe".into(),
            ),
            asset_name: "glosyn.exe".into(),
            sums_url: None,
            inline_asset_sha256: None,
            inline_exe_sha256: None,
        });
        app.settings_ui = Some(SettingsUi::new(
            &app.settings,
            &app.credentials,
            Mode::Bubble,
        ));
        for tab in [
            SettingsTab::General,
            SettingsTab::Services,
            SettingsTab::Hotkeys,
            SettingsTab::About,
        ] {
            if let Some(ui) = &mut app.settings_ui {
                ui.tab = tab;
                ui.expanded = Some(Service::OpenAI);
            }
            let _ = ctx.run(egui::RawInput::default(), |c| {
                crate::ui::draw_settings(&mut app, c);
            });
        }
        // 4. Snip view with active selection and 3.5x magnifier loupe
        app.mode = Mode::Snip;
        let dummy_img = image::RgbaImage::from_pixel(64, 64, image::Rgba([30, 40, 60, 255]));
        let color_img = egui::ColorImage::from_rgba_unmultiplied([64, 64], dummy_img.as_raw());
        app.snip.texture =
            Some(ctx.load_texture("test-snip", color_img, egui::TextureOptions::LINEAR));
        app.snip.screenshot = Some(screen::Screenshot {
            image: dummy_img,
            monitor: screen::MonitorInfo {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                work_x: 0,
                work_y: 0,
                work_width: 1920,
                work_height: 1032,
                scale: 1.5,
                is_primary: true,
            },
        });
        app.snip.start = Some(Pos2::new(20.0, 20.0));
        app.snip.current = Some(Pos2::new(160.0, 90.0));
        let _ = ctx.run(egui::RawInput::default(), |c| {
            crate::ui::draw_snip(&mut app, c);
        });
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
    fn reveal_opacity_starts_above_zero_and_language_swap_handles_auto() {
        let ctx = egui::Context::default();
        let mut app = GlosynApp::for_test(ctx.clone());
        app.reveal_pending = true;
        let first_alpha = app.reveal_opacity(&ctx);
        assert!((0.24..=1.0).contains(&first_alpha));

        app.bubble.source_lang = "auto".into();
        app.bubble.target_lang = "zh-HANS".into();
        app.bubble.detected = "en".into();
        assert!(app.swap_languages());
        assert_eq!(app.bubble.source_lang, "zh-HANS");
        assert_eq!(app.bubble.target_lang, "en");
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
    fn minimal_result_prefers_earlier_service() {
        assert!(minimal_prefers(None, false, 3, true));
        assert!(minimal_prefers(Some(2), false, 1, false));
        assert!(!minimal_prefers(Some(1), false, 2, false));
        assert!(!minimal_prefers(Some(1), false, 2, true));
        // The winning streaming service must keep updating on subsequent chunks
        // until it finalizes.
        assert!(minimal_prefers(Some(1), false, 1, false));
        assert!(minimal_prefers(Some(1), false, 1, true));
        // Once finalized, stale non-final chunks from the same rank cannot overwrite.
        assert!(!minimal_prefers(Some(1), true, 1, false));
        // A higher-priority service (lower rank) can still preempt a finalized lower one.
        assert!(minimal_prefers(Some(1), true, 0, false));
    }

    #[test]
    fn empty_bubble_height_converges_without_downward_creep() {
        let ctx = egui::Context::default();
        theme::install(&ctx, true);
        let mut app = GlosynApp::for_test(ctx.clone());
        app.mode = Mode::Bubble;
        app.bubble.cards.clear();
        app.bubble.source.clear();

        // Simulate initial oversized 480x420 viewport feeding back `app.bubble_height`
        // across 40 consecutive frames over 2 seconds.
        let mut sim_h = 420.0_f32;
        for step in 0..40 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    Pos2::ZERO,
                    Vec2::new(480.0, sim_h),
                )),
                time: Some(step as f64 * 0.05),
                ..Default::default()
            };
            let _ = ctx.run(input, |c| {
                crate::ui::draw_bubble(&mut app, c);
            });
            sim_h = app.bubble_height;
        }
        let settled = app.bubble_height;
        assert!(
            (110.0..=230.0).contains(&settled),
            "unexpected empty bubble height: {settled}"
        );

        // Run 15 more frames and verify zero upward/downward drift.
        for step in 40..55 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    Pos2::ZERO,
                    Vec2::new(480.0, sim_h),
                )),
                time: Some(step as f64 * 0.05),
                ..Default::default()
            };
            let _ = ctx.run(input, |c| {
                crate::ui::draw_bubble(&mut app, c);
            });
            sim_h = app.bubble_height;
        }
        assert!((app.bubble_height - settled).abs() < 0.01);

        // Also verify source identifier strip renders cleanly when translating code -> Chinese.
        app.bubble.source = "getUserProfile".into();
        let mut cn_card = CardState::new(Service::IndexTranslate);
        cn_card.text = "获取用户个人资料".into();
        cn_card.finished = true;
        app.bubble.cards = vec![cn_card];
        let _ = ctx.run(egui::RawInput::default(), |c| {
            crate::ui::draw_bubble(&mut app, c);
        });
    }

    #[test]
    fn bubble_temp_llm_profile_overrides_without_mutating_saved_default() {
        let ctx = egui::Context::default();
        let mut app = GlosynApp::for_test(ctx.clone());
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
        app.request_hide(&ctx);
        assert_eq!(app.active_llm_profile(), "standard");
        assert!(app.bubble.llm_profile_override.is_none());
    }
}
