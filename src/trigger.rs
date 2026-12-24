//! Lightweight selection triggers: Double-Ctrl detector, passive UIA mouse
//! selection badge watcher, and per-application exclusion matching.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, unbounded};
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, HHOOK, KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT,
    PM_NOREMOVE, PeekMessageW, PostThreadMessageW, SetWindowsHookExW, TranslateMessage,
    UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_APP, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONDOWN, WM_RBUTTONDOWN, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONDOWN,
};

use crate::{diagnostics, platform, screen, selection};

const VK_LBUTTON: i32 = 0x01;
const VK_RBUTTON: i32 = 0x02;
const VK_CONTROL: u32 = 0x11;
const VK_LCONTROL: u32 = 0xA2;
const VK_RCONTROL: u32 = 0xA3;
const LLKHF_INJECTED: u32 = 0x10;
const LLMHF_INJECTED: u32 = 0x01;
const HOOK_RECONCILE_MESSAGE: u32 = WM_APP + 0x31;

const MAX_TAP_HOLD: Duration = Duration::from_millis(260);
const MAX_DOUBLE_GAP: Duration = Duration::from_millis(340);

// A final HWND equality check alone misses switches away and back while translating.
static FOREGROUND_EPOCH: AtomicU64 = AtomicU64::new(0);

pub fn foreground_epoch() -> Option<u64> {
    let epoch = FOREGROUND_EPOCH.load(Ordering::Acquire);
    (epoch != 0).then_some(epoch)
}

unsafe extern "system" fn foreground_changed(
    _: HWINEVENTHOOK,
    _: u32,
    _: windows::Win32::Foundation::HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    FOREGROUND_EPOCH.fetch_add(1, Ordering::Release);
}

pub(crate) fn watch_foreground() -> HWINEVENTHOOK {
    use windows::Win32::UI::WindowsAndMessaging::{EVENT_SYSTEM_FOREGROUND, WINEVENT_OUTOFCONTEXT};
    let hook = unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(foreground_changed),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        )
    };
    if !hook.is_invalid() {
        FOREGROUND_EPOCH.fetch_add(1, Ordering::Release);
    }
    hook
}

#[derive(Debug, Clone)]
pub enum TriggerEvent {
    DoubleCtrl {
        source_hwnd: isize,
    },
    HoverSelection {
        /// `Some(text)` when captured passively via UIA/Win32; `None` when
        /// triggered via I-Beam cursor heuristic (captured only on badge click).
        text: Option<String>,
        cursor_phys: (i32, i32),
        source_hwnd: isize,
    },
    FollowSelection {
        text: String,
        source_hwnd: isize,
    },
    FollowSelectionCapture {
        source_hwnd: isize,
    },
    DismissBadge,
}

#[derive(Clone, Default)]
pub struct TriggerConfig {
    pub double_ctrl: bool,
    pub selection_badge: bool,
    pub selection_badge_ibeam: bool,
    pub follow_selection: bool,
    pub fullscreen_dnd: bool,
    pub excluded_apps: String,
    /// Runtime do-not-disturb: suppresses DoubleCtrl and HoverSelection triggers.
    pub paused: bool,
}

fn hooks_needed(cfg: &TriggerConfig, badge_visible: bool) -> bool {
    badge_visible
        || (!cfg.paused && (cfg.double_ctrl || cfg.selection_badge || cfg.follow_selection))
}

/// Pure, deterministic state machine for detecting two clean consecutive taps
/// of `Ctrl` without any intervening keys, mouse clicks, or long holds.
#[derive(Default)]
pub struct DoubleCtrlDetector {
    ctrl_down: bool,
    down_at: Option<Instant>,
    interrupted: bool,
    first_tap_up: Option<Instant>,
    source_hwnd: isize,
    other_modifiers: std::collections::HashSet<u32>,
}

impl DoubleCtrlDetector {
    pub fn reset(&mut self) {
        self.source_hwnd = 0;
        self.ctrl_down = false;
        self.down_at = None;
        self.interrupted = false;
        self.first_tap_up = None;
        self.other_modifiers.clear();
    }

    pub fn on_key_in_window(
        &mut self,
        vk: u32,
        is_down: bool,
        at: Instant,
        source_hwnd: isize,
    ) -> bool {
        if source_hwnd != self.source_hwnd {
            self.reset();
            self.source_hwnd = source_hwnd;
        }
        self.on_key(vk, is_down, at)
    }

    pub fn on_pointer_click(&mut self) {
        self.interrupted = true;
        self.first_tap_up = None;
    }

    pub fn on_key(&mut self, vk: u32, is_down: bool, now: Instant) -> bool {
        let is_ctrl = matches!(vk, VK_CONTROL | VK_LCONTROL | VK_RCONTROL);
        if !is_ctrl {
            if is_modifier(vk) {
                if is_down {
                    self.other_modifiers.insert(vk);
                } else {
                    self.other_modifiers.remove(&vk);
                }
            }
            self.interrupted = true;
            self.first_tap_up = None;
            return false;
        }

        if is_down {
            // Ignore typematic key-repeat while Ctrl is already held down.
            if !self.ctrl_down {
                self.ctrl_down = true;
                self.down_at = Some(now);
                self.interrupted = !self.other_modifiers.is_empty();
            } else if self
                .down_at
                .is_some_and(|t| now.saturating_duration_since(t) > MAX_TAP_HOLD)
            {
                self.interrupted = true;
                self.first_tap_up = None;
            }
            false
        } else {
            if !self.ctrl_down {
                return false;
            }
            self.ctrl_down = false;
            let held_short = self
                .down_at
                .is_some_and(|t| now.saturating_duration_since(t) <= MAX_TAP_HOLD);
            self.down_at = None;

            if self.interrupted || !held_short {
                self.interrupted = false;
                self.first_tap_up = None;
                return false;
            }

            if let Some(prev_up) = self.first_tap_up
                && now.saturating_duration_since(prev_up) <= MAX_DOUBLE_GAP
            {
                self.first_tap_up = None;
                return true;
            }

            self.first_tap_up = Some(now);
            false
        }
    }
}

fn is_modifier(vk: u32) -> bool {
    matches!(vk, 0x10 | 0x12 | 0x5b | 0x5c | 0xa0..=0xa5)
}

/// Case-insensitive process exclusion check. Accepts comma, semicolon, or
/// newline-separated names with or without `.exe` (e.g. `code, WindowsTerminal.exe`).
pub fn is_app_excluded(exe_name: &str, raw_list: &str) -> bool {
    let exe = exe_name.trim().to_ascii_lowercase();
    if exe.is_empty() {
        return false;
    }
    let exe_stem = exe.strip_suffix(".exe").unwrap_or(&exe);
    raw_list
        .split([',', ';', '，', '；', '、', '\n', '\r'])
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .any(|entry| {
            let stem = entry.strip_suffix(".exe").unwrap_or(&entry);
            entry == exe || stem == exe_stem
        })
}

pub fn window_block_reason(cfg: &TriggerConfig, hwnd: isize) -> Option<&'static str> {
    if hwnd == 0 {
        return Some("no_foreground_window");
    }
    if platform::window_process_id(hwnd) == std::process::id() {
        return Some("self_window");
    }
    if platform::is_shell_window(hwnd) {
        return Some("shell_window");
    }
    if cfg.fullscreen_dnd {
        let fs = platform::fullscreen_reason();
        if fs.is_busy() {
            return Some(fs.as_str());
        }
    }
    if !cfg.excluded_apps.trim().is_empty()
        && let Some(exe) = platform::process_executable_name(hwnd)
        && is_app_excluded(&exe, &cfg.excluded_apps)
    {
        return Some("excluded_app");
    }
    None
}

pub fn window_allowed(cfg: &TriggerConfig, hwnd: isize) -> bool {
    window_block_reason(cfg, hwnd).is_none()
}

fn drag_down_matches_source(down_hwnd: isize, down_point_hwnd: isize, source_hwnd: isize) -> bool {
    down_hwnd == source_hwnd
        || platform::window_process_id(down_hwnd) == std::process::id()
        || down_point_hwnd == source_hwnd
}

fn follow_capture_allowed(
    cfg: &TriggerConfig,
    uia_text: Option<&str>,
    beamed: bool,
    integrity: platform::IntegrityRelation,
) -> bool {
    cfg.follow_selection
        && uia_text.is_none()
        && beamed
        && integrity != platform::IntegrityRelation::ElevatedTarget
}

fn deferred_badge_allowed(
    cfg: &TriggerConfig,
    beamed: bool,
    integrity: platform::IntegrityRelation,
) -> bool {
    cfg.selection_badge
        && !cfg.follow_selection
        && cfg.selection_badge_ibeam
        && beamed
        && integrity != platform::IntegrityRelation::ElevatedTarget
}

#[derive(Clone, Copy)]
enum GestureEvent {
    Key {
        vk: u32,
        is_down: bool,
        at: Instant,
        source_hwnd: isize,
    },
    PointerDown,
    Reset,
}

#[derive(Clone, Copy)]
enum MouseEvent {
    LeftDown {
        at: Instant,
        pos: (i32, i32),
        injected: bool,
        source_hwnd: isize,
    },
    LeftUp {
        at: Instant,
        pos: (i32, i32),
        injected: bool,
        source_hwnd: isize,
    },
    RightDown {
        pos: (i32, i32),
    },
    Reset,
}

#[derive(Clone, Copy)]
struct MouseDownState {
    at: Instant,
    pos: (i32, i32),
    ibeam: bool,
    source_hwnd: isize,
    point_hwnd: isize,
}

static HOOK_KEY_TX: OnceLock<Sender<GestureEvent>> = OnceLock::new();
static HOOK_MOUSE_TX: OnceLock<Sender<MouseEvent>> = OnceLock::new();
static HOOK_ACTIVE: AtomicBool = AtomicBool::new(false);
static HOOKS_NEEDED: AtomicBool = AtomicBool::new(false);
static HOOK_THREAD_ID: AtomicU32 = AtomicU32::new(0);

fn request_hook_reconcile(needed: bool) {
    HOOKS_NEEDED.store(needed, Ordering::Release);
    if !needed {
        HOOK_ACTIVE.store(false, Ordering::Release);
    }

    let thread_id = HOOK_THREAD_ID.load(Ordering::Acquire);
    if thread_id != 0 {
        unsafe {
            let _ = PostThreadMessageW(thread_id, HOOK_RECONCILE_MESSAGE, WPARAM(0), LPARAM(0));
        }
    }
}

unsafe fn reconcile_low_level_hooks(
    keyboard_hook: &mut Option<HHOOK>,
    mouse_hook: &mut Option<HHOOK>,
) {
    if HOOKS_NEEDED.load(Ordering::Acquire) {
        if keyboard_hook.is_none() {
            *keyboard_hook = unsafe {
                SetWindowsHookExW(WH_KEYBOARD_LL, Some(low_level_keyboard_proc), None, 0)
            }
            .ok();
        }
        if mouse_hook.is_none() {
            *mouse_hook =
                unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(low_level_mouse_proc), None, 0) }.ok();
        }
        HOOK_ACTIVE.store(
            keyboard_hook.is_some() || mouse_hook.is_some(),
            Ordering::Release,
        );
        return;
    }

    HOOK_ACTIVE.store(false, Ordering::Release);
    if let Some(hook) = keyboard_hook.take() {
        let _ = unsafe { UnhookWindowsHookEx(hook) };
    }
    if let Some(hook) = mouse_hook.take() {
        let _ = unsafe { UnhookWindowsHookEx(hook) };
    }
}

unsafe extern "system" fn low_level_keyboard_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 && HOOK_ACTIVE.load(Ordering::Relaxed) {
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        if info.flags.0 & LLKHF_INJECTED == 0 {
            let msg = wparam.0 as u32;
            let is_down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
            let is_up = matches!(msg, WM_KEYUP | WM_SYSKEYUP);
            if (is_down || is_up)
                && let Some(tx) = HOOK_KEY_TX.get()
            {
                let _ = tx.send(GestureEvent::Key {
                    vk: info.vkCode,
                    is_down,
                    at: Instant::now(),
                    source_hwnd: platform::foreground_window(),
                });
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn low_level_mouse_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 && HOOK_ACTIVE.load(Ordering::Relaxed) {
        let msg = wparam.0 as u32;
        if matches!(
            msg,
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
        ) && let Some(tx) = HOOK_KEY_TX.get()
        {
            let _ = tx.send(GestureEvent::PointerDown);
        }
        if matches!(msg, WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN)
            && let Some(tx) = HOOK_MOUSE_TX.get()
        {
            let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
            let pos = (info.pt.x, info.pt.y);
            let injected = info.flags & LLMHF_INJECTED != 0;
            let ev = match msg {
                WM_LBUTTONDOWN => MouseEvent::LeftDown {
                    at: Instant::now(),
                    pos,
                    injected,
                    source_hwnd: platform::foreground_window(),
                },
                WM_LBUTTONUP => MouseEvent::LeftUp {
                    at: Instant::now(),
                    pos,
                    injected,
                    source_hwnd: platform::foreground_window(),
                },
                _ => MouseEvent::RightDown { pos },
            };
            let _ = tx.send(ev);
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

pub struct TriggerHandle {
    shared: Arc<Mutex<TriggerConfig>>,
    badge_visible: Arc<AtomicBool>,
    suspended: Arc<AtomicBool>,
    key_tx: Sender<GestureEvent>,
    mouse_tx: Sender<MouseEvent>,
}

impl TriggerHandle {
    pub fn update_config(&self, cfg: TriggerConfig) {
        let visible = self.badge_visible.load(Ordering::Relaxed);
        if let Ok(mut guard) = self.shared.lock() {
            if cfg.paused && !guard.paused {
                let _ = self.key_tx.send(GestureEvent::Reset);
                let _ = self.mouse_tx.send(MouseEvent::Reset);
            }
            *guard = cfg.clone();
        }
        request_hook_reconcile(hooks_needed(&cfg, visible));
    }

    pub fn set_badge_visible(&self, visible: bool) {
        self.badge_visible.store(visible, Ordering::Relaxed);
        let cfg = self
            .shared
            .lock()
            .ok()
            .map(|guard| guard.clone())
            .unwrap_or_default();
        request_hook_reconcile(hooks_needed(&cfg, visible));
    }

    pub fn set_suspended(&self, suspended: bool) {
        self.suspended.store(suspended, Ordering::Relaxed);
    }
}

pub fn spawn(
    initial: TriggerConfig,
    wake: Arc<dyn Fn() + Send + Sync>,
) -> (TriggerHandle, Receiver<TriggerEvent>) {
    let (ev_tx, ev_rx) = unbounded::<TriggerEvent>();
    let (key_tx, key_rx) = unbounded::<GestureEvent>();
    let (mouse_tx, mouse_rx) = unbounded::<MouseEvent>();
    let _ = HOOK_KEY_TX.set(key_tx.clone());
    let _ = HOOK_MOUSE_TX.set(mouse_tx.clone());
    HOOKS_NEEDED.store(hooks_needed(&initial, false), Ordering::Release);
    HOOK_ACTIVE.store(false, Ordering::Release);

    let shared = Arc::new(Mutex::new(initial));
    let badge_visible = Arc::new(AtomicBool::new(false));
    let suspended = Arc::new(AtomicBool::new(false));

    // 1. Dedicated Win32 message-pump thread for WH_KEYBOARD_LL + WH_MOUSE_LL (zero polling).
    std::thread::spawn(|| unsafe {
        let thread_id = GetCurrentThreadId();
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        HOOK_THREAD_ID.store(thread_id, Ordering::Release);

        let mut kbd = None;
        let mut mouse = None;
        reconcile_low_level_hooks(&mut kbd, &mut mouse);
        let foreground = watch_foreground();
        diagnostics::record_hook_status(kbd.is_some(), mouse.is_some(), !foreground.is_invalid());
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            if msg.message == HOOK_RECONCILE_MESSAGE {
                reconcile_low_level_hooks(&mut kbd, &mut mouse);
                diagnostics::record_hook_status(
                    kbd.is_some(),
                    mouse.is_some(),
                    !foreground.is_invalid(),
                );
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        HOOK_ACTIVE.store(false, Ordering::Release);
        if let Some(hook) = kbd {
            let _ = UnhookWindowsHookEx(hook);
        }
        if let Some(hook) = mouse {
            let _ = UnhookWindowsHookEx(hook);
        }
        HOOK_THREAD_ID.store(0, Ordering::Release);
    });

    // 2. Key state-machine processor thread (completely decoupled from OS hook callback).
    {
        let shared_k = shared.clone();
        let badge_vis_k = badge_visible.clone();
        let suspended_k = suspended.clone();
        let tx_k = ev_tx.clone();
        let wake_k = wake.clone();
        std::thread::spawn(move || {
            let mut detector = DoubleCtrlDetector::default();
            let mut was_paused = false;
            while let Ok(raw) = key_rx.recv() {
                if suspended_k.load(Ordering::Relaxed) {
                    detector.reset();
                    continue;
                }
                let cfg = shared_k
                    .lock()
                    .ok()
                    .map(|guard| guard.clone())
                    .unwrap_or_default();
                if cfg.paused && !was_paused {
                    detector.reset();
                }
                was_paused = cfg.paused;
                let GestureEvent::Key {
                    vk,
                    is_down,
                    at,
                    source_hwnd,
                } = raw
                else {
                    match raw {
                        GestureEvent::PointerDown => detector.on_pointer_click(),
                        GestureEvent::Reset => detector.reset(),
                        GestureEvent::Key { .. } => unreachable!(),
                    }
                    continue;
                };
                let is_ctrl_vk = matches!(vk, VK_CONTROL | VK_LCONTROL | VK_RCONTROL);
                if badge_vis_k.load(Ordering::Relaxed) && is_down && !is_ctrl_vk {
                    let _ = tx_k.send(TriggerEvent::DismissBadge);
                    wake_k();
                }
                let mouse_down = unsafe {
                    (GetAsyncKeyState(VK_LBUTTON) as u16 & 0x8000 != 0)
                        || (GetAsyncKeyState(VK_RBUTTON) as u16 & 0x8000 != 0)
                };
                if mouse_down {
                    detector.on_pointer_click();
                    if is_down {
                        continue;
                    }
                }
                if detector.on_key_in_window(vk, is_down, at, source_hwnd)
                    && cfg.double_ctrl
                    && !cfg.paused
                    && platform::foreground_window() == source_hwnd
                {
                    if let Some(reason) = window_block_reason(&cfg, source_hwnd) {
                        diagnostics::info(
                            diagnostics::Category::Trigger,
                            "double_ctrl_blocked",
                            serde_json::json!({
                                "reason": reason,
                                "exe": platform::process_executable_name(source_hwnd),
                            }),
                        );
                    } else {
                        let _ = tx_k.send(TriggerEvent::DoubleCtrl { source_hwnd });
                        wake_k();
                    }
                }
            }
        });
    }

    // 3. Event-driven passive mouse-selection watcher (0% CPU when idle).
    {
        let shared_m = shared.clone();
        let badge_vis_m = badge_visible.clone();
        let suspended_m = suspended.clone();
        let tx_m = ev_tx;
        let wake_m = wake;
        std::thread::spawn(move || {
            let mut down_state: Option<MouseDownState> = None;
            let mut last_click_up: Option<(Instant, (i32, i32), isize)> = None;
            let mut was_paused = false;

            while let Ok(ev) = mouse_rx.recv() {
                if suspended_m.load(Ordering::Relaxed) {
                    down_state = None;
                    continue;
                }
                let cfg = shared_m.lock().ok().map(|g| g.clone()).unwrap_or_default();
                if cfg.paused && !was_paused {
                    down_state = None;
                    last_click_up = None;
                }
                was_paused = cfg.paused;
                let visible = badge_vis_m.load(Ordering::Relaxed);
                let capture = (cfg.selection_badge || cfg.follow_selection) && !cfg.paused;
                if !capture && !visible {
                    down_state = None;
                    continue;
                }

                match ev {
                    MouseEvent::Reset => {
                        down_state = None;
                        last_click_up = None;
                    }
                    MouseEvent::RightDown { pos } => {
                        down_state = None;
                        if visible {
                            let (cx, cy) = pos;
                            let on_badge = platform::window_rect(platform::main_window())
                                .is_some_and(|(l, t, r, b)| {
                                    cx >= l && cx <= r && cy >= t && cy <= b
                                });
                            if !on_badge {
                                let _ = tx_m.send(TriggerEvent::DismissBadge);
                                wake_m();
                            }
                        }
                    }
                    MouseEvent::LeftDown {
                        at,
                        pos,
                        injected,
                        source_hwnd,
                    } => {
                        let cursor_pos = pos;
                        if visible {
                            let on_badge = platform::window_rect(platform::main_window())
                                .is_some_and(|(l, t, r, b)| {
                                    cursor_pos.0 >= l
                                        && cursor_pos.0 <= r
                                        && cursor_pos.1 >= t
                                        && cursor_pos.1 <= b
                                });
                            if !on_badge {
                                let _ = tx_m.send(TriggerEvent::DismissBadge);
                                wake_m();
                            } else {
                                down_state = None;
                                continue;
                            }
                        }
                        if capture && !injected {
                            let ibeam = platform::is_cursor_ibeam();
                            let point_hwnd =
                                platform::window_root_at_point(cursor_pos.0, cursor_pos.1);
                            down_state = Some(MouseDownState {
                                at,
                                pos: cursor_pos,
                                ibeam,
                                source_hwnd,
                                point_hwnd,
                            });
                        } else {
                            down_state = None;
                        }
                    }
                    MouseEvent::LeftUp {
                        at,
                        pos,
                        injected,
                        source_hwnd,
                    } => {
                        let Some(down) = down_state.take() else {
                            continue;
                        };
                        if !capture
                            || injected
                            || !drag_down_matches_source(
                                down.source_hwnd,
                                down.point_hwnd,
                                source_hwnd,
                            )
                        {
                            continue;
                        }
                        let up_pos = pos;
                        let scale = screen::monitor_at_point(up_pos.0, up_pos.1)
                            .map_or(1.0, |m| m.scale.max(1.0));
                        let dx = (up_pos.0 - down.pos.0) as f32;
                        let dy = (up_pos.1 - down.pos.1) as f32;
                        let dist = (dx * dx + dy * dy).sqrt();
                        let min_drag_px = 8.0 * scale;
                        let click_tol_px = (6.0 * scale).round() as i32;
                        let dragged = dist >= min_drag_px
                            && at.saturating_duration_since(down.at) >= Duration::from_millis(45);
                        let double_clicked = last_click_up.is_some_and(|(t, p, hwnd)| {
                            at.saturating_duration_since(t) <= Duration::from_millis(450)
                                && (up_pos.0 - p.0).abs() <= click_tol_px
                                && (up_pos.1 - p.1).abs() <= click_tol_px
                                && hwnd == source_hwnd
                        });
                        if dist < 6.0 * scale {
                            last_click_up = Some((at, up_pos, source_hwnd));
                        } else {
                            last_click_up = None;
                        }
                        if !dragged && !double_clicked {
                            continue;
                        }

                        let up_ibeam = platform::is_cursor_ibeam();
                        // Give the target control a moment to commit its selection range.
                        std::thread::sleep(Duration::from_millis(55));
                        let fg = platform::foreground_window();
                        if fg != source_hwnd {
                            continue;
                        }
                        if let Some(reason) = window_block_reason(&cfg, fg) {
                            diagnostics::info(
                                diagnostics::Category::Trigger,
                                "badge_blocked",
                                serde_json::json!({
                                    "reason": reason,
                                    "exe": platform::process_executable_name(fg),
                                    "dragged": dragged,
                                    "double_clicked": double_clicked,
                                }),
                            );
                            continue;
                        }
                        let uia_text =
                            selection::capture_via_uia_at_point(fg, up_pos).and_then(|text| {
                                let trimmed = text.trim();
                                (!trimmed.is_empty() && trimmed.chars().count() <= 4_000)
                                    .then(|| trimmed.to_owned())
                            });
                        if let Some(text) = uia_text.as_deref() {
                            diagnostics::info(
                                diagnostics::Category::Trigger,
                                "badge_uia_ready",
                                serde_json::json!({
                                    "exe": platform::process_executable_name(fg),
                                    "dragged": dragged,
                                    "double_clicked": double_clicked,
                                    "text": diagnostics::text_summary(text),
                                }),
                            );
                            if cfg.follow_selection
                                && platform::window_integrity_relation(fg)
                                    != platform::IntegrityRelation::ElevatedTarget
                            {
                                let _ = tx_m.send(TriggerEvent::FollowSelection {
                                    text: text.to_owned(),
                                    source_hwnd: fg,
                                });
                                wake_m();
                            } else if !cfg.follow_selection && cfg.selection_badge {
                                let _ = tx_m.send(TriggerEvent::HoverSelection {
                                    text: Some(text.to_owned()),
                                    cursor_phys: up_pos,
                                    source_hwnd: fg,
                                });
                                wake_m();
                            }
                            continue;
                        }
                        let integrity = platform::window_integrity_relation(fg);
                        let beamed = down.ibeam || up_ibeam;
                        if follow_capture_allowed(&cfg, None, beamed, integrity) {
                            let _ =
                                tx_m.send(TriggerEvent::FollowSelectionCapture { source_hwnd: fg });
                            wake_m();
                        } else if deferred_badge_allowed(&cfg, beamed, integrity) {
                            diagnostics::info(
                                diagnostics::Category::Trigger,
                                "badge_ibeam_fallback",
                                serde_json::json!({
                                    "exe": platform::process_executable_name(fg),
                                    "class": platform::window_class_name(fg),
                                    "dragged": dragged,
                                    "double_clicked": double_clicked,
                                }),
                            );
                            let _ = tx_m.send(TriggerEvent::HoverSelection {
                                text: None,
                                cursor_phys: up_pos,
                                source_hwnd: fg,
                            });
                            wake_m();
                        } else {
                            diagnostics::info(
                                diagnostics::Category::Trigger,
                                "badge_no_selection",
                                serde_json::json!({
                                    "exe": platform::process_executable_name(fg),
                                    "class": platform::window_class_name(fg),
                                    "integrity": integrity.as_str(),
                                    "down_ibeam": down.ibeam,
                                    "up_ibeam": up_ibeam,
                                    "ibeam_fallback_enabled": cfg.selection_badge_ibeam,
                                }),
                            );
                        }
                    }
                }
            }
        });
    }

    (
        TriggerHandle {
            shared,
            badge_visible,
            suspended,
            key_tx: key_tx.clone(),
            mouse_tx: mouse_tx.clone(),
        },
        ev_rx,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_drag_accepts_target_point_after_glosyn_had_focus() {
        assert!(drag_down_matches_source(10, 20, 20));
        assert!(drag_down_matches_source(20, 30, 20));
        assert!(!drag_down_matches_source(10, 30, 20));
    }

    #[test]
    fn follow_capture_uses_safe_ibeam_fallback_without_showing_badges() {
        let cfg = TriggerConfig {
            follow_selection: true,
            selection_badge_ibeam: true,
            ..Default::default()
        };
        assert!(follow_capture_allowed(
            &cfg,
            None,
            true,
            platform::IntegrityRelation::Accessible
        ));
        assert!(!follow_capture_allowed(
            &cfg,
            Some("text"),
            true,
            platform::IntegrityRelation::Accessible
        ));
        assert!(!deferred_badge_allowed(
            &cfg,
            true,
            platform::IntegrityRelation::Accessible
        ));
        assert!(!follow_capture_allowed(
            &cfg,
            None,
            true,
            platform::IntegrityRelation::ElevatedTarget
        ));
    }

    #[test]
    fn paused_config_keeps_hooks_off_until_badge_is_visible() {
        let cfg = TriggerConfig {
            double_ctrl: true,
            selection_badge: true,
            selection_badge_ibeam: true,
            follow_selection: false,
            fullscreen_dnd: false,
            excluded_apps: String::new(),
            paused: false,
        };
        assert!(hooks_needed(&cfg, false));
        assert!(hooks_needed(&cfg, true));

        let paused = TriggerConfig {
            paused: true,
            ..cfg.clone()
        };
        assert!(!hooks_needed(&paused, false));
        assert!(hooks_needed(&paused, true));

        let idle = TriggerConfig::default();
        assert!(!hooks_needed(&idle, false));
        let idle_with_badge = TriggerConfig {
            paused: true,
            ..idle
        };
        assert!(hooks_needed(&idle_with_badge, true));
    }

    #[test]
    fn low_level_hook_demand_tracks_config_and_badge_transitions() {
        let enabled = TriggerConfig {
            double_ctrl: true,
            ..TriggerConfig::default()
        };
        assert!(hooks_needed(&enabled, false));

        let paused = TriggerConfig {
            paused: true,
            ..enabled.clone()
        };
        assert!(!hooks_needed(&paused, false));
        assert!(hooks_needed(&paused, true));
        assert!(!hooks_needed(&paused, false));
    }

    #[test]
    fn double_ctrl_fires_only_on_two_clean_short_taps() {
        let mut d = DoubleCtrlDetector::default();
        let t0 = Instant::now();
        assert!(!d.on_key(VK_LCONTROL, true, t0));
        assert!(!d.on_key(VK_LCONTROL, false, t0 + Duration::from_millis(60)));
        assert!(!d.on_key(VK_LCONTROL, true, t0 + Duration::from_millis(180)));
        assert!(d.on_key(VK_LCONTROL, false, t0 + Duration::from_millis(230)));
        // Third tap immediately after must start a fresh pair, not fire again.
        assert!(!d.on_key(VK_LCONTROL, true, t0 + Duration::from_millis(300)));
        assert!(!d.on_key(VK_LCONTROL, false, t0 + Duration::from_millis(350)));
    }

    #[test]
    fn double_ctrl_requires_one_source_window_for_the_entire_gesture() {
        let mut d = DoubleCtrlDetector::default();
        let t = Instant::now();
        let events = [
            (true, 0, 10),
            (false, 50, 10),
            (true, 120, 10),
            (false, 170, 20),
        ];
        for (down, ms, hwnd) in events {
            assert!(!d.on_key_in_window(VK_LCONTROL, down, t + Duration::from_millis(ms), hwnd));
        }
        // A complete gesture in the new window works, using event timestamps
        // rather than the time at which a delayed worker consumes the events.
        for (down, ms) in [(true, 600), (false, 650), (true, 720)] {
            assert!(!d.on_key_in_window(VK_LCONTROL, down, t + Duration::from_millis(ms), 20));
        }
        assert!(d.on_key_in_window(VK_LCONTROL, false, t + Duration::from_millis(770), 20));
    }

    #[test]
    fn double_ctrl_ignores_ctrl_c_and_long_holds() {
        let mut d = DoubleCtrlDetector::default();
        let t0 = Instant::now();
        // Ctrl+C followed by Ctrl tap must NOT trigger.
        assert!(!d.on_key(VK_LCONTROL, true, t0));
        assert!(!d.on_key(0x43, true, t0 + Duration::from_millis(20)));
        assert!(!d.on_key(0x43, false, t0 + Duration::from_millis(40)));
        assert!(!d.on_key(VK_LCONTROL, false, t0 + Duration::from_millis(60)));
        assert!(!d.on_key(VK_LCONTROL, true, t0 + Duration::from_millis(140)));
        assert!(!d.on_key(VK_LCONTROL, false, t0 + Duration::from_millis(190)));

        // Long Ctrl hold followed by quick tap must NOT trigger.
        d.reset();
        assert!(!d.on_key(VK_RCONTROL, true, t0));
        assert!(!d.on_key(VK_RCONTROL, false, t0 + Duration::from_millis(400)));
        assert!(!d.on_key(VK_RCONTROL, true, t0 + Duration::from_millis(480)));
        assert!(!d.on_key(VK_RCONTROL, false, t0 + Duration::from_millis(520)));

        // Releasing Ctrl while mouse is held must clear `ctrl_down` so the next
        // clean double-tap still fires on the first try.
        d.reset();
        assert!(!d.on_key(VK_LCONTROL, true, t0));
        d.on_pointer_click();
        assert!(!d.on_key(VK_LCONTROL, false, t0 + Duration::from_millis(50)));
        let t1 = t0 + Duration::from_millis(600);
        assert!(!d.on_key(VK_LCONTROL, true, t1));
        assert!(!d.on_key(VK_LCONTROL, false, t1 + Duration::from_millis(50)));
        assert!(!d.on_key(VK_LCONTROL, true, t1 + Duration::from_millis(140)));
        assert!(d.on_key(VK_LCONTROL, false, t1 + Duration::from_millis(190)));
    }

    #[test]
    fn double_ctrl_never_fires_while_another_modifier_is_held() {
        let mut detector = DoubleCtrlDetector::default();
        let start = Instant::now();
        assert!(!detector.on_key(0x10, true, start));
        assert!(!detector.on_key(VK_LCONTROL, true, start + Duration::from_millis(10)));
        assert!(!detector.on_key(VK_LCONTROL, false, start + Duration::from_millis(30)));
        assert!(!detector.on_key(VK_LCONTROL, true, start + Duration::from_millis(80)));
        assert!(!detector.on_key(VK_LCONTROL, false, start + Duration::from_millis(100)));
        assert!(!detector.on_key(0x10, false, start + Duration::from_millis(120)));
        assert!(!detector.on_key(VK_LCONTROL, true, start + Duration::from_millis(160)));
        assert!(!detector.on_key(VK_LCONTROL, false, start + Duration::from_millis(180)));
        assert!(!detector.on_key(VK_LCONTROL, true, start + Duration::from_millis(220)));
        assert!(detector.on_key(VK_LCONTROL, false, start + Duration::from_millis(240)));
    }

    #[test]
    fn matches_excluded_process_names_flexibly() {
        let list = "Code.exe, WindowsTerminal; game_client\ndevenv.exe";
        assert!(is_app_excluded("code.exe", list));
        assert!(is_app_excluded("Windowsterminal.EXE", list));
        assert!(is_app_excluded("game_client.exe", list));
        assert!(is_app_excluded("devenv", list));
        assert!(is_app_excluded(
            "code.exe",
            "chrome，code；editor、terminal"
        ));
        assert!(!is_app_excluded("notepad.exe", list));
    }

    #[test]
    fn follow_selection_keeps_mouse_hooks_enabled_without_badges() {
        let config = TriggerConfig {
            follow_selection: true,
            ..TriggerConfig::default()
        };
        assert!(hooks_needed(&config, false));
        assert!(!hooks_needed(
            &TriggerConfig {
                paused: true,
                ..config
            },
            false
        ));
    }
}
