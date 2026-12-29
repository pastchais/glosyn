//! Non-invasive selected-text capture.
//!
//! Capture checks native edit controls first, then Windows UI Automation when
//! the executable's recent probes warrant it. Explicit captures can fall back
//! to simulating Ctrl+C and restoring the previous clipboard contents verbatim.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    ERROR_SUCCESS, GetLastError, GlobalFree, HANDLE, HGLOBAL, HWND, POINT, RPC_E_CHANGED_MODE,
    S_OK, SetLastError,
};
use windows::Win32::Graphics::Gdi::{DeleteObject, HGDIOBJ};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData,
    GetClipboardFormatNameW, GetClipboardOwner, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTextPattern,
    IUIAutomationTextPattern2, IUIAutomationTextRangeArray, UIA_TextPattern2Id, UIA_TextPatternId,
    UIA_ValuePatternId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    MAPVK_VK_TO_VSC, MapVirtualKeyW, SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{CopyImage, IMAGE_BITMAP, IMAGE_FLAGS, IsWindow};
#[cfg(test)]
use windows::core::w;

use crate::diagnostics;

mod ia2;
pub(crate) mod replacement;

const VK_CONTROL: u16 = 0x11;
const VK_C: u16 = 0x43;
const CF_BITMAP: u32 = 2;
const UIA_MAX_ANCESTORS: usize = 48;
const UIA_TIMEOUT: Duration = Duration::from_millis(350);
const PASSIVE_UIA_TIMEOUT: Duration = Duration::from_millis(120);
const STRATEGY_TTL: Duration = Duration::from_secs(10 * 60);
const STRATEGY_CAPACITY: usize = 128;

// Copy completion is asynchronous. After the text deadline, keep the capture
// serialized for a bounded grace period to restore late copies without translating.
const COPY_TIMEOUT: Duration = Duration::from_millis(1200);
const COPY_SETTLE_TIMEOUT: Duration = Duration::from_millis(1200);
const ELEVATED_COPY_ABORT_AFTER: Duration = Duration::from_millis(450);

fn elevated_capture_message() -> &'static str {
    "目标窗口以管理员身份运行，系统拦截了自动取词，请手动复制或以管理员身份运行 Glosyn，也可使用截图翻译快捷键。"
}

#[derive(Clone, Default)]
pub struct CaptureCancellation(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl CaptureCancellation {
    pub fn cancel(&self) {
        self.0.store(true, std::sync::atomic::Ordering::Release);
    }

    fn is_cancelled(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Acquire)
    }
}

#[derive(Default)]
struct UiaGate {
    busy: std::sync::atomic::AtomicBool,
}

#[derive(Debug, PartialEq, Eq)]
enum UiaQueryError {
    Unavailable,
    TimedOut,
}

#[derive(Clone, Default)]
struct SelectionGuard {
    protected: std::sync::Arc<std::sync::atomic::AtomicBool>,
    unverified: std::sync::Arc<std::sync::atomic::AtomicBool>,
    guarded: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl SelectionGuard {
    fn mark_protected(&self) {
        self.protected
            .store(true, std::sync::atomic::Ordering::Release);
    }

    fn mark_unverified(&self) {
        self.unverified
            .store(true, std::sync::atomic::Ordering::Release);
    }

    fn mark_guarded(&self) {
        self.guarded
            .store(true, std::sync::atomic::Ordering::Release);
    }

    fn is_protected(&self) -> bool {
        self.protected.load(std::sync::atomic::Ordering::Acquire)
    }

    fn is_unverified(&self) -> bool {
        self.unverified.load(std::sync::atomic::Ordering::Acquire)
    }

    fn is_guarded(&self) -> bool {
        self.guarded.load(std::sync::atomic::Ordering::Acquire)
    }

    fn is_blocked(&self) -> bool {
        self.is_protected() || self.is_unverified()
    }
}

fn needs_password_guard(
    passive: bool,
    has_text: bool,
    probe_ran: bool,
    clipboard_blocked: bool,
) -> bool {
    !passive && !has_text && !probe_ran && !clipboard_blocked
}

impl UiaGate {
    fn query<T: Send + 'static>(
        self: &std::sync::Arc<Self>,
        cancelled: &CaptureCancellation,
        timeout: Duration,
        query: impl FnOnce() -> Option<T> + Send + 'static,
    ) -> Option<T> {
        self.query_until(cancelled, Instant::now() + timeout, query)
            .ok()
            .flatten()
    }

    fn query_until<T: Send + 'static>(
        self: &std::sync::Arc<Self>,
        cancelled: &CaptureCancellation,
        deadline: Instant,
        query: impl FnOnce() -> Option<T> + Send + 'static,
    ) -> Result<Option<T>, UiaQueryError> {
        use std::sync::atomic::Ordering;
        if cancelled.is_cancelled()
            || self
                .busy
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
        {
            return Err(UiaQueryError::Unavailable);
        }
        let permit = UiaPermit(self.clone());
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        thread::Builder::new()
            .name("selection-uia".into())
            .spawn(move || {
                let result = query();
                drop(permit);
                let _ = tx.send(result);
            })
            .map_err(|_| UiaQueryError::Unavailable)?;
        loop {
            if cancelled.is_cancelled() {
                return Err(UiaQueryError::Unavailable);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(UiaQueryError::TimedOut);
            }
            match rx.recv_timeout(remaining.min(Duration::from_millis(10))) {
                Ok(_) if cancelled.is_cancelled() => return Err(UiaQueryError::Unavailable),
                Ok(_) if Instant::now() >= deadline => return Err(UiaQueryError::TimedOut),
                Ok(result) => return Ok(result),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => (),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(UiaQueryError::Unavailable);
                }
            }
        }
    }
}

// A timed-out COM call keeps its single permit until it returns. Further queries
// use clipboard fallback instead of accumulating abandoned provider threads.
struct UiaPermit(std::sync::Arc<UiaGate>);

impl Drop for UiaPermit {
    fn drop(&mut self) {
        self.0
            .busy
            .store(false, std::sync::atomic::Ordering::Release);
    }
}

fn uia_gate() -> &'static std::sync::Arc<UiaGate> {
    static GATE: std::sync::OnceLock<std::sync::Arc<UiaGate>> = std::sync::OnceLock::new();
    GATE.get_or_init(Default::default)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaptureStrategy {
    NativeEdit,
    Uia { missed_once: bool },
    ClipboardFallback { blocked: bool },
}

struct StrategyEntry {
    exe: String,
    observed_at: Instant,
    strategy: CaptureStrategy,
}

#[derive(Default)]
struct CaptureStrategies {
    entries: Mutex<VecDeque<StrategyEntry>>,
}

impl CaptureStrategies {
    fn clipboard_blocked(&self, exe: &str, now: Instant) -> bool {
        let mut entries = self.entries.lock().expect("selection strategy cache");
        matches!(
            Self::lookup_locked(&mut entries, &normalized_executable_name(exe), now),
            Some(CaptureStrategy::ClipboardFallback { blocked: true })
        )
    }

    #[cfg(test)]
    fn lookup(&self, exe: &str, now: Instant) -> Option<CaptureStrategy> {
        let mut entries = self.entries.lock().expect("selection strategy cache");
        Self::lookup_locked(&mut entries, exe, now)
    }

    fn lookup_or_seed(&self, exe: &str, now: Instant) -> Option<CaptureStrategy> {
        let mut entries = self.entries.lock().expect("selection strategy cache");
        if entries.iter().any(|entry| entry.exe == exe) {
            return Self::lookup_locked(&mut entries, exe, now);
        }
        if !known_clipboard_process(exe) {
            return None;
        }
        if entries.len() == STRATEGY_CAPACITY {
            entries.pop_front();
        }
        entries.push_back(StrategyEntry {
            exe: exe.to_owned(),
            observed_at: now,
            strategy: CaptureStrategy::ClipboardFallback { blocked: false },
        });
        Some(CaptureStrategy::ClipboardFallback { blocked: false })
    }

    fn lookup_locked(
        entries: &mut VecDeque<StrategyEntry>,
        exe: &str,
        now: Instant,
    ) -> Option<CaptureStrategy> {
        let index = entries.iter().rposition(|entry| entry.exe == exe)?;
        let entry = entries.remove(index)?;
        let strategy = if now.duration_since(entry.observed_at) < STRATEGY_TTL {
            entry.strategy
        } else if matches!(entry.strategy, CaptureStrategy::ClipboardFallback { .. }) {
            CaptureStrategy::Uia { missed_once: true }
        } else {
            return None;
        };
        entries.push_back(entry);
        Some(strategy)
    }

    fn capture(
        &self,
        exe: Option<&str>,
        now: Instant,
        native: Option<String>,
        passive: bool,
        probe: impl FnOnce() -> Result<Option<String>, UiaQueryError>,
    ) -> Option<String> {
        if passive {
            return native.or_else(|| probe().ok().flatten());
        }
        let Some(exe) = exe.map(normalized_executable_name) else {
            return native.or_else(|| probe().ok().flatten());
        };
        let previous = self.lookup_or_seed(&exe, now);
        if matches!(previous, Some(CaptureStrategy::ClipboardFallback { .. })) {
            return native;
        }
        let missed_once = previous == Some(CaptureStrategy::Uia { missed_once: true });
        let (strategy, text) = if native.is_some() {
            if missed_once {
                return native;
            }
            (CaptureStrategy::NativeEdit, native)
        } else {
            match probe() {
                Ok(Some(text)) => (CaptureStrategy::Uia { missed_once: false }, Some(text)),
                Ok(None) if !missed_once => (CaptureStrategy::Uia { missed_once: true }, None),
                Ok(None) => (CaptureStrategy::ClipboardFallback { blocked: false }, None),
                Err(UiaQueryError::TimedOut) => {
                    (CaptureStrategy::ClipboardFallback { blocked: true }, None)
                }
                Err(UiaQueryError::Unavailable) => return None,
            }
        };
        let mut entries = self.entries.lock().expect("selection strategy cache");
        if let Some(index) = entries.iter().rposition(|entry| entry.exe == exe) {
            if entries[index].observed_at > now {
                return text;
            }
            entries.remove(index);
        } else if entries.len() == STRATEGY_CAPACITY {
            entries.pop_front();
        }
        entries.push_back(StrategyEntry {
            exe,
            observed_at: now,
            strategy,
        });
        text
    }
}

fn known_clipboard_process(executable: &str) -> bool {
    matches!(
        normalized_executable_name(executable).as_str(),
        "chrome.exe"
            | "msedge.exe"
            | "code.exe"
            | "wechat.exe"
            | "weixin.exe"
            | "feishu.exe"
            | "lark.exe"
            | "slack.exe"
            | "discord.exe"
            | "firefox.exe"
    )
}

fn simulated_copy_allowed(window_class: Option<&str>, control_class: Option<&str>) -> bool {
    ![window_class, control_class]
        .into_iter()
        .flatten()
        .any(|class| {
            matches!(
                class,
                "ConsoleWindowClass" | "mintty" | "CASCADIA_HOSTING_WINDOW_CLASS"
            )
        })
}

fn normalized_executable_name(executable: &str) -> String {
    executable
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(executable)
        .to_ascii_lowercase()
}

fn bounded_uia_query(
    target: isize,
    exe: Option<&str>,
    cursor: Option<(i32, i32)>,
    cancelled: &CaptureCancellation,
) -> Option<String> {
    bounded_selection_query(target, exe, cursor, cancelled, false)
        .ok()
        .flatten()
}

fn bounded_selection_query(
    target: isize,
    exe: Option<&str>,
    cursor: Option<(i32, i32)>,
    cancelled: &CaptureCancellation,
    passive: bool,
) -> Result<Option<String>, CaptureError> {
    if cancelled.is_cancelled()
        || target == 0
        || target != crate::platform::foreground_window()
        || crate::platform::window_process_id(target) == std::process::id()
    {
        return Ok(None);
    }
    let native = try_capture_via_native_edit(target);
    let current = || !cancelled.is_cancelled() && target == crate::platform::foreground_window();
    if !current() {
        return Ok(None);
    }
    let focus_pid = focused_control(target)
        .map(crate::platform::window_process_id)
        .unwrap_or_default();
    static STRATEGIES: std::sync::LazyLock<CaptureStrategies> =
        std::sync::LazyLock::new(CaptureStrategies::default);
    let guard = SelectionGuard::default();
    let worker_guard = guard.clone();
    let uia_failed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let worker_uia_failed = uia_failed.clone();
    let probe_ran = std::cell::Cell::new(false);
    let text = STRATEGIES.capture(exe, Instant::now(), native, passive, || {
        probe_ran.set(true);
        let token = cancelled.clone();
        let deadline = Instant::now()
            + if passive {
                PASSIVE_UIA_TIMEOUT
            } else {
                UIA_TIMEOUT
            };
        let result = uia_gate().query_until(cancelled, deadline, move || {
            try_capture_via_uia(
                target,
                cursor,
                focus_pid,
                &token,
                &worker_guard,
                deadline,
                false,
            )
        });
        if result.is_err() {
            worker_uia_failed.store(true, std::sync::atomic::Ordering::Release);
        }
        if current() {
            result
        } else {
            Err(UiaQueryError::Unavailable)
        }
    });
    if cancelled.is_cancelled() || !current() {
        return Ok(None);
    }
    let clipboard_blocked =
        text.is_none() && exe.is_some_and(|exe| STRATEGIES.clipboard_blocked(exe, Instant::now()));
    // Cached clipboard strategies skip the full probe, but must never bypass the
    // password guard before a simulated Ctrl+C.
    if needs_password_guard(passive, text.is_some(), probe_ran.get(), clipboard_blocked) {
        let deadline = Instant::now() + UIA_TIMEOUT;
        let token = cancelled.clone();
        let worker_guard = guard.clone();
        let result = uia_gate().query_until(cancelled, deadline, move || {
            try_capture_via_uia(
                target,
                cursor,
                focus_pid,
                &token,
                &worker_guard,
                deadline,
                true,
            )
        });
        if result.is_err() {
            uia_failed.store(true, std::sync::atomic::Ordering::Release);
        }
    }
    if cancelled.is_cancelled() || !current() {
        return Ok(None);
    }
    if guard.is_protected() {
        return Err(CaptureError::from("密码框不支持翻译。"));
    }
    if uia_failed.load(std::sync::atomic::Ordering::Acquire)
        || guard.is_blocked()
        || clipboard_blocked
        || (!passive && text.is_none() && !guard.is_guarded())
    {
        return Err(CaptureError::from(
            "无法确认目标输入状态，请手动复制后重试。",
        ));
    }
    Ok(text)
}

fn try_capture_via_native_edit(target: isize) -> Option<String> {
    let control = focused_control(target)?;
    let rich = replacement::native_edit_kind(control)?;
    replacement::read_native_selection(control, rich)
}

fn verified_uia_ancestors<T: Clone>(
    root: T,
    focused: T,
    mut is_root: impl FnMut(&T) -> bool,
    mut parent: impl FnMut(&T) -> Option<T>,
) -> Vec<T> {
    let mut candidates = Vec::new();
    let mut element = focused;
    for _ in 0..64 {
        if is_root(&element) {
            candidates.push(root);
            return candidates;
        }
        if candidates.len() < UIA_MAX_ANCESTORS {
            candidates.push(element.clone());
        }
        let Some(next) = parent(&element) else {
            break;
        };
        element = next;
    }
    Vec::new()
}

#[derive(Debug, PartialEq, Eq)]
pub struct CaptureResult {
    pub text: String,
    pub warning: Option<String>,
}

impl From<String> for CaptureResult {
    fn from(text: String) -> Self {
        Self {
            text,
            warning: None,
        }
    }
}

impl From<&str> for CaptureResult {
    fn from(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            warning: None,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum CaptureError {
    Failed(String),
    Cancelled,
    RecoveryRequired(String),
}

impl From<String> for CaptureError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

impl From<&str> for CaptureError {
    fn from(message: &str) -> Self {
        Self::Failed(message.to_owned())
    }
}

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init_mta() -> Option<Self> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Some(Self {
                should_uninit: true,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            Some(Self {
                should_uninit: false,
            })
        } else {
            None
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe { CoUninitialize() };
        }
    }
}

fn join_selection_ranges(parts: &[String]) -> Option<String> {
    let mut joined = String::new();
    for part in parts {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !joined.is_empty() {
            joined.push('\n');
        }
        joined.push_str(trimmed);
    }
    if joined.is_empty() {
        None
    } else {
        Some(joined)
    }
}

fn read_text_ranges(
    ranges: &IUIAutomationTextRangeArray,
    expired: &impl Fn() -> bool,
) -> Option<String> {
    let mut remaining = crate::translate::MAX_INPUT_RUNES + 16;
    let count = unsafe { ranges.Length().ok()? };
    if !(1..=256).contains(&count) || expired() {
        return None;
    }
    let mut parts = Vec::new();
    for idx in 0..count {
        if expired() {
            return None;
        }
        let range = unsafe { ranges.GetElement(idx).ok()? };
        let text = unsafe { range.GetText(remaining as i32).ok()? }.to_string();
        remaining = remaining.saturating_sub(text.chars().count() + 1);
        parts.push(text);
        if remaining == 0 {
            break;
        }
    }
    join_selection_ranges(&parts)
}

fn password_state_allows_text_reading(is_password: Option<bool>) -> bool {
    is_password == Some(false)
}

fn guard_element_password_state(elem: &IUIAutomationElement, guard: &SelectionGuard) -> bool {
    let is_password = unsafe { elem.CurrentIsPassword() }
        .ok()
        .map(|password| password.as_bool());
    if password_state_allows_text_reading(is_password) {
        guard.mark_guarded();
        return true;
    }
    if is_password == Some(true) {
        guard.mark_protected();
    } else {
        guard.mark_unverified();
    }
    false
}

fn selection_from_element(
    elem: &IUIAutomationElement,
    expired: &impl Fn() -> bool,
    guard: &SelectionGuard,
) -> Option<String> {
    if !guard_element_password_state(elem, guard) {
        return None;
    }
    if let Ok(pattern) =
        unsafe { elem.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) }
        && let Ok(ranges) = unsafe { pattern.GetSelection() }
        && let Some(text) = read_text_ranges(&ranges, expired)
    {
        return Some(text);
    }
    if expired() {
        return None;
    }
    if let Ok(pattern2) =
        unsafe { elem.GetCurrentPatternAs::<IUIAutomationTextPattern2>(UIA_TextPattern2Id) }
        && let Ok(ranges) = unsafe { pattern2.GetSelection() }
        && let Some(text) = read_text_ranges(&ranges, expired)
    {
        return Some(text);
    }
    None
}

fn try_capture_via_uia(
    target: isize,
    cursor: Option<(i32, i32)>,
    focus_pid: u32,
    cancelled: &CaptureCancellation,
    guard: &SelectionGuard,
    deadline: Instant,
    guard_only: bool,
) -> Option<String> {
    let expired = || cancelled.is_cancelled() || Instant::now() >= deadline;
    if target == 0
        || expired()
        || target != crate::platform::foreground_window()
        || crate::platform::window_process_id(target) == std::process::id()
    {
        return None;
    }
    let _com = ComGuard::init_mta()?;
    let uia: IUIAutomation =
        unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()? };
    if expired() {
        return None;
    }
    let root = unsafe { uia.ElementFromHandle(HWND(target as *mut _)).ok()? };
    let Ok(walker) = (unsafe { uia.RawViewWalker() }) else {
        guard.mark_unverified();
        return None;
    };
    let collect_ancestors = |seed: IUIAutomationElement| -> Vec<IUIAutomationElement> {
        verified_uia_ancestors(
            root.clone(),
            seed,
            |element| {
                !expired()
                    && unsafe { uia.CompareElements(element, &root) }
                        .is_ok_and(|same| same.as_bool())
            },
            |element| {
                if expired() {
                    None
                } else {
                    unsafe { walker.GetParentElement(element).ok() }
                }
            },
        )
    };

    let Ok(focused) = (unsafe { uia.GetFocusedElement() }) else {
        guard.mark_unverified();
        return None;
    };
    let candidates = collect_ancestors(focused);
    for element in &candidates {
        if expired() || guard.is_blocked() {
            return None;
        }
        if !uia_element_belongs_to_target(element, target, focus_pid, &expired) {
            continue;
        }
        if guard_only {
            if !guard_element_password_state(element, guard) {
                return None;
            }
        } else if let Some(text) = selection_from_element(element, &expired, guard) {
            return (!expired() && target == crate::platform::foreground_window()).then_some(text);
        }
    }
    if let Some((cx, cy)) = cursor
        && !expired()
        && let Ok(at_point) = unsafe { uia.ElementFromPoint(POINT { x: cx, y: cy }) }
    {
        let point_candidates = collect_ancestors(at_point);
        for element in &point_candidates {
            if expired() || guard.is_blocked() {
                return None;
            }
            if !uia_element_belongs_to_target(element, target, focus_pid, &expired) {
                continue;
            }
            if guard_only {
                if !guard_element_password_state(element, guard) {
                    return None;
                }
            } else if let Some(text) = selection_from_element(element, &expired, guard) {
                return (!expired() && target == crate::platform::foreground_window())
                    .then_some(text);
            }
        }
    }
    if guard.is_blocked() || !guard.is_guarded() {
        return None;
    }
    if !expired()
        && let Some(text) = ia2::capture(
            target,
            focus_pid,
            cancelled,
            deadline,
            guard.protected.as_ref(),
        )
    {
        return (!guard_only).then_some(text);
    }
    None
}

fn uia_element_belongs_to_target(
    element: &IUIAutomationElement,
    target: isize,
    focus_pid: u32,
    expired: &impl Fn() -> bool,
) -> bool {
    ia2::uia_element_belongs_to_target(element, target, focus_pid, expired)
}

/// Pure UIA/Win32 selection query used in integration tests: never
/// touches the clipboard and never sends synthetic keystrokes.
#[cfg(test)]
pub fn capture_via_uia_non_invasive(target: isize) -> Option<String> {
    let exe = crate::platform::process_executable_name(target);
    bounded_uia_query(
        target,
        exe.as_deref(),
        None,
        &CaptureCancellation::default(),
    )
}

/// Passive non-invasive selection query that also checks the UIA element under `cursor`.
pub fn capture_via_uia_at_point(target: isize, cursor: (i32, i32)) -> Option<String> {
    let exe = crate::platform::process_executable_name(target);
    bounded_selection_query(
        target,
        exe.as_deref(),
        Some(cursor),
        &CaptureCancellation::default(),
        true,
    )
    .ok()
    .flatten()
}

/// Collect privacy-safe UIA & clipboard format metadata for compatibility diagnostics.
pub(crate) fn probe_window_metadata(target: isize) -> serde_json::Value {
    let focused_hwnd = focused_control(target);
    let focused_class = focused_hwnd.and_then(crate::platform::window_class_name);
    let cursor = crate::screen::cursor_position();

    let uia_info = uia_gate().query(
        &CaptureCancellation::default(),
        Duration::from_millis(500),
        move || {
            let started = Instant::now();
            let guard = SelectionGuard::default();
            let _com = ComGuard::init_mta()?;
            let uia: IUIAutomation =
                unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()? };
            let root = unsafe { uia.ElementFromHandle(HWND(target as *mut _)).ok() };
            let focused = unsafe { uia.GetFocusedElement().ok() };
            let focused_type = focused
                .as_ref()
                .and_then(|e| unsafe { e.CurrentControlType().ok() })
                .map(|id| id.0);
            let mut ancestor_depth = 0usize;
            let mut text_pattern_depth = None;
            let mut value_pattern_depth = None;
            let mut has_selection = false;
            if let (Some(root), Some(focused), Ok(walker)) =
                (root.as_ref(), focused.as_ref(), unsafe { uia.RawViewWalker() })
            {
                let mut cur = focused.clone();
                for depth in 0..64 {
                    ancestor_depth = depth;
                    if text_pattern_depth.is_none()
                        && (unsafe {
                            cur.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
                        }
                        .is_ok()
                            || unsafe {
                                cur.GetCurrentPatternAs::<IUIAutomationTextPattern2>(
                                    UIA_TextPattern2Id,
                                )
                            }
                            .is_ok())
                    {
                        text_pattern_depth = Some(depth);
                        if selection_from_element(&cur, &|| false, &guard).is_some() {
                            has_selection = true;
                        }
                    }
                    if value_pattern_depth.is_none()
                        && unsafe {
                            cur.GetCurrentPatternAs::<windows::Win32::UI::Accessibility::IUIAutomationValuePattern>(UIA_ValuePatternId)
                        }
                        .is_ok()
                    {
                        value_pattern_depth = Some(depth);
                    }
                    if unsafe { uia.CompareElements(&cur, root) }
                        .is_ok_and(|same| same.as_bool())
                    {
                        break;
                    }
                    let Ok(next) = (unsafe { walker.GetParentElement(&cur) }) else {
                        break;
                    };
                    cur = next;
                }
            }
            if !has_selection
                && let Some((cx, cy)) = cursor
                && let Ok(elem) = unsafe { uia.ElementFromPoint(POINT { x: cx, y: cy }) }
                && selection_from_element(&elem, &|| false, &guard).is_some()
            {
                has_selection = true;
            }
            Some(serde_json::json!({
                "elapsed_ms": started.elapsed().as_millis() as u64,
                "focused_control_type": focused_type,
                "ancestor_depth": ancestor_depth,
                "text_pattern_depth": text_pattern_depth,
                "value_pattern_depth": value_pattern_depth,
                "uia_has_selection": has_selection,
            }))
        },
    );

    let clipboard_formats = enumerate_clipboard_format_names();
    let stamp = ClipboardStamp::current();
    serde_json::json!({
        "focused_control_hwnd": focused_hwnd.map(|h| format!("0x{h:x}")),
        "focused_control_class": focused_class,
        "uia": uia_info,
        "uia_has_selection": uia_info.as_ref().and_then(|v| v.get("uia_has_selection")).cloned(),
        "clipboard_sequence": stamp.sequence,
        "clipboard_owner_pid": stamp.owner_pid,
        "clipboard_owner_exe": crate::platform::process_name_for_pid(stamp.owner_pid),
        "clipboard_formats": clipboard_formats,
        "has_recovery_backup": has_backup(),
    })
}

struct SavedFormat {
    format: u32,
    handle: Option<HANDLE>,
}

// Each handle is a private, unlocked copy. Ownership moves to one thread at a time.
unsafe impl Send for SavedFormat {}

static RECOVERY: std::sync::RwLock<Option<std::sync::Mutex<Backup>>> = std::sync::RwLock::new(None);
static CLIPBOARD_CAPTURE: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn has_backup() -> bool {
    RECOVERY.try_read().map_or(true, |slot| slot.is_some())
}

pub fn discard_backup() {
    *RECOVERY.write().expect("clipboard recovery") = None;
}

pub fn recover_backup(owner: isize, expected: ClipboardStamp) -> Result<(), String> {
    let mut slot = RECOVERY.write().expect("clipboard recovery");
    let backup = slot
        .as_mut()
        .ok_or("没有待恢复的剪贴板备份")?
        .get_mut()
        .expect("exclusive clipboard backup");
    restore_clipboard(backup, expected, HWND(owner as *mut _))?;
    *slot = None;
    Ok(())
}

fn keep_backup(backup: Backup, reason: &str) -> String {
    *RECOVERY.write().expect("clipboard recovery") = Some(std::sync::Mutex::new(backup));
    format!("{reason} 划词前的剪贴板已备份，可在面板中恢复。")
}

fn finish_copy(backup: Backup, stamp: ClipboardStamp, owner: HWND) -> Result<(), CaptureError> {
    restore_clipboard(&backup, stamp, owner)
        .map_err(|err| CaptureError::RecoveryRequired(keep_backup(backup, &err)))
}

pub(crate) fn focused_control(target: isize) -> Option<isize> {
    use windows::Win32::UI::WindowsAndMessaging::{
        GA_ROOT, GUITHREADINFO, GetAncestor, GetGUIThreadInfo,
    };
    let mut info = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        if GetGUIThreadInfo(0, &mut info).is_ok()
            && !info.hwndFocus.is_invalid()
            && GetAncestor(info.hwndFocus, GA_ROOT).0 as isize == target
        {
            return Some(info.hwndFocus.0 as isize);
        }
    }
    None
}

pub(crate) struct Backup {
    formats: Vec<SavedFormat>,
    sequence: u32,
}

impl Drop for SavedFormat {
    fn drop(&mut self) {
        let Some(handle) = self.handle else { return };
        unsafe {
            if self.format == CF_BITMAP {
                let _ = DeleteObject(HGDIOBJ(handle.0));
            } else {
                let _ = GlobalFree(Some(HGLOBAL(handle.0)));
            }
        }
    }
}

fn duplicate_format(format: u32, data: Option<HANDLE>) -> Result<SavedFormat, String> {
    let Some(data) = data else {
        return Ok(SavedFormat {
            format,
            handle: None,
        });
    };
    unsafe {
        if matches!(format, 3 | 9 | 14 | 0x80..=0x8f | 0x200..=0x3ff) {
            return Err(format!(
                "剪贴板包含无法备份的格式（{format}），为避免丢失内容已取消本次划词。"
            ));
        }
        if format == CF_BITMAP {
            return CopyImage(data, IMAGE_BITMAP, 0, 0, IMAGE_FLAGS(0))
                .map(|handle| SavedFormat {
                    format,
                    handle: Some(handle),
                })
                .map_err(|err| format!("无法备份剪贴板图片：{err}"));
        }
        let global = HGLOBAL(data.0);
        let size = GlobalSize(global);
        // Metafiles can contain nested handles. A shallow copy would dangle.
        let copy = GlobalAlloc(GMEM_MOVEABLE, size.max(1))
            .map_err(|err| format!("无法备份剪贴板内存：{err}"))?;
        let saved = SavedFormat {
            format,
            handle: Some(HANDLE(copy.0)),
        };
        let ptr = if size > 0 {
            let ptr = GlobalLock(global);
            if ptr.is_null() {
                return Err(format!("无法读取剪贴板格式 {format}"));
            }
            Some(ptr)
        } else {
            None
        };
        let dst = GlobalLock(copy);
        if dst.is_null() {
            if ptr.is_some() {
                let _ = GlobalUnlock(global);
            }
            return Err(format!("无法备份剪贴板格式 {format}"));
        }
        if let Some(ptr) = ptr {
            std::ptr::copy_nonoverlapping(ptr.cast::<u8>(), dst.cast::<u8>(), size);
            let _ = GlobalUnlock(global);
        }
        let _ = GlobalUnlock(copy);
        Ok(saved)
    }
}

struct OpenClipboardGuard;
impl Drop for OpenClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

fn clipboard_format_name(format: u32) -> String {
    match format {
        1 => return "CF_TEXT".into(),
        2 => return "CF_BITMAP".into(),
        3 => return "CF_METAFILEPICT".into(),
        7 => return "CF_OEMTEXT".into(),
        8 => return "CF_DIB".into(),
        9 => return "CF_PALETTE".into(),
        13 => return "CF_UNICODETEXT".into(),
        14 => return "CF_ENHMETAFILE".into(),
        15 => return "CF_HDROP".into(),
        16 => return "CF_LOCALE".into(),
        17 => return "CF_DIBV5".into(),
        _ => {}
    }
    let mut buf = [0u16; 128];
    let len = unsafe { GetClipboardFormatNameW(format, &mut buf) };
    if len > 0 {
        format!(
            "{}({})",
            String::from_utf16_lossy(&buf[..len as usize]),
            format
        )
    } else {
        format!("fmt({format})")
    }
}

fn enumerate_clipboard_format_names() -> Vec<String> {
    unsafe {
        if OpenClipboard(None).is_err() {
            return Vec::new();
        }
        let _open = OpenClipboardGuard;
        let mut out = Vec::new();
        let mut format = 0;
        for _ in 0..64 {
            SetLastError(ERROR_SUCCESS);
            format = EnumClipboardFormats(format);
            if format == 0 {
                break;
            }
            out.push(clipboard_format_name(format));
        }
        out
    }
}

pub(crate) fn read_clipboard() -> std::result::Result<Backup, String> {
    unsafe {
        let open_deadline = Instant::now() + Duration::from_millis(200);
        while let Err(err) = OpenClipboard(None) {
            if Instant::now() >= open_deadline {
                return Err(format!("无法打开剪贴板：{err}"));
            }
            thread::sleep(Duration::from_millis(20));
        }
        let _open = OpenClipboardGuard;
        let mut formats = Vec::new();
        let mut format = 0;
        loop {
            SetLastError(ERROR_SUCCESS);
            format = EnumClipboardFormats(format);
            if format == 0 {
                let error = GetLastError();
                if error != ERROR_SUCCESS {
                    return Err(format!("枚举剪贴板格式失败：{error:?}"));
                }
                break;
            }
            formats.push(format);
        }
        let has_primary = formats.iter().any(|format| {
            matches!(*format, 1 | 7 | 8 | 13 | 17) || {
                let name = clipboard_format_name(*format).to_ascii_lowercase();
                name.contains("html") || name.contains("rtf")
            }
        });
        let mut backup = Backup {
            formats: Vec::new(),
            sequence: 0,
        };
        for format in formats {
            if has_primary && matches!(format, 3 | 14) {
                continue;
            }
            SetLastError(ERROR_SUCCESS);
            let data = match GetClipboardData(format) {
                Ok(handle) => Some(handle),
                // Metadata/marker formats (e.g. EnterpriseDataProtectionId, clipboard history
                // hints) may be published with a NULL handle and return S_OK.
                Err(err) if err.code() == S_OK => None,
                Err(err) => return Err(format!("无法备份剪贴板格式 {format}：{err}")),
            };
            backup.formats.push(duplicate_format(format, data)?);
        }
        backup.sequence = GetClipboardSequenceNumber();
        Ok(backup)
    }
}

pub(crate) fn write_clipboard_text(owner: isize, text: &str) -> Result<ClipboardStamp, String> {
    let mut units: Vec<u16> = text.encode_utf16().collect();
    units.push(0);
    let bytes = units
        .len()
        .checked_mul(2)
        .ok_or_else(|| "译文过长，无法写入剪贴板。".to_owned())?;
    unsafe {
        let open_deadline = Instant::now() + Duration::from_millis(200);
        let hwnd = HWND(owner as *mut _);
        if owner == 0 || !IsWindow(Some(hwnd)).as_bool() {
            return Err("无法创建剪贴板所有者窗口。".into());
        }
        let open = || OpenClipboard(Some(hwnd));
        while let Err(err) = open() {
            if Instant::now() >= open_deadline {
                return Err(format!("无法打开剪贴板：{err}"));
            }
            thread::sleep(Duration::from_millis(20));
        }
        let _open = OpenClipboardGuard;
        EmptyClipboard().map_err(|err| format!("无法清空剪贴板：{err}"))?;
        for name in [
            windows::core::w!("ExcludeClipboardContentFromMonitorProcessing"),
            windows::core::w!("CanIncludeInClipboardHistory"),
        ] {
            let format = RegisterClipboardFormatW(name);
            if format == 0 {
                return Err("无法配置剪贴板隐私标记。".into());
            }
            let marker = GlobalAlloc(GMEM_MOVEABLE, 4)
                .map_err(|err| format!("无法准备剪贴板隐私标记：{err}"))?;
            let ptr = GlobalLock(marker).cast::<u32>();
            if ptr.is_null() {
                let _ = GlobalFree(Some(HGLOBAL(marker.0)));
                return Err("无法锁定剪贴板隐私标记。".into());
            }
            *ptr = 0;
            let _ = GlobalUnlock(marker);
            if let Err(err) = SetClipboardData(format, Some(HANDLE(marker.0))) {
                let _ = GlobalFree(Some(HGLOBAL(marker.0)));
                return Err(format!("无法发布剪贴板隐私标记：{err}"));
            }
        }
        let copy = GlobalAlloc(GMEM_MOVEABLE, bytes)
            .map_err(|err| format!("无法准备剪贴板内存：{err}"))?;
        let dst = GlobalLock(copy);
        if dst.is_null() {
            let _ = GlobalFree(Some(HGLOBAL(copy.0)));
            return Err("无法锁定剪贴板内存。".into());
        }
        std::ptr::copy_nonoverlapping(units.as_ptr(), dst.cast(), units.len());
        let _ = GlobalUnlock(copy);
        if let Err(err) = SetClipboardData(13, Some(HANDLE(copy.0))) {
            let _ = GlobalFree(Some(HGLOBAL(copy.0)));
            return Err(format!("无法写入剪贴板文本：{err}"));
        }
        Ok(ClipboardStamp::current())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct ClipboardStamp {
    sequence: u32,
    owner_pid: u32,
}

impl ClipboardStamp {
    pub(crate) fn current() -> Self {
        let hwnd = unsafe { GetClipboardOwner() }
            .map(|h| h.0 as isize)
            .unwrap_or(0);
        Self {
            sequence: unsafe { GetClipboardSequenceNumber() },
            owner_pid: crate::platform::window_process_id(hwnd),
        }
    }

    fn belongs_to_capture(self, before: u32, target_pid: u32) -> bool {
        self.sequence != before && target_pid != 0 && self.owner_pid == target_pid
    }

    fn matches_capture_source(self, before: u32, target_pid: u32, focus_pid: u32) -> bool {
        self.belongs_to_capture(before, target_pid) || self.belongs_to_capture(before, focus_pid)
    }

    fn confirms_winc_copy(self, first: Self, original: &str, repeated: &str) -> bool {
        first.owner_pid == 0
            && self.owner_pid == 0
            && self.sequence != first.sequence
            && !original.trim().is_empty()
            && original == repeated
    }
}

pub(crate) fn restore_clipboard(
    backup: &Backup,
    captured: ClipboardStamp,
    own_window: HWND,
) -> std::result::Result<(), String> {
    restore_clipboard_inner(backup, Some(captured), own_window)
}

pub(crate) fn restore_clipboard_force(
    backup: &Backup,
    own_window: HWND,
) -> std::result::Result<(), String> {
    restore_clipboard_inner(backup, None, own_window)
}

fn restore_clipboard_inner(
    backup: &Backup,
    captured: Option<ClipboardStamp>,
    own_window: HWND,
) -> std::result::Result<(), String> {
    unsafe {
        let deadline = Instant::now() + Duration::from_secs(1);
        while let Err(err) = OpenClipboard(Some(own_window)) {
            if Instant::now() >= deadline {
                return Err(format!("剪贴板仍被占用，无法恢复原内容：{err}"));
            }
            thread::sleep(Duration::from_millis(20));
        }
        let _open = OpenClipboardGuard;
        let current = ClipboardStamp::current();
        if captured.is_some_and(|captured| current != captured) {
            diagnostics::warn(
                diagnostics::Category::Clipboard,
                "restore_stamp_changed",
                serde_json::json!({
                    "expected_seq": captured.map(|stamp| stamp.sequence),
                    "expected_owner_pid": captured.map(|stamp| stamp.owner_pid),
                    "current_seq": current.sequence,
                    "current_owner_pid": current.owner_pid,
                    "current_owner_exe": crate::platform::process_name_for_pid(current.owner_pid),
                }),
            );
            return Err("剪贴板在恢复前发生变化，已保留最新内容。".into());
        }
        let copies = backup
            .formats
            .iter()
            .map(|saved| duplicate_format(saved.format, saved.handle))
            .collect::<Result<Vec<_>, _>>()?;
        if let Err(err) = EmptyClipboard() {
            return Err(format!("无法清空剪贴板：{err}"));
        }
        let mut failure = None;
        for saved in copies {
            SetLastError(ERROR_SUCCESS);
            let is_empty_marker = saved.handle.is_none();
            match SetClipboardData(saved.format, saved.handle) {
                Ok(_) => std::mem::forget(saved), // Windows now owns this handle.
                // Publishing a format with a NULL handle returns NULL even on success.
                Err(err)
                    if is_empty_marker
                        && err.code() == S_OK
                        && IsClipboardFormatAvailable(saved.format).is_ok() =>
                {
                    continue;
                }
                Err(err) => failure = Some(format!("无法恢复剪贴板格式 {}：{err}", saved.format)),
            }
        }
        failure.map_or(Ok(()), Err)
    }
}

fn keys_held() -> bool {
    // Check only physical mouse buttons, modifiers, and standard keyboard keys that
    // could pollute a simulated `Ctrl+C` chord, ignoring lock toggles, IME virtual
    // states, and OEM/gamepad ghost keys that stay high on some drivers.
    const RELEVANT_VKS: &[i32] = &[
        0x01, 0x02, 0x04, // LBUTTON, RBUTTON, MBUTTON
        0x08, 0x09, 0x0D, // BACK, TAB, RETURN
        0x10, 0x11, 0x12, // SHIFT, CONTROL, MENU (Alt)
        0x1B, 0x20, // ESCAPE, SPACE
        0x5B, 0x5C, // LWIN, RWIN
        0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5, // L/R SHIFT, CTRL, ALT
    ];
    if RELEVANT_VKS
        .iter()
        .any(|&vk| unsafe { GetAsyncKeyState(vk) as u16 & 0x8000 != 0 })
    {
        return true;
    }
    // Standard alphanumeric (0x30..=0x5A), F1..F12 (0x70..=0x7B), and common punctuation (0xBA..=0xDF)
    (0x30..=0x5A)
        .chain(0x70..=0x7B)
        .chain(0xBA..=0xDF)
        .any(|vk| unsafe { GetAsyncKeyState(vk) as u16 & 0x8000 != 0 })
}

fn wait_for_input_release(timeout: Duration, cancelled: &CaptureCancellation) -> bool {
    let start = Instant::now();
    while keys_held() && start.elapsed() < timeout && !cancelled.is_cancelled() {
        thread::sleep(Duration::from_millis(10));
    }
    !keys_held()
}

pub(crate) fn send_ctrl_key(vk: u16) -> u32 {
    let keyboard = |key: u16, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(key),
                wScan: unsafe { MapVirtualKeyW(u32::from(key), MAPVK_VK_TO_VSC) as u16 },
                dwFlags: if up {
                    KEYBD_EVENT_FLAGS(0x0002)
                } else {
                    KEYBD_EVENT_FLAGS(0)
                },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let inputs = [
        keyboard(VK_CONTROL, false),
        keyboard(vk, false),
        keyboard(vk, true),
        keyboard(VK_CONTROL, true),
    ];
    let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    if (1..4).contains(&sent) {
        let release = if sent == 2 {
            &inputs[2..]
        } else {
            &inputs[3..]
        };
        unsafe {
            SendInput(release, std::mem::size_of::<INPUT>() as i32);
        }
    }
    sent
}

fn send_ctrl_c() -> u32 {
    send_ctrl_key(VK_C)
}

struct WincWindow {
    started_at: Option<Instant>,
}

impl WincWindow {
    const LIMIT: Duration = Duration::from_millis(450);

    fn observe(&mut self, sent_at: Instant, now: Instant) -> bool {
        let Some(started_at) = self.started_at else {
            if now.saturating_duration_since(sent_at) >= Self::LIMIT {
                return false;
            }
            self.started_at = Some(now);
            return true;
        };
        now.saturating_duration_since(started_at) < Self::LIMIT
    }
}

enum WincCopyStep {
    Wait,
    ReadText,
    Reject,
}

struct WincCopyProbe {
    stable: Option<(ClipboardStamp, Instant)>,
}

impl WincCopyProbe {
    const STABLE_FOR: Duration = Duration::from_millis(40);

    fn new() -> Self {
        Self { stable: None }
    }

    fn observe(
        &mut self,
        first: ClipboardStamp,
        stamp: ClipboardStamp,
        now: Instant,
    ) -> WincCopyStep {
        if stamp.sequence == first.sequence {
            return WincCopyStep::Wait;
        }
        if stamp.owner_pid != 0 {
            return WincCopyStep::Reject;
        }
        match self.stable {
            Some((previous, at)) if previous == stamp => {
                if now.saturating_duration_since(at) < Self::STABLE_FOR {
                    WincCopyStep::Wait
                } else {
                    WincCopyStep::ReadText
                }
            }
            _ => {
                self.stable = Some((stamp, now));
                WincCopyStep::Wait
            }
        }
    }
}

fn open_clipboard_stamp(deadline: Instant) -> Option<ClipboardStamp> {
    while Instant::now() < deadline {
        if unsafe { OpenClipboard(None) }.is_ok() {
            let _open = OpenClipboardGuard;
            return Some(ClipboardStamp::current());
        }
        thread::sleep(Duration::from_millis(10));
    }
    None
}

fn confirm_winc_copy(
    first: ClipboardStamp,
    text: &str,
    current: impl Fn() -> bool,
) -> Option<ClipboardStamp> {
    if !current()
        || open_clipboard_stamp(Instant::now() + Duration::from_millis(40)) != Some(first)
        || send_ctrl_c() != 4
    {
        return None;
    }
    let deadline = Instant::now() + Duration::from_millis(350);
    let mut probe = WincCopyProbe::new();
    while Instant::now() < deadline && current() {
        thread::sleep(Duration::from_millis(20));
        let stamp = open_clipboard_stamp(deadline)?;
        match probe.observe(first, stamp, Instant::now()) {
            WincCopyStep::Wait => continue,
            WincCopyStep::Reject => return None,
            WincCopyStep::ReadText => {}
        }
        let Ok(mut clipboard) = arboard::Clipboard::new() else {
            continue;
        };
        let Ok(repeated) = clipboard.get_text() else {
            continue;
        };
        drop(clipboard);
        if !stamp.confirms_winc_copy(first, text, &repeated) {
            continue;
        }
        if open_clipboard_stamp(deadline) == Some(stamp) && current() {
            return Some(stamp);
        }
    }
    None
}

pub(crate) fn capture_for_follow(
    target: isize,
    clipboard_owner: isize,
    cancelled: &CaptureCancellation,
) -> Result<CaptureResult, CaptureError> {
    let capture = capture_selected_text_detailed(target, clipboard_owner, cancelled)?;
    let CaptureResult { text, warning } = capture;
    if text.trim().is_empty() || text.trim().chars().count() > 4_000 {
        return Err(match warning {
            Some(warning) => CaptureError::RecoveryRequired(warning),
            None => CaptureError::from("选区已变化，请重新选择后再试。"),
        });
    }
    Ok(CaptureResult { text, warning })
}

pub fn capture_selected_text_detailed(
    target: isize,
    clipboard_owner: isize,
    cancelled: &CaptureCancellation,
) -> Result<CaptureResult, CaptureError> {
    let started = Instant::now();
    let target = if target == 0 {
        crate::platform::foreground_window()
    } else {
        target
    };
    let foreground_changed = || {
        let current = crate::platform::foreground_window();
        target != 0
            && current != 0
            && current != target
            && crate::platform::window_process_id(current) != std::process::id()
    };
    if cancelled.is_cancelled() || foreground_changed() {
        return Err(CaptureError::Cancelled);
    }
    let cursor = crate::screen::cursor_position();
    let target_exe = crate::platform::process_executable_name(target);
    let original_focus = focused_control(target);
    match bounded_selection_query(target, target_exe.as_deref(), cursor, cancelled, false) {
        Ok(Some(text)) => {
            return if cancelled.is_cancelled() || foreground_changed() {
                Err(CaptureError::Cancelled)
            } else {
                diagnostics::info(
                    diagnostics::Category::Selection,
                    "accessible_capture_ok",
                    serde_json::json!({
                        "exe": target_exe,
                        "elapsed_ms": started.elapsed().as_millis() as u64,
                        "text": diagnostics::text_summary(&text),
                    }),
                );
                Ok(CaptureResult {
                    text,
                    warning: None,
                })
            };
        }
        Err(error) => return Err(error),
        Ok(None) => {}
    }

    let target_pid = crate::platform::window_process_id(target);
    let target_class = crate::platform::window_class_name(target);
    let target_integrity = crate::platform::window_integrity_relation(target);
    let own_window = HWND(clipboard_owner as *mut _);
    if own_window.0.is_null() || target_pid == 0 || target_pid == std::process::id() {
        return Err("无法确认划词来源，请手动复制后重试。".into());
    }

    // A panel action may return focus from Glosyn, but must never steal it back
    // from a different application that appeared after the gesture.
    let mut refocused = false;
    if crate::platform::foreground_window() != target {
        if cancelled.is_cancelled() || foreground_changed() {
            return Err(CaptureError::Cancelled);
        }
        if !crate::platform::focus_window(target) {
            diagnostics::warn(
                diagnostics::Category::Selection,
                "focus_target_failed",
                serde_json::json!({
                    "exe": target_exe,
                    "class": target_class,
                    "integrity": target_integrity.as_str(),
                }),
            );
            if target_integrity == crate::platform::IntegrityRelation::ElevatedTarget {
                return Err(elevated_capture_message().into());
            }
            return Err("无法激活目标窗口，请手动复制后重试。".into());
        }
        thread::sleep(Duration::from_millis(80));
        refocused = true;
        match bounded_selection_query(target, target_exe.as_deref(), cursor, cancelled, false) {
            Ok(Some(text)) => {
                return if cancelled.is_cancelled() || foreground_changed() {
                    Err(CaptureError::Cancelled)
                } else {
                    Ok(CaptureResult {
                        text,
                        warning: None,
                    })
                };
            }
            Err(error) => return Err(error),
            Ok(None) => {}
        }
    }

    let focus_class = focused_control(target).and_then(crate::platform::window_class_name);
    if !simulated_copy_allowed(target_class.as_deref(), focus_class.as_deref()) {
        diagnostics::warn(
            diagnostics::Category::Clipboard,
            "simulated_copy_blocked_for_terminal",
            serde_json::json!({
                "exe": target_exe,
                "class": target_class,
                "control_class": focus_class,
            }),
        );
        return Err("终端不支持安全的模拟复制，请手动复制后重试。".into());
    }

    // All external UIA calls finish (or time out) before entering clipboard ownership.
    let _capture = CLIPBOARD_CAPTURE
        .try_lock()
        .map_err(|_| CaptureError::from("上一次划词尚未完成，请稍后重试。"))?;
    if has_backup() {
        diagnostics::warn(
            diagnostics::Category::Clipboard,
            "blocked_by_pending_backup",
            serde_json::json!({ "exe": target_exe }),
        );
        return Err(CaptureError::RecoveryRequired(
            "上次划词的剪贴板备份仍可恢复，请先选择保留哪份内容。".into(),
        ));
    }
    let released = wait_for_input_release(Duration::from_millis(900), cancelled);
    if cancelled.is_cancelled() || foreground_changed() {
        return Err(CaptureError::Cancelled);
    }
    if !released {
        diagnostics::warn(
            diagnostics::Category::Clipboard,
            "keys_still_held",
            serde_json::json!({ "exe": target_exe }),
        );
        return Err("快捷键或鼠标仍被按住，请松开后重试。".into());
    }
    if !refocused && crate::platform::foreground_window() != target {
        if !crate::platform::focus_window(target) {
            if target_integrity == crate::platform::IntegrityRelation::ElevatedTarget {
                return Err(elevated_capture_message().into());
            }
            return Err("无法激活目标窗口，请手动复制后重试。".into());
        }
        thread::sleep(Duration::from_millis(80));
    }

    let backup = read_clipboard()?;
    let before_sequence = backup.sequence;
    if cancelled.is_cancelled() || crate::platform::foreground_window() != target {
        return Err(CaptureError::Cancelled);
    }
    if unsafe { GetClipboardSequenceNumber() } != before_sequence {
        return Err("剪贴板已改变，请重新划词。".into());
    }
    let control = focused_control(target).ok_or(CaptureError::Cancelled)?;
    if original_focus.is_some_and(|original| original != control) {
        return Err(CaptureError::Cancelled);
    }
    if replacement::native_edit_kind(control).is_some() {
        replacement::verify_native_field(control)?;
    }
    let focus_pid = crate::platform::window_process_id(control);
    if focus_pid == 0
        || focus_pid == std::process::id()
        || crate::platform::window_process_id(target) != target_pid
        || crate::platform::foreground_window() != target
        || focused_control(target) != Some(control)
        || cancelled.is_cancelled()
        || unsafe { GetClipboardSequenceNumber() } != before_sequence
    {
        return Err(CaptureError::Cancelled);
    }
    let copy_epoch = crate::trigger::foreground_epoch();
    let sent = send_ctrl_c();
    diagnostics::info(
        diagnostics::Category::Clipboard,
        "ctrl_c_sent",
        serde_json::json!({
            "exe": target_exe,
            "class": target_class,
            "target_pid": target_pid,
            "focus_pid": focus_pid,
            "integrity": target_integrity.as_str(),
            "before_seq": before_sequence,
            "sent": sent,
        }),
    );
    if sent < 2 {
        if target_integrity == crate::platform::IntegrityRelation::ElevatedTarget {
            return Err(elevated_capture_message().into());
        }
        return Err("无法发送复制快捷键，请手动复制后重试。".into());
    }
    // Partial input can include C-down, so it needs the same cleanup as a full copy.
    let mut failure = (sent < 4).then(|| CaptureError::from("复制快捷键未完整发送。"));
    let sent_at = Instant::now();
    let deadline = sent_at + COPY_TIMEOUT;
    let settle_deadline = deadline + COPY_SETTLE_TIMEOUT;
    let mut clipboard: Option<arboard::Clipboard> = None;
    let mut last_stamp: Option<ClipboardStamp> = None;
    let mut last_stamp_at: Option<Instant> = None;
    let mut winc_window = WincWindow { started_at: None };
    let winc = target_exe
        .as_deref()
        .is_some_and(|exe| exe.eq_ignore_ascii_case("winc.exe"))
        && target_class.as_deref() == Some("Window Class")
        && target_integrity == crate::platform::IntegrityRelation::Accessible
        && control == target
        && original_focus == Some(control);
    let current_winc = || {
        !cancelled.is_cancelled()
            && !keys_held()
            && copy_epoch == crate::trigger::foreground_epoch()
            && crate::platform::foreground_window() == target
            && crate::platform::window_process_id(target) == target_pid
            && focused_control(target) == Some(control)
    };
    loop {
        thread::sleep(Duration::from_millis(20));
        if cancelled.is_cancelled() || crate::platform::foreground_window() != target {
            failure = Some(CaptureError::Cancelled);
        } else if failure.is_none() && Instant::now() >= deadline {
            failure = Some("未读取到选中文字，请确认当前窗口允许复制。".into());
        }
        // Observe only completed clipboard transactions. A producer can update
        // its sequence several times while publishing formats across steps.
        let stamp = match unsafe { OpenClipboard(None) } {
            Ok(()) => {
                let _open = OpenClipboardGuard;
                ClipboardStamp::current()
            }
            Err(_) if Instant::now() < settle_deadline + Duration::from_secs(1) => continue,
            Err(err) => {
                return Err(CaptureError::RecoveryRequired(keep_backup(
                    backup,
                    &format!("剪贴板仍被占用，无法确认复制是否完成：{err}"),
                )));
            }
        };
        if stamp.sequence == before_sequence {
            if target_integrity == crate::platform::IntegrityRelation::ElevatedTarget
                && sent_at.elapsed() >= ELEVATED_COPY_ABORT_AFTER
            {
                diagnostics::warn(
                    diagnostics::Category::Clipboard,
                    "uipi_copy_blocked",
                    serde_json::json!({
                        "exe": target_exe,
                        "class": target_class,
                        "elapsed_ms": sent_at.elapsed().as_millis() as u64,
                    }),
                );
                return Err(elevated_capture_message().into());
            }
            if Instant::now() < settle_deadline {
                continue;
            }
            diagnostics::warn(
                diagnostics::Category::Clipboard,
                "copy_timeout",
                serde_json::json!({
                    "exe": target_exe,
                    "class": target_class,
                    "integrity": target_integrity.as_str(),
                    "elapsed_ms": sent_at.elapsed().as_millis() as u64,
                }),
            );
            return Err(failure.unwrap_or_else(|| "未等到目标窗口完成复制。".into()));
        }
        let verify_winc = winc
            && stamp.owner_pid == 0
            && failure.is_none()
            && current_winc()
            && winc_window.observe(sent_at, Instant::now());
        if !verify_winc && !stamp.matches_capture_source(before_sequence, target_pid, focus_pid) {
            diagnostics::warn(
                diagnostics::Category::Clipboard,
                "clipboard_source_mismatch",
                serde_json::json!({
                    "exe": target_exe,
                    "target_pid": target_pid,
                    "focus_pid": focus_pid,
                    "owner_pid": stamp.owner_pid,
                    "owner_exe": crate::platform::process_name_for_pid(stamp.owner_pid),
                    "before_seq": before_sequence,
                    "current_seq": stamp.sequence,
                }),
            );
            return Err(CaptureError::RecoveryRequired(keep_backup(
                backup,
                "无法确认复制来源，已保留最新内容。",
            )));
        }
        if last_stamp != Some(stamp) {
            last_stamp = Some(stamp);
            last_stamp_at = Some(Instant::now());
        }
        if let Some(err) = failure {
            drop(clipboard);
            finish_copy(backup, stamp, own_window)?;
            return Err(err);
        }
        if clipboard.is_none() {
            clipboard = arboard::Clipboard::new().ok();
        }
        if let Some(cb) = clipboard.as_mut()
            && let Ok(text) = cb.get_text()
        {
            let trimmed = text.trim().to_owned();
            // Only restore the first completed transaction if it remains stable.
            let settled = last_stamp_at.is_some_and(|at| at.elapsed() >= Duration::from_millis(25))
                || Instant::now() >= deadline;
            if !trimmed.is_empty() && settled && ClipboardStamp::current() == stamp {
                drop(clipboard);
                let stamp = if verify_winc {
                    let Some(confirmed) = confirm_winc_copy(stamp, &text, current_winc) else {
                        return Err(CaptureError::RecoveryRequired(keep_backup(
                            backup,
                            "无法复核 WinC 选区，已保留最新剪贴板内容。",
                        )));
                    };
                    confirmed
                } else {
                    stamp
                };
                let restore_warning = match finish_copy(backup, stamp, own_window) {
                    Ok(()) => None,
                    Err(CaptureError::RecoveryRequired(msg)) => {
                        diagnostics::warn(
                            diagnostics::Category::Clipboard,
                            "restore_failed_after_capture",
                            serde_json::json!({
                                "exe": target_exe,
                                "reason": msg,
                            }),
                        );
                        Some(msg)
                    }
                    Err(err) => return Err(err),
                };
                return if cancelled.is_cancelled() || crate::platform::foreground_window() != target
                {
                    if let Some(warning) = restore_warning {
                        Err(CaptureError::RecoveryRequired(warning))
                    } else {
                        Err(CaptureError::Cancelled)
                    }
                } else {
                    diagnostics::info(
                        diagnostics::Category::Clipboard,
                        "clipboard_capture_ok",
                        serde_json::json!({
                            "exe": target_exe,
                            "elapsed_ms": started.elapsed().as_millis() as u64,
                            "owner_pid": stamp.owner_pid,
                            "seq_delta": stamp.sequence.wrapping_sub(before_sequence),
                            "restore_warning": restore_warning.is_some(),
                            "text": diagnostics::text_summary(&trimmed),
                        }),
                    );
                    Ok(CaptureResult {
                        text: trimmed,
                        warning: restore_warning,
                    })
                };
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn prepare_recovery_for_test() -> CaptureError {
    CaptureError::RecoveryRequired(keep_backup(
        read_clipboard().expect("back up the clipboard for the recovery UI test"),
        "无法确认复制来源，已保留最新内容。",
    ))
}

#[cfg(test)]
pub(crate) fn preserve_clipboard_for_test(target_pid: u32) -> impl Drop {
    struct Guard {
        backup: Backup,
        owner: HWND,
        target_pid: u32,
    }
    impl Drop for Guard {
        fn drop(&mut self) {
            let stamp = ClipboardStamp::current();
            if stamp.sequence != self.backup.sequence
                && (stamp.owner_pid == self.target_pid || stamp.owner_pid == std::process::id())
                && let Err(err) = restore_clipboard(&self.backup, stamp, self.owner)
            {
                eprintln!("test clipboard cleanup failed: {err}");
            }
            crate::platform::destroy_window(self.owner.0 as isize);
        }
    }
    Guard {
        backup: read_clipboard().expect("back up the desktop clipboard before testing"),
        owner: HWND(crate::platform::create_tray_popup_host() as *mut _),
        target_pid,
    }
}

#[cfg(test)]
pub(crate) fn verify_clipboard_copy(expected: String) -> impl FnOnce() {
    let backup = read_clipboard().expect("back up the desktop clipboard before the copy test");
    move || {
        let stamp = ClipboardStamp::current();
        let matches = arboard::Clipboard::new()
            .and_then(|mut c| c.get_text())
            .is_ok_and(|v| v == expected);
        if matches && stamp.sequence != backup.sequence {
            restore_clipboard(
                &backup,
                stamp,
                HWND(crate::platform::main_window() as *mut _),
            )
            .unwrap();
        }
        assert!(
            matches,
            "the copy action must write the displayed version information"
        );
    }
}

const MAX_DIB_EDGE: u32 = 16_384;
const MAX_DIB_BYTES: u64 = 64 * 1024 * 1024;

pub fn clipboard_has_image() -> bool {
    unsafe {
        let png = RegisterClipboardFormatW(windows::core::w!("PNG"));
        (png != 0 && IsClipboardFormatAvailable(png).is_ok())
            || IsClipboardFormatAvailable(17).is_ok()
            || IsClipboardFormatAvailable(8).is_ok()
    }
}

pub fn read_clipboard_image() -> Result<Option<image::RgbaImage>, String> {
    let (png, dib_v5, dib) = unsafe {
        let open_deadline = Instant::now() + Duration::from_millis(200);
        while let Err(err) = OpenClipboard(None) {
            if Instant::now() >= open_deadline {
                return Err(format!("无法打开剪贴板：{err}"));
            }
            thread::sleep(Duration::from_millis(20));
        }
        let _open = OpenClipboardGuard;
        let png = RegisterClipboardFormatW(windows::core::w!("PNG"));
        let png_bytes = if png != 0 && IsClipboardFormatAvailable(png).is_ok() {
            clipboard_bytes(png).ok().flatten()
        } else {
            None
        };
        let dib_v5_bytes = if IsClipboardFormatAvailable(17).is_ok() {
            clipboard_bytes(17).ok().flatten()
        } else {
            None
        };
        let dib_bytes = if IsClipboardFormatAvailable(8).is_ok() {
            clipboard_bytes(8).ok().flatten()
        } else {
            None
        };
        drop(_open);
        (png_bytes, dib_v5_bytes, dib_bytes)
    };
    let mut last_error = None;
    if let Some(bytes) = png {
        match decode_clipboard_png(&bytes) {
            Ok(image) => return Ok(Some(image)),
            Err(err) => last_error = Some(err),
        }
    }
    for bytes in [dib_v5, dib].into_iter().flatten() {
        match decode_dib_to_rgba(&bytes) {
            Ok(image) => return Ok(Some(image)),
            Err(err) => last_error = Some(err),
        }
    }
    if let Some(err) = last_error {
        return Err(err);
    }
    Ok(None)
}

fn decode_clipboard_png(bytes: &[u8]) -> Result<image::RgbaImage, String> {
    if bytes.len() < 24 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" {
        return Err("剪贴板 PNG 头无效。".into());
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
    let height = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
    let pixels = u64::from(width) * u64::from(height);
    if width == 0
        || height == 0
        || width > MAX_DIB_EDGE
        || height > MAX_DIB_EDGE
        || pixels.saturating_mul(4) > MAX_DIB_BYTES
    {
        return Err("剪贴板 PNG 尺寸超出限制。".into());
    }
    image::load_from_memory(bytes)
        .map(|image| image.to_rgba8())
        .map_err(|err| format!("无法解码剪贴板 PNG：{err}"))
}

fn clipboard_bytes(format: u32) -> Result<Option<Vec<u8>>, String> {
    unsafe {
        let data = match GetClipboardData(format) {
            Ok(handle) => handle,
            Err(_) => return Ok(None),
        };
        let global = HGLOBAL(data.0);
        let size = GlobalSize(global);
        if size == 0 || size > MAX_DIB_BYTES as usize {
            return Ok(None);
        }
        let ptr = GlobalLock(global);
        if ptr.is_null() {
            return Err(format!("无法读取剪贴板格式 {format}"));
        }
        let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), size).to_vec();
        let _ = GlobalUnlock(global);
        Ok(Some(bytes))
    }
}

pub(crate) fn decode_dib_to_rgba(bytes: &[u8]) -> Result<image::RgbaImage, String> {
    if bytes.len() < 40 {
        return Err("DIB 头不完整。".into());
    }
    let header_size = read_u32(bytes, 0)? as usize;
    if !(40..=256).contains(&header_size) || header_size > bytes.len() {
        return Err("不支持的 DIB 头。".into());
    }
    let width_raw = read_i32(bytes, 4)?;
    let height_raw = read_i32(bytes, 8)?;
    let planes = read_u16(bytes, 12)?;
    let bit_count = read_u16(bytes, 14)?;
    let compression = read_u32(bytes, 16)?;
    if planes != 1 || width_raw <= 0 {
        return Err("DIB 尺寸无效。".into());
    }
    let width = width_raw as u32;
    let height = height_raw.unsigned_abs();
    if !(1..=MAX_DIB_EDGE).contains(&width) || !(1..=MAX_DIB_EDGE).contains(&height) {
        return Err("DIB 尺寸超出限制。".into());
    }
    if !matches!(bit_count, 24 | 32)
        || !matches!(compression, 0 | 3)
        || (compression == 3 && bit_count != 32)
    {
        return Err("仅支持 24/32 位未压缩 DIB。".into());
    }
    let pixels = (width as u64)
        .checked_mul(height as u64)
        .ok_or("DIB 尺寸溢出。")?;
    if pixels.checked_mul(4).ok_or("DIB 尺寸溢出。")? > MAX_DIB_BYTES {
        return Err("DIB 像素内存超出 64 MiB 限制。".into());
    }
    let stride = if bit_count == 24 {
        (width as u64)
            .checked_mul(3)
            .and_then(|row| row.checked_add(3))
            .ok_or("DIB 行宽溢出。")?
            & !3
    } else {
        (width as u64).checked_mul(4).ok_or("DIB 行宽溢出。")?
    };
    let pixel_bytes = stride
        .checked_mul(height as u64)
        .ok_or("DIB 像素区溢出。")?;
    if pixel_bytes > MAX_DIB_BYTES {
        return Err("DIB 像素内存超出 64 MiB 限制。".into());
    }
    let (red, green, blue, alpha, mask_bytes) =
        dib_masks(bytes, header_size, compression, bit_count)?;
    let palette_bytes = if header_size >= 40 {
        let clr_used = read_u32(bytes, 32)? as usize;
        if clr_used > 65_536 {
            return Err("DIB 调色板超出限制。".into());
        }
        clr_used.checked_mul(4).ok_or("DIB 调色板溢出。")?
    } else {
        0
    };
    let masks = (red, green, blue, alpha);
    let pixel_offset = header_size
        .checked_add(mask_bytes)
        .and_then(|offset| offset.checked_add(palette_bytes))
        .ok_or("DIB 偏移溢出。")?;
    let end = (pixel_offset as u64)
        .checked_add(pixel_bytes)
        .ok_or("DIB 长度溢出。")?;
    if end > bytes.len() as u64 {
        return Err("DIB 像素数据被截断。".into());
    }
    let src = &bytes[pixel_offset..pixel_offset + pixel_bytes as usize];
    let mut image = image::RgbaImage::new(width, height);
    let mut all_alpha_nonzero = true;
    let top_down = height_raw < 0;
    for y in 0..height {
        let src_y = if top_down { y } else { height - 1 - y };
        let row = (src_y as usize)
            .checked_mul(stride as usize)
            .ok_or("DIB 行偏移溢出。")?;
        for x in 0..width {
            let pixel = if bit_count == 24 {
                let index = row + x as usize * 3;
                image::Rgba([src[index + 2], src[index + 1], src[index], 255])
            } else {
                let index = row + x as usize * 4;
                let value = u32::from_le_bytes(src[index..index + 4].try_into().unwrap());
                let alpha = if masks.3 == 0 {
                    255
                } else {
                    mask_channel(value, masks.3)
                };
                all_alpha_nonzero &= alpha != 0;
                image::Rgba([
                    mask_channel(value, masks.0),
                    mask_channel(value, masks.1),
                    mask_channel(value, masks.2),
                    alpha,
                ])
            };
            image.put_pixel(x, y, pixel);
        }
    }
    if bit_count == 32 && masks.3 != 0 && !all_alpha_nonzero {
        for pixel in image.pixels_mut() {
            pixel.0[3] = 255;
        }
    }
    Ok(image)
}

fn dib_masks(
    bytes: &[u8],
    header_size: usize,
    compression: u32,
    bit_count: u16,
) -> Result<(u32, u32, u32, u32, usize), String> {
    if compression == 0 {
        let masks = if bit_count == 32 {
            let alpha = if header_size == 124 {
                read_u32(bytes, 52)?
            } else {
                0xFF00_0000
            };
            (0x00FF_0000, 0x0000_FF00, 0x0000_00FF, alpha)
        } else {
            (0, 0, 0, 0)
        };
        return Ok((masks.0, masks.1, masks.2, masks.3, 0));
    }
    if header_size == 52 {
        let red = read_u32(bytes, 40)?;
        let green = read_u32(bytes, 44)?;
        let blue = read_u32(bytes, 48)?;
        if red == 0 && green == 0 && blue == 0 {
            return Err("DIB RGB 位掩码无效。".into());
        }
        return Ok((red, green, blue, 0, 0));
    }
    if header_size >= 56 {
        if bytes.len() < 56 {
            return Err("DIB 掩码不完整。".into());
        }
        let red = read_u32(bytes, 40)?;
        let green = read_u32(bytes, 44)?;
        let blue = read_u32(bytes, 48)?;
        let alpha = read_u32(bytes, 52)?;
        if red == 0 && green == 0 && blue == 0 {
            return Err("DIB RGB 位掩码无效。".into());
        }
        let extra_masks = if header_size == 124
            && bytes.len() >= 136
            && read_u32(bytes, 124)? == red
            && read_u32(bytes, 128)? == green
            && read_u32(bytes, 132)? == blue
        {
            12
        } else {
            0
        };
        return Ok((red, green, blue, alpha, extra_masks));
    }
    if bytes.len() < header_size + 12 {
        return Err("DIB 位掩码不完整。".into());
    }
    let red = read_u32(bytes, header_size)?;
    let green = read_u32(bytes, header_size + 4)?;
    let blue = read_u32(bytes, header_size + 8)?;
    if red == 0 && green == 0 && blue == 0 {
        return Err("DIB RGB 位掩码无效。".into());
    }
    Ok((red, green, blue, 0, 12))
}

fn mask_channel(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let shifted = (mask >> shift) as u64;
    if shifted == 0 || (shifted & (shifted + 1)) != 0 {
        return 0;
    }
    let bits = mask.count_ones();
    let value = ((pixel & mask) >> shift) as u64;
    if bits >= 8 {
        (value >> (bits - 8)) as u8
    } else {
        let max = (1u64 << bits) - 1;
        ((value * 255) / max) as u8
    }
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, String> {
    bytes
        .get(offset..offset + 2)
        .and_then(|chunk| chunk.try_into().ok())
        .map(u16::from_le_bytes)
        .ok_or_else(|| "DIB 字段越界。".into())
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, String> {
    bytes
        .get(offset..offset + 4)
        .and_then(|chunk| chunk.try_into().ok())
        .map(u32::from_le_bytes)
        .ok_or_else(|| "DIB 字段越界。".into())
}

fn read_i32(bytes: &[u8], offset: usize) -> Result<i32, String> {
    Ok(read_u32(bytes, offset)? as i32)
}

#[cfg(test)]
pub(crate) fn isolated_clipboard() -> Option<arboard::Clipboard> {
    tests::private_clipboard_process().then(|| arboard::Clipboard::new().unwrap())
}

#[cfg(test)]
pub(crate) fn with_busy_clipboard<T>(attempt: impl FnOnce() -> T) -> T {
    let owner = HWND(crate::platform::create_tray_popup_host() as *mut _);
    assert!(!owner.is_invalid());
    unsafe { OpenClipboard(Some(owner)) }.unwrap();
    let open = OpenClipboardGuard;
    let result = attempt();
    drop(open);
    crate::platform::destroy_window(owner.0 as isize);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simultaneous_backup_checks_do_not_block_each_other_or_allow_writes_during_recovery() {
        if !private_clipboard_process() {
            return;
        }
        let reader = RECOVERY.read().unwrap();
        assert!(reader.is_none());
        assert!(!has_backup());
        drop(reader);
        let _restoring = RECOVERY.write().unwrap();
        assert!(has_backup());
    }

    pub(super) fn private_clipboard_process() -> bool {
        use windows::Win32::Foundation::GENERIC_ALL;
        use windows::Win32::System::StationsAndDesktops::{
            CreateDesktopW, CreateWindowStationW, DESKTOP_CONTROL_FLAGS, SetProcessWindowStation,
            SetThreadDesktop,
        };
        use windows::core::PCWSTR;

        // Window stations own their clipboard. Isolate this test from the desktop and other tests.
        const CHILD: &str = "GLOSYN_TEST_PRIVATE_CLIPBOARD";
        if std::env::var_os(CHILD).is_none() {
            // The logon session's private station is shared by the test children.
            static STATION: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let _guard = STATION.lock().unwrap_or_else(|e| e.into_inner());
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    std::thread::current().name().unwrap(),
                    "--include-ignored",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .status()
                .unwrap();
            assert!(status.success());
            return false;
        }

        unsafe {
            let station = CreateWindowStationW(PCWSTR::null(), 0, GENERIC_ALL.0, None).unwrap();
            SetProcessWindowStation(station).unwrap();
            let desktop = CreateDesktopW(
                w!("Default"),
                PCWSTR::null(),
                None,
                DESKTOP_CONTROL_FLAGS(0),
                GENERIC_ALL.0,
                None,
            )
            .unwrap();
            SetThreadDesktop(desktop).unwrap();
        }
        true
    }

    #[test]
    fn clipboard_restore_preserves_newer_html_with_identical_text() {
        if !private_clipboard_process() {
            return;
        }
        let owner = HWND(crate::platform::create_tray_popup_host() as *mut _);
        assert!(!owner.is_invalid());
        let mut clipboard = arboard::Clipboard::new().unwrap();
        clipboard.set_text("original backup").unwrap();
        let backup = read_clipboard().unwrap();
        clipboard.set_text("sample").unwrap();
        let captured = ClipboardStamp::current();
        clipboard.set_html("<b>sample</b>", Some("sample")).unwrap();
        assert!(matches!(
            finish_copy(backup, captured, owner),
            Err(CaptureError::RecoveryRequired(_))
        ));
        assert_eq!(clipboard.get_text().unwrap(), "sample");
        assert_eq!(clipboard.get().html().unwrap(), "<b>sample</b>");
        assert!(has_backup());
        crate::platform::destroy_window(owner.0 as isize);
    }

    #[test]
    fn clipboard_backup_restores_text_with_an_empty_registered_format() {
        if !private_clipboard_process() {
            return;
        }
        let owner = HWND(crate::platform::create_tray_popup_host() as *mut _);
        assert!(!owner.is_invalid());
        let mut clipboard = arboard::Clipboard::new().unwrap();
        let original = "微信原文 juice";
        let html = "微信原文 <b>juice</b>";
        clipboard.set_html(html, Some(original)).unwrap();
        let marker = unsafe { RegisterClipboardFormatW(w!("EnterpriseDataProtectionId")) };
        assert_ne!(marker, 0);
        unsafe {
            OpenClipboard(Some(owner)).unwrap();
            let _open = OpenClipboardGuard;
            SetLastError(ERROR_SUCCESS);
            let _ = SetClipboardData(marker, None);
            IsClipboardFormatAvailable(marker).unwrap();
            SetLastError(ERROR_SUCCESS);
            assert_eq!(GetClipboardData(marker).unwrap_err().code(), S_OK);
        }

        let backup = read_clipboard().unwrap();
        clipboard.set_text("new selection").unwrap();
        finish_copy(backup, ClipboardStamp::current(), owner).unwrap();
        assert_eq!(clipboard.get_text().unwrap(), original);
        assert_eq!(clipboard.get().html().unwrap(), html);
        unsafe {
            OpenClipboard(Some(owner)).unwrap();
            let _open = OpenClipboardGuard;
            IsClipboardFormatAvailable(marker).unwrap();
            SetLastError(ERROR_SUCCESS);
            assert_eq!(GetClipboardData(marker).unwrap_err().code(), S_OK);
        }
        check_generated_clipboard_formats(owner);
        crate::platform::destroy_window(owner.0 as isize);
    }

    fn check_generated_clipboard_formats(owner: HWND) {
        use proptest::prelude::*;
        use proptest::test_runner::{Config, TestRunner};
        let custom = unsafe { RegisterClipboardFormatW(w!("GlosynPropertyTestPayload")) };
        let mut runner = TestRunner::new(Config {
            cases: 64,
            source_file: Some(file!()),
            ..Config::default()
        });
        runner
            .run(
                &(
                    "[^\u{0}]{0,160}",
                    proptest::collection::vec(any::<u8>(), 1..512),
                ),
                |(text, bytes)| {
                    let mut clipboard = arboard::Clipboard::new().unwrap();
                    let html = format!(
                        "<b>中文 🦀</b><pre>{}</pre>",
                        text.replace('&', "&amp;")
                            .replace('<', "&lt;")
                            .replace('>', "&gt;")
                    );
                    clipboard
                        .set_html(html.as_str(), Some(text.as_str()))
                        .unwrap();
                    unsafe {
                        OpenClipboard(Some(owner)).unwrap();
                        let _open = OpenClipboardGuard;
                        let data = GlobalAlloc(
                            GMEM_MOVEABLE | windows::Win32::System::Memory::GMEM_ZEROINIT,
                            bytes.len(),
                        )
                        .unwrap();
                        let ptr = GlobalLock(data).cast::<u8>();
                        assert!(!ptr.is_null());
                        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
                        let _ = GlobalUnlock(data);
                        SetClipboardData(custom, Some(HANDLE(data.0))).unwrap();
                    }
                    let backup = read_clipboard().unwrap();
                    clipboard
                        .set_text("temporary translation selection")
                        .unwrap();
                    finish_copy(backup, ClipboardStamp::current(), owner).unwrap();
                    prop_assert_eq!(clipboard.get_text().unwrap(), text);
                    prop_assert_eq!(clipboard.get().html().unwrap(), html);
                    unsafe {
                        OpenClipboard(Some(owner)).unwrap();
                        let _open = OpenClipboardGuard;
                        let data = HGLOBAL(GetClipboardData(custom).unwrap().0);
                        prop_assert!(GlobalSize(data) >= bytes.len());
                        let ptr = GlobalLock(data).cast::<u8>();
                        assert!(!ptr.is_null());
                        let restored = std::slice::from_raw_parts(ptr, bytes.len()).to_vec();
                        let _ = GlobalUnlock(data);
                        prop_assert_eq!(restored, bytes);
                    }
                    Ok(())
                },
            )
            .unwrap();
    }

    #[test]
    fn winc_requires_two_distinct_ownerless_copies_of_the_exact_selection() {
        let first = ClipboardStamp {
            sequence: 12,
            owner_pid: 0,
        };
        let repeated = ClipboardStamp {
            sequence: 17,
            owner_pid: 0,
        };
        let unrelated = ClipboardStamp {
            owner_pid: 42,
            ..repeated
        };
        assert!(repeated.confirms_winc_copy(first, "fox", "fox"));
        assert!(!first.confirms_winc_copy(first, "fox", "fox"));
        assert!(!repeated.confirms_winc_copy(first, "fox", " fox"));
        assert!(!repeated.confirms_winc_copy(first, "fox", "dog"));
        assert!(!repeated.confirms_winc_copy(first, " ", " "));
        assert!(!unrelated.confirms_winc_copy(first, "fox", "fox"));
        assert!(!first.confirms_winc_copy(unrelated, "fox", "fox"));
    }

    #[test]
    fn winc_window_starts_at_first_observed_ownerless_copy() {
        let sent_at = Instant::now();
        let mut window = WincWindow { started_at: None };
        assert!(window.observe(sent_at, sent_at + Duration::from_millis(430)));
        assert!(window.observe(sent_at, sent_at + Duration::from_millis(460)));
        assert!(window.observe(sent_at, sent_at + Duration::from_millis(879)));
        assert!(!window.observe(sent_at, sent_at + Duration::from_millis(881)));
        let mut late = WincWindow { started_at: None };
        assert!(!late.observe(sent_at, sent_at + Duration::from_millis(450)));
    }

    #[test]
    fn winc_copy_probe_waits_for_sequence_growth_to_stabilize() {
        let first = ClipboardStamp {
            sequence: 10,
            owner_pid: 0,
        };
        let grown = ClipboardStamp {
            sequence: 11,
            owner_pid: 0,
        };
        let final_stamp = ClipboardStamp {
            sequence: 12,
            owner_pid: 0,
        };
        let foreign = ClipboardStamp {
            sequence: 13,
            owner_pid: 9,
        };
        let base = Instant::now();
        let at = |ms: u64| base + Duration::from_millis(ms);
        let mut probe = WincCopyProbe::new();
        assert!(matches!(
            probe.observe(first, first, at(0)),
            WincCopyStep::Wait
        ));
        assert!(matches!(
            probe.observe(first, grown, at(10)),
            WincCopyStep::Wait
        ));
        assert!(matches!(
            probe.observe(first, final_stamp, at(30)),
            WincCopyStep::Wait
        ));
        assert!(matches!(
            probe.observe(first, final_stamp, at(60)),
            WincCopyStep::Wait
        ));
        assert!(matches!(
            probe.observe(first, final_stamp, at(70)),
            WincCopyStep::ReadText
        ));
        assert!(matches!(
            probe.observe(first, final_stamp, at(90)),
            WincCopyStep::ReadText
        ));
        assert!(matches!(
            probe.observe(first, foreign, at(100)),
            WincCopyStep::Reject
        ));
    }

    #[test]
    fn selection_guard_distinguishes_password_and_unverified_states() {
        let guard = SelectionGuard::default();
        assert!(!guard.is_guarded() && !guard.is_blocked());
        guard.mark_guarded();
        assert!(guard.is_guarded() && !guard.is_blocked());
        guard.mark_protected();
        assert!(guard.is_protected() && guard.is_blocked());

        let unverified = SelectionGuard::default();
        unverified.mark_unverified();
        assert!(unverified.is_unverified() && unverified.is_blocked());
        assert!(!unverified.is_protected());
    }

    #[test]
    fn cached_clipboard_strategy_still_requires_password_guard() {
        assert!(needs_password_guard(false, false, false, false));
        assert!(!needs_password_guard(true, false, false, false));
        assert!(!needs_password_guard(false, true, false, false));
        assert!(!needs_password_guard(false, false, true, false));
        assert!(!needs_password_guard(false, false, false, true));
    }

    #[test]
    fn clipboard_restore_requires_the_same_copy_and_owner() {
        let copied = ClipboardStamp {
            sequence: 12,
            owner_pid: 38,
        };
        assert!(copied.belongs_to_capture(11, 38));
        assert!(!copied.belongs_to_capture(12, 38));
        assert!(!copied.belongs_to_capture(11, 41));
        assert!(copied.matches_capture_source(11, 38, 0));
        assert!(copied.matches_capture_source(11, 99, 38));
        assert!(!copied.matches_capture_source(11, 99, 0));
        let ownerless = ClipboardStamp {
            sequence: 12,
            owner_pid: 0,
        };
        assert!(!ownerless.matches_capture_source(11, 38, 0));
        assert!(!ownerless.matches_capture_source(12, 38, 0));
        assert_ne!(
            copied,
            ClipboardStamp {
                sequence: 13,
                ..copied
            }
        );
    }

    #[test]
    fn failed_password_property_query_blocks_text_reads() {
        assert!(password_state_allows_text_reading(Some(false)));
        assert!(!password_state_allows_text_reading(Some(true)));
        assert!(!password_state_allows_text_reading(None));
    }

    #[test]
    fn uia_timeout_skips_only_the_matching_executable_and_still_accepts_native() {
        let cache = CaptureStrategies::default();
        let now = Instant::now();
        cache.capture(Some("Code.exe"), now, None, false, || {
            Err(UiaQueryError::TimedOut)
        });
        assert_eq!(
            cache.capture(Some("CODE.EXE"), now, None, false, || panic!(
                "unexpected UIA"
            )),
            None
        );
        for exe in [Some("other.exe"), None] {
            let text = cache.capture(exe, now, None, false, || Ok(Some("uia".into())));
            assert_eq!(text.as_deref(), Some("uia"));
        }
        let text = cache.capture(Some("code.exe"), now, Some("edit".into()), false, || {
            panic!("native edit takes priority")
        });
        assert_eq!(text.as_deref(), Some("edit"));
        assert_eq!(
            cache.capture(Some("code.exe"), now, None, false, || panic!(
                "unexpected UIA"
            )),
            None
        );
    }

    #[test]
    fn seeded_processes_skip_initial_uia_and_reprobe_after_ttl() {
        let processes = [
            "chrome.exe",
            "msedge.exe",
            "code.exe",
            "wechat.exe",
            "weixin.exe",
            "feishu.exe",
            "lark.exe",
            "slack.exe",
            "discord.exe",
            "firefox.exe",
        ];
        let now = Instant::now();
        for executable in processes {
            let path = format!(r"C:\Program Files\{executable}");
            let cache = CaptureStrategies::default();
            let mut probes = 0;
            assert_eq!(
                cache.capture(Some(&path), now, None, false, || {
                    probes += 1;
                    panic!("seeded strategy must skip the initial UIA query")
                }),
                None
            );
            assert_eq!(probes, 0);
            assert_eq!(
                cache
                    .capture(Some(&path), now, Some("native edit".into()), false, || {
                        panic!("native edit must be checked before the seeded strategy")
                    })
                    .as_deref(),
                Some("native edit")
            );
            let result = cache.capture(Some(&path), now + STRATEGY_TTL, None, false, || {
                probes += 1;
                Ok(Some("uia selection".into()))
            });
            assert_eq!(result.as_deref(), Some("uia selection"));
            assert_eq!(probes, 1);
        }
    }

    #[test]
    fn passive_selection_probes_uia_without_using_the_clipboard_cache() {
        let cache = CaptureStrategies::default();
        let now = Instant::now();
        let mut probes = 0;
        assert_eq!(
            cache.capture(Some("chrome.exe"), now, None, true, || {
                probes += 1;
                Ok(Some("browser selection".into()))
            }),
            Some("browser selection".into())
        );
        assert_eq!(probes, 1);
        assert_eq!(
            cache.capture(Some("chrome.exe"), now, None, false, || panic!(
                "passive lookup must not replace the explicit cache entry"
            )),
            None
        );
    }

    #[test]
    fn simulated_copy_is_blocked_for_terminal_windows() {
        for class in [
            "ConsoleWindowClass",
            "mintty",
            "CASCADIA_HOSTING_WINDOW_CLASS",
        ] {
            assert!(!simulated_copy_allowed(Some(class), None));
            assert!(!simulated_copy_allowed(None, Some(class)));
        }
        assert!(simulated_copy_allowed(Some("Chrome_WidgetWin_1"), None));
    }

    #[test]
    fn two_consecutive_uia_misses_prefer_clipboard() {
        let cache = CaptureStrategies::default();
        let now = Instant::now();
        let exe = Some("terminal.exe");
        cache.capture(exe, now, None, false, || Err(UiaQueryError::Unavailable));
        assert_eq!(cache.lookup("terminal.exe", now), None);
        cache.capture(exe, now, None, false, || Ok(None));
        cache.capture(exe, now, None, false, || Ok(None));
        assert_eq!(
            cache.capture(exe, now, None, false, || panic!("unexpected UIA")),
            None
        );
    }

    #[test]
    fn uia_success_resets_the_miss_streak() {
        let cache = CaptureStrategies::default();
        let now = Instant::now();
        let exe = Some("browser.exe");
        for _ in 0..2 {
            cache.capture(exe, now, None, false, || Ok(None));
            let text = cache.capture(exe, now, None, false, || Ok(Some("selection".into())));
            assert_eq!(text.as_deref(), Some("selection"));
        }
    }

    #[test]
    fn clipboard_strategy_expires_even_when_reused() {
        let cache = CaptureStrategies::default();
        let now = Instant::now();
        let exe = Some("electron.exe");
        cache.capture(exe, now, None, false, || Err(UiaQueryError::TimedOut));
        let expiry = now + STRATEGY_TTL;
        cache.capture(exe, expiry - Duration::from_secs(1), None, false, || {
            panic!("unexpected probe before expiry")
        });
        let mut probes = 0;
        cache.capture(exe, expiry, None, false, || {
            probes += 1;
            Err(UiaQueryError::Unavailable)
        });
        cache.capture(exe, expiry, None, false, || {
            probes += 1;
            Ok(None)
        });
        assert_eq!(probes, 2);
        cache.capture(exe, expiry, None, false, || {
            panic!("failed probe renews cooldown")
        });
        let text = cache.capture(exe, expiry + STRATEGY_TTL, None, false, || {
            Ok(Some("available".into()))
        });
        assert_eq!(text.as_deref(), Some("available"));
    }

    #[test]
    fn capture_strategies_evict_the_least_recently_used_executable() {
        let cache = CaptureStrategies::default();
        let now = Instant::now();
        for index in 0..STRATEGY_CAPACITY {
            cache.capture(Some(&format!("{index}.exe")), now, None, false, || {
                Err(UiaQueryError::TimedOut)
            });
        }
        cache.capture(Some("0.exe"), now, None, false, || panic!("unexpected UIA"));
        cache.capture(Some("new.exe"), now, None, false, || Ok(None));
        assert_eq!(cache.entries.lock().unwrap().len(), STRATEGY_CAPACITY);
        assert!(cache.lookup("0.exe", now).is_some());
        assert!(cache.lookup("1.exe", now).is_none());
        assert!(cache.lookup("new.exe", now).is_some());
    }

    #[test]
    fn uia_query_discards_a_provider_result_after_its_deadline() {
        let gate = std::sync::Arc::new(UiaGate::default());
        let cancelled = CaptureCancellation::default();
        let result = gate.query(&cancelled, Duration::from_millis(1), || {
            std::thread::sleep(Duration::from_millis(20));
            Some("late selection".to_owned())
        });
        assert!(
            result.is_none(),
            "an expired provider result must not be used"
        );
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(32))]

        #[test]
        fn blocked_uia_keeps_one_worker_and_late_results_never_escape(retries in 1usize..80) {
            use std::sync::{Arc, atomic::{AtomicUsize, Ordering}, mpsc};
            use proptest::prelude::*;
            let gate = Arc::new(UiaGate::default());
            let cancelled = CaptureCancellation::default();
            let (started, entered) = mpsc::channel();
            let (release, wait) = mpsc::channel();
            let calls = Arc::new(AtomicUsize::new(0));
            let count = calls.clone();
            let first = gate.query(&cancelled, Duration::from_millis(1), move || {
                count.fetch_add(1, Ordering::Relaxed);
                started.send(()).unwrap();
                let _ = wait.recv_timeout(Duration::from_secs(3));
                Some("old selection".to_owned())
            });
            entered.recv_timeout(Duration::from_secs(1)).unwrap();
            let mut rejected = first.is_none();
            for _ in 0..retries {
                let count = calls.clone();
                rejected &= gate.query(&cancelled, Duration::from_millis(1), move || {
                    count.fetch_add(1, Ordering::Relaxed);
                    Some("unexpected".to_owned())
                }).is_none();
            }
            let before_release = calls.load(Ordering::Relaxed);
            cancelled.cancel();
            release.send(()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(1);
            while gate.busy.load(Ordering::Acquire) && Instant::now() < deadline { thread::yield_now(); }
            let cancelled_result = gate.query(&cancelled, Duration::from_secs(1), || Some("cancelled".to_owned()));
            let fresh = gate.query(&CaptureCancellation::default(), Duration::from_secs(1), || Some("fresh".to_owned()));
            prop_assert!(rejected);
            prop_assert_eq!(before_release, 1);
            prop_assert!(cancelled_result.is_none());
            prop_assert_eq!(fresh.as_deref(), Some("fresh"));
        }

        #[test]
        fn deep_or_cyclic_uia_trees_have_bounded_traversal(depth in 0usize..500, cyclic in proptest::prelude::any::<bool>()) {
            let visited = std::cell::Cell::new(0usize);
            let candidates = verified_uia_ancestors(0, depth,
                |node| *node == 0,
                |node| { visited.set(visited.get() + 1); Some(if cyclic { *node } else { node.saturating_sub(1) }) },
            );
            proptest::prop_assert!(visited.get() <= 64);
            proptest::prop_assert!(candidates.len() <= UIA_MAX_ANCESTORS + 1);
            if !cyclic && depth < 64 {
                proptest::prop_assert_eq!(candidates.last(), Some(&0));
            } else if (cyclic && depth > 0) || depth >= 64 {
                proptest::prop_assert!(!candidates.contains(&0));
            }
        }
    }

    #[test]
    fn joins_non_empty_uia_ranges() {
        assert_eq!(join_selection_ranges(&[]), None);
        assert_eq!(join_selection_ranges(&["   ".into(), "\n".into()]), None);
        assert_eq!(
            join_selection_ranges(&["  hello ".into(), "".into(), " world\r\n".into()]),
            Some("hello\nworld".into())
        );
    }

    fn dib(header: &[u8], pixels: &[u8]) -> Vec<u8> {
        let mut bytes = header.to_vec();
        bytes.extend_from_slice(pixels);
        bytes
    }

    fn info_header(width: i32, height: i32, bpp: u16, compression: u32) -> [u8; 40] {
        let mut header = [0u8; 40];
        header[0..4].copy_from_slice(&40u32.to_le_bytes());
        header[4..8].copy_from_slice(&width.to_le_bytes());
        header[8..12].copy_from_slice(&height.to_le_bytes());
        header[12..14].copy_from_slice(&1u16.to_le_bytes());
        header[14..16].copy_from_slice(&bpp.to_le_bytes());
        header[16..20].copy_from_slice(&compression.to_le_bytes());
        header
    }

    #[test]
    fn decodes_bottom_up_and_top_down_dibs_including_zero_alpha() {
        let bottom =
            decode_dib_to_rgba(&dib(&info_header(1, 2, 24, 0), &[1, 2, 3, 0, 4, 5, 6, 0])).unwrap();
        assert_eq!(bottom.get_pixel(0, 0).0, [6, 5, 4, 255]);
        assert_eq!(bottom.get_pixel(0, 1).0, [3, 2, 1, 255]);

        let top = decode_dib_to_rgba(&dib(&info_header(1, -1, 24, 0), &[9, 8, 7, 0])).unwrap();
        assert_eq!(top.get_pixel(0, 0).0, [7, 8, 9, 255]);

        let clear = decode_dib_to_rgba(&dib(&info_header(1, -1, 32, 0), &[4, 5, 6, 0])).unwrap();
        assert_eq!(clear.get_pixel(0, 0).0, [6, 5, 4, 255]);
        let punched =
            decode_dib_to_rgba(&dib(&info_header(1, -1, 32, 0), &[4, 5, 6, 128])).unwrap();
        assert_eq!(punched.get_pixel(0, 0).0, [6, 5, 4, 128]);
    }

    #[test]
    fn decodes_v5_bitfields_and_rejects_oversized_dibs() {
        let mut header = vec![0u8; 124];
        header[0..4].copy_from_slice(&124u32.to_le_bytes());
        header[4..8].copy_from_slice(&1i32.to_le_bytes());
        header[8..12].copy_from_slice(&(-1i32).to_le_bytes());
        header[12..14].copy_from_slice(&1u16.to_le_bytes());
        header[14..16].copy_from_slice(&32u16.to_le_bytes());
        header[16..20].copy_from_slice(&3u32.to_le_bytes());
        header[40..44].copy_from_slice(&0x0000_00FFu32.to_le_bytes());
        header[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes());
        header[48..52].copy_from_slice(&0x00FF_0000u32.to_le_bytes());
        header[52..56].copy_from_slice(&0xFF00_0000u32.to_le_bytes());
        header.extend_from_slice(&[0xA1, 0xB2, 0xC3, 0x40]);
        let image = decode_dib_to_rgba(&header).unwrap();
        assert_eq!(image.get_pixel(0, 0).0, [0xA1, 0xB2, 0xC3, 0x40]);

        assert!(decode_dib_to_rgba(&info_header(16_385, 1, 32, 0)).is_err());
        assert!(decode_dib_to_rgba(&info_header(0, 1, 32, 0)).is_err());
        assert!(decode_dib_to_rgba(&info_header(i32::MAX, i32::MAX, 32, 0)).is_err());
        assert!(decode_dib_to_rgba(&info_header(2, 2, 8, 0)).is_err());
        assert!(decode_dib_to_rgba(&dib(&info_header(8, 8, 32, 0), &[0, 1, 2, 3])).is_err());
        assert!(decode_dib_to_rgba(&dib(&info_header(1, -1, 24, 3), &[0; 16])).is_err());
        assert_eq!(mask_channel(0xFFFF_FFFF, 0x00FF_0001), 0);

        let mut v2 = vec![0u8; 52];
        v2[0..4].copy_from_slice(&52u32.to_le_bytes());
        v2[4..8].copy_from_slice(&1i32.to_le_bytes());
        v2[8..12].copy_from_slice(&(-1i32).to_le_bytes());
        v2[12..14].copy_from_slice(&1u16.to_le_bytes());
        v2[14..16].copy_from_slice(&32u16.to_le_bytes());
        v2[16..20].copy_from_slice(&3u32.to_le_bytes());
        v2[40..44].copy_from_slice(&0x00FF_0000u32.to_le_bytes());
        v2[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes());
        v2[48..52].copy_from_slice(&0x0000_00FFu32.to_le_bytes());
        v2.extend_from_slice(&[1, 2, 3, 0]);
        assert_eq!(
            decode_dib_to_rgba(&v2).unwrap().get_pixel(0, 0).0,
            [3, 2, 1, 255]
        );

        let mut v5_rgb = vec![0u8; 124];
        v5_rgb[0..4].copy_from_slice(&124u32.to_le_bytes());
        v5_rgb[4..8].copy_from_slice(&1i32.to_le_bytes());
        v5_rgb[8..12].copy_from_slice(&(-1i32).to_le_bytes());
        v5_rgb[12..14].copy_from_slice(&1u16.to_le_bytes());
        v5_rgb[14..16].copy_from_slice(&32u16.to_le_bytes());
        v5_rgb.extend_from_slice(&[1, 2, 3, 128]);
        assert_eq!(
            decode_dib_to_rgba(&v5_rgb).unwrap().get_pixel(0, 0).0,
            [3, 2, 1, 255]
        );
        assert!(
            decode_clipboard_png(&{
                let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
                bytes.extend_from_slice(&[0, 0, 0, 13]);
                bytes.extend_from_slice(b"IHDR");
                bytes.extend_from_slice(&u32::MAX.to_be_bytes());
                bytes.extend_from_slice(&1u32.to_be_bytes());
                bytes
            })
            .is_err()
        );
        assert!(dib_masks(&[0; 52], 40, 3, 32).is_err());

        let mut with_palette = info_header(1, -1, 24, 0);
        with_palette[32..36].copy_from_slice(&1u32.to_le_bytes());
        let paletted =
            decode_dib_to_rgba(&dib(&with_palette, &[0, 0, 0, 0, 10, 20, 30, 0])).unwrap();
        assert_eq!(paletted.get_pixel(0, 0).0, [30, 20, 10, 255]);
    }
}
