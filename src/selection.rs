//! Non-invasive selected-text capture.
//!
//! Capture tries Windows UI Automation (`TextPattern` / `TextPattern2`) first so
//! the clipboard is not touched and no synthetic keystrokes are sent. If the
//! active app does not expose its selection over UIA, it falls back to
//! simulating Ctrl+C and restoring the previous clipboard contents verbatim.

use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::Gdi::{DeleteObject, HGDIOBJ};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData, GetClipboardOwner,
    GetClipboardSequenceNumber, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTextPattern,
    IUIAutomationTextPattern2, IUIAutomationTextRangeArray, UIA_TextPattern2Id, UIA_TextPatternId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, SendInput,
    VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{CopyImage, IMAGE_BITMAP, IMAGE_FLAGS};

const VK_CONTROL: u16 = 0x11;
const VK_C: u16 = 0x43;
const CF_BITMAP: u32 = 2;
const UIA_MAX_ANCESTORS: usize = 6;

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

fn read_text_ranges(ranges: &IUIAutomationTextRangeArray) -> Option<String> {
    let max_chars = (crate::translate::MAX_INPUT_RUNES + 16) as i32;
    let count = unsafe { ranges.Length().ok()? };
    if count <= 0 {
        return None;
    }
    let mut parts = Vec::with_capacity(count as usize);
    for idx in 0..count {
        if let Ok(range) = unsafe { ranges.GetElement(idx) }
            && let Ok(bstr) = unsafe { range.GetText(max_chars) }
        {
            parts.push(bstr.to_string());
        }
    }
    join_selection_ranges(&parts)
}

fn selection_from_element(elem: &IUIAutomationElement) -> Option<String> {
    if let Ok(pattern) =
        unsafe { elem.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) }
        && let Ok(ranges) = unsafe { pattern.GetSelection() }
        && let Some(text) = read_text_ranges(&ranges)
    {
        return Some(text);
    }
    if let Ok(pattern2) =
        unsafe { elem.GetCurrentPatternAs::<IUIAutomationTextPattern2>(UIA_TextPattern2Id) }
        && let Ok(ranges) = unsafe { pattern2.GetSelection() }
        && let Some(text) = read_text_ranges(&ranges)
    {
        return Some(text);
    }
    None
}

fn try_capture_via_uia(target: isize) -> Option<String> {
    if target == 0
        || target != crate::platform::foreground_window()
        || crate::platform::window_process_id(target) == std::process::id()
    {
        return None;
    }
    let _com = ComGuard::init_mta()?;
    let uia: IUIAutomation =
        unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()? };
    let root = unsafe { uia.ElementFromHandle(HWND(target as *mut _)).ok()? };
    let mut candidates = Vec::new();
    if let (Ok(mut element), Ok(walker)) = unsafe { (uia.GetFocusedElement(), uia.RawViewWalker()) }
    {
        // UIA children may live in another process. Verify ancestry up to the captured HWND.
        loop {
            if unsafe { uia.CompareElements(&element, &root) }
                .ok()?
                .as_bool()
            {
                break;
            }
            if candidates.len() < UIA_MAX_ANCESTORS {
                candidates.push(element.clone());
            }
            match unsafe { walker.GetParentElement(&element) } {
                Ok(parent) => element = parent,
                Err(_) => {
                    candidates.clear();
                    break;
                }
            }
        }
    }
    candidates.push(root);
    let text = candidates.iter().find_map(selection_from_element)?;
    (target == crate::platform::foreground_window()).then_some(text)
}

/// Pure UIA selection query used by the passive hover-badge trigger: never
/// touches the clipboard and never sends synthetic keystrokes.
pub fn capture_via_uia_non_invasive(target: isize) -> Option<String> {
    try_capture_via_uia(target)
}

struct SavedFormat {
    format: u32,
    handle: HANDLE,
}

struct Backup {
    formats: Vec<SavedFormat>,
    sequence: u32,
}

impl Drop for SavedFormat {
    fn drop(&mut self) {
        unsafe {
            if self.format == CF_BITMAP {
                let _ = DeleteObject(HGDIOBJ(self.handle.0));
            } else {
                let _ = GlobalFree(Some(HGLOBAL(self.handle.0)));
            }
        }
    }
}

fn read_clipboard() -> std::result::Result<Backup, String> {
    unsafe {
        OpenClipboard(None).map_err(|err| format!("无法打开剪贴板：{err}"))?;
        let mut backup = Backup {
            formats: Vec::new(),
            sequence: 0,
        };
        let mut format = 0u32;
        loop {
            format = EnumClipboardFormats(format);
            if format == 0 {
                break;
            }
            let data = match GetClipboardData(format) {
                Ok(data) => data,
                Err(err) => {
                    let _ = CloseClipboard();
                    return Err(format!("无法备份剪贴板格式 {format}：{err}"));
                }
            };
            if format == CF_BITMAP {
                let copy = CopyImage(data, IMAGE_BITMAP, 0, 0, IMAGE_FLAGS(0));
                match copy {
                    Ok(handle) => backup.formats.push(SavedFormat { format, handle }),
                    Err(err) => {
                        let _ = CloseClipboard();
                        return Err(format!("无法备份剪贴板图片：{err}"));
                    }
                }
                continue;
            }
            let global = HGLOBAL(data.0);
            let size = GlobalSize(global);
            if size == 0 {
                // Palettes, metafiles and owner-drawn formats are not global
                // memory. Refuse to touch the clipboard rather than lose them.
                let _ = CloseClipboard();
                return Err(format!(
                    "剪贴板包含无法备份的格式（{format}），为避免丢失内容已取消本次划词。"
                ));
            }
            let copy = match GlobalAlloc(GMEM_MOVEABLE, size) {
                Ok(copy) => copy,
                Err(err) => {
                    let _ = CloseClipboard();
                    return Err(format!("无法备份剪贴板内存：{err}"));
                }
            };
            let saved = SavedFormat {
                format,
                handle: HANDLE(copy.0),
            };
            let ptr = GlobalLock(global);
            if ptr.is_null() {
                let _ = CloseClipboard();
                return Err(format!("无法读取剪贴板格式 {format}"));
            }
            let dst = GlobalLock(copy);
            if dst.is_null() {
                let _ = GlobalUnlock(global);
                let _ = CloseClipboard();
                return Err(format!("无法备份剪贴板格式 {format}"));
            }
            std::ptr::copy_nonoverlapping(ptr.cast::<u8>(), dst.cast::<u8>(), size);
            let _ = GlobalUnlock(copy);
            let _ = GlobalUnlock(global);
            backup.formats.push(saved);
        }
        backup.sequence = GetClipboardSequenceNumber();
        let _ = CloseClipboard();
        Ok(backup)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct ClipboardStamp {
    sequence: u32,
    owner_pid: u32,
}

impl ClipboardStamp {
    fn current() -> Self {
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
}

fn restore_clipboard(
    backup: Backup,
    captured: ClipboardStamp,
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
        // Compare while holding the clipboard open, immediately before replacing its contents.
        if ClipboardStamp::current() != captured {
            let _ = CloseClipboard();
            return Ok(());
        }
        if let Err(err) = EmptyClipboard() {
            let _ = CloseClipboard();
            return Err(format!("无法清空剪贴板：{err}"));
        }
        let mut failure = None;
        for saved in backup.formats {
            match SetClipboardData(saved.format, Some(saved.handle)) {
                Ok(_) => std::mem::forget(saved), // Windows now owns this handle.
                Err(err) => failure = Some(format!("无法恢复剪贴板格式 {}：{err}", saved.format)),
            }
        }
        let _ = CloseClipboard();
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

fn wait_for_input_release(timeout: Duration) -> bool {
    let start = Instant::now();
    while keys_held() && start.elapsed() < timeout {
        thread::sleep(Duration::from_millis(10));
    }
    !keys_held()
}

fn send_ctrl_c() -> bool {
    let keyboard = |key: u16, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(key),
                wScan: 0,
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
        keyboard(VK_C, false),
        keyboard(VK_C, true),
        keyboard(VK_CONTROL, true),
    ];
    unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) == inputs.len() as u32 }
}

/// Capture the current selection: tries Windows UI Automation first without
/// touching the clipboard, then falls back to simulated Ctrl+C + clipboard
/// backup/restore for apps that do not expose TextPattern selections.
pub fn capture_selected_text(target: isize) -> std::result::Result<String, String> {
    let foreground_changed = || {
        let current = crate::platform::foreground_window();
        target != 0
            && current != 0
            && current != target
            && crate::platform::window_process_id(current) != std::process::id()
    };
    if foreground_changed() {
        return Err("划词目标窗口已改变，请重新划词。".into());
    }
    if let Some(text) = try_capture_via_uia(target) {
        return Ok(text);
    }

    static CLIPBOARD_CAPTURE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _capture = CLIPBOARD_CAPTURE
        .try_lock()
        .map_err(|_| "上一次划词尚未完成，请稍后重试。".to_owned())?;
    let target = if target == 0 {
        crate::platform::foreground_window()
    } else {
        target
    };
    let target_pid = crate::platform::window_process_id(target);
    let own_window = HWND(crate::platform::main_window() as *mut _);
    if own_window.0.is_null() || target_pid == 0 || target_pid == std::process::id() {
        return Err("无法确认划词来源，请手动复制后重试。".into());
    }

    // If Glosyn was just in the foreground, restore focus to the target window
    // and retry UIA once before touching the clipboard.
    let mut refocused = false;
    if target != 0
        && crate::platform::window_process_id(target) != std::process::id()
        && crate::platform::foreground_window() != target
    {
        if foreground_changed() || !crate::platform::focus_window(target) {
            return Err("无法激活目标窗口，请手动复制后重试。".to_owned());
        }
        thread::sleep(Duration::from_millis(80));
        refocused = true;
        if let Some(text) = try_capture_via_uia(target) {
            return Ok(text);
        }
    }

    // Let the user's hotkey (including its main key) and mouse button come up
    // before simulating Ctrl+C, otherwise the copy chord is polluted.
    if !wait_for_input_release(Duration::from_millis(900)) {
        return Err("快捷键或鼠标仍被按住，请松开后重试。".to_owned());
    }

    // The hidden helper window can still own the foreground on Windows. Make
    // sure the copy goes to the app the user selected text in.
    if !refocused
        && target != 0
        && crate::platform::window_process_id(target) != std::process::id()
        && crate::platform::foreground_window() != target
    {
        if foreground_changed() || !crate::platform::focus_window(target) {
            return Err("无法激活目标窗口，请手动复制后重试。".to_owned());
        }
        thread::sleep(Duration::from_millis(80));
    }

    let backup = read_clipboard()?;
    let before_sequence = backup.sequence;
    if unsafe { GetClipboardSequenceNumber() } != before_sequence
        || crate::platform::foreground_window() != target
    {
        return Err("窗口或剪贴板已改变，请重新划词。".into());
    }
    if !send_ctrl_c() {
        return Err("无法发送复制快捷键，请手动复制后重试。".to_owned());
    }

    let deadline = Instant::now() + Duration::from_millis(1200);
    let mut clipboard: Option<arboard::Clipboard> = None;
    let mut observed = None;
    while Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
        let stamp = ClipboardStamp::current();
        if stamp.sequence == before_sequence {
            continue;
        }
        if !stamp.belongs_to_capture(before_sequence, target_pid)
            || observed.is_some_and(|first| first != stamp)
        {
            return Err("剪贴板来源已改变，已保留最新内容。".into());
        }
        observed = Some(stamp);
        if clipboard.is_none() {
            clipboard = arboard::Clipboard::new().ok();
        }
        if let Some(cb) = clipboard.as_mut()
            && let Ok(text) = cb.get_text()
        {
            let trimmed = text.trim().to_owned();
            if !trimmed.is_empty() && ClipboardStamp::current() == stamp {
                drop(clipboard);
                restore_clipboard(backup, stamp, own_window)?;
                return Ok(trimmed);
            }
        }
    }

    drop(clipboard);
    if let Some(stamp) = observed {
        restore_clipboard(backup, stamp, own_window)?;
    }
    Err("未读取到选中文字，请确认当前窗口允许复制。".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_restore_requires_the_same_copy_and_owner() {
        let copied = ClipboardStamp {
            sequence: 12,
            owner_pid: 38,
        };
        assert!(copied.belongs_to_capture(11, 38));
        assert!(!copied.belongs_to_capture(12, 38));
        assert!(!copied.belongs_to_capture(11, 41));
        assert_ne!(
            copied,
            ClipboardStamp {
                sequence: 13,
                ..copied
            }
        );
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
}
