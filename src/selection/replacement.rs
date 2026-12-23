//! A replacement is bound to one document revision, control and selection.
//! Only the selected text leaves this module. Windows messages and UIA writes
//! are addressed to the verified control, never to the global input queue.

use super::*;
#[cfg(test)]
pub(crate) mod tests;
use crate::platform;
use sha2::{Digest, Sha256};
use std::ops::Range;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Ole::{
    SafeArrayDestroy, SafeArrayGetDim, SafeArrayGetElement, SafeArrayGetElemsize,
    SafeArrayGetLBound, SafeArrayGetUBound,
};
use windows::Win32::UI::Accessibility::{
    IUIAutomationValuePattern, TextPatternRangeEndpoint_End, TextPatternRangeEndpoint_Start,
    UIA_DocumentControlTypeId, UIA_EditControlTypeId, UIA_ValuePatternId,
};
use windows::Win32::UI::Controls::{EM_GETLIMITTEXT, EM_GETPASSWORDCHAR, EM_GETSEL, EM_REPLACESEL};
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_MULTILINE, ES_PASSWORD, ES_READONLY, GWL_STYLE, GetClassNameW, GetWindowLongW, IsWindow,
    SMTO_ABORTIFHUNG, SendMessageTimeoutW, SetForegroundWindow, WM_GETTEXT, WM_GETTEXTLENGTH,
};

const MAX_UNITS: usize = 512 * 1024;
const CHANGED: &str = "原窗口、选区或内容已变化，请复制译文。";
const UNCERTAIN: &str = "无法确认写入结果，请先核对原文。";
const PASSWORD: &str = "密码框不支持翻译替换。";

pub(crate) struct Captured {
    pub text: String,
    pub target: Option<Target>,
    pub warning: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WriteResult {
    pub warning: Option<String>,
}

#[derive(PartialEq, Eq)]
enum Editor {
    Edit {
        rich: bool,
        multiline: bool,
        limit: usize,
    },
    Browser(Vec<i32>),
    PasteFallback {
        owner: isize,
        original_text: String,
    },
}

struct Document {
    editor: Editor,
    units: Vec<u16>,
    range: Range<usize>,
    writable: bool,
}

pub(crate) struct Target {
    epoch: Option<u64>,
    root: isize,
    pid: u32,
    control: isize,
    editor: Editor,
    range: Range<usize>,
    digest: [u8; 32],
}

fn digest(units: &[u16]) -> [u8; 32] {
    // u16 has no padding and the resulting bytes are only compared locally.
    Sha256::digest(unsafe {
        std::slice::from_raw_parts(units.as_ptr().cast::<u8>(), std::mem::size_of_val(units))
    })
    .into()
}

fn message(control: isize, msg: u32, w: usize, l: isize) -> Option<usize> {
    let mut result = 0;
    // Only system messages below WM_USER are marshalled across processes.
    let sent = unsafe {
        SendMessageTimeoutW(
            HWND(control as *mut _),
            msg,
            WPARAM(w),
            LPARAM(l),
            SMTO_ABORTIFHUNG,
            300,
            Some(&mut result),
        )
    };
    (sent.0 != 0).then_some(result)
}

fn native_document(control: isize, rich: bool) -> Option<Document> {
    let hwnd = HWND(control as *mut _);
    let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) };
    let limit = message(control, EM_GETLIMITTEXT, 0, 0)?;
    let size = message(control, WM_GETTEXTLENGTH, 0, 0)?;
    if size > MAX_UNITS {
        return None;
    }
    let mut units = vec![0u16; size + 2];
    let copied = message(
        control,
        WM_GETTEXT,
        units.len(),
        units.as_mut_ptr() as isize,
    )?;
    if copied > size || message(control, WM_GETTEXTLENGTH, 0, 0)? != size {
        return None;
    }
    units.truncate(copied);
    if rich {
        // Modern RichEdit counts a paragraph as one CR in EM_GETSEL.
        units = String::from_utf16(&units)
            .ok()?
            .replace("\r\n", "\r")
            .encode_utf16()
            .collect();
    }
    let (mut start, mut end) = (0u32, 0u32);
    message(
        control,
        EM_GETSEL,
        (&raw mut start) as usize,
        (&raw mut end) as isize,
    )?;
    Some(Document {
        editor: Editor::Edit {
            rich,
            multiline: style & ES_MULTILINE != 0,
            limit,
        },
        units,
        range: start as usize..end as usize,
        writable: style & ES_READONLY == 0 && unsafe { IsWindowEnabled(hwnd).as_bool() },
    })
}

/// Fast non-invasive selection read for native Win32 Edit/RichEdit controls.
/// Always skips password fields.
pub(super) fn read_native_selection(control: isize, rich: bool) -> Option<String> {
    let hwnd = HWND(control as *mut _);
    let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) };
    if style & ES_PASSWORD != 0 || message(control, EM_GETPASSWORDCHAR, 0, 0)? != 0 {
        return None;
    }
    let doc = native_document(control, rich)?;
    if doc.range.is_empty() {
        return None;
    }
    let selected = doc.units.get(doc.range)?;
    let text = String::from_utf16(selected).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn runtime_id(element: &IUIAutomationElement) -> Option<Vec<i32>> {
    unsafe {
        let array = element.GetRuntimeId().ok()?;
        if array.is_null() {
            return None;
        }
        let result = (|| {
            if SafeArrayGetDim(array) != 1 || SafeArrayGetElemsize(array) != 4 {
                return None;
            }
            let low = SafeArrayGetLBound(array, 1).ok()?;
            let high = SafeArrayGetUBound(array, 1).ok()?;
            if !(0..64).contains(&high.checked_sub(low)?) {
                return None;
            }
            (low..=high)
                .map(|index| {
                    let mut value = 0i32;
                    SafeArrayGetElement(array, &index, (&raw mut value).cast()).ok()?;
                    Some(value)
                })
                .collect()
        })();
        let _ = SafeArrayDestroy(array);
        result
    }
}

fn browser_document(
    root: isize,
    uia: &IUIAutomation,
    element: &IUIAutomationElement,
) -> Option<(Document, IUIAutomationValuePattern)> {
    unsafe {
        if element.CurrentControlType().ok()? != UIA_EditControlTypeId
            || !element.CurrentHasKeyboardFocus().ok()?.as_bool()
        {
            return None;
        }
        let window = uia.ElementFromHandle(HWND(root as *mut _)).ok()?;
        let walker = uia.RawViewWalker().ok()?;
        let mut parent = element.clone();
        for _ in 0..64 {
            if uia.CompareElements(&parent, &window).ok()?.as_bool() {
                break;
            }
            parent = walker.GetParentElement(&parent).ok()?;
        }
        if !uia.CompareElements(&parent, &window).ok()?.as_bool() {
            return None;
        }
        let value = element
            .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
            .ok()?;
        let pattern = element
            .GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
            .ok()?;
        let selections = pattern.GetSelection().ok()?;
        if selections.Length().ok()? != 1 {
            return None;
        }
        let selection = selections.GetElement(0).ok()?;
        let document = pattern.DocumentRange().ok()?;
        let units = document.GetText((MAX_UNITS + 1) as i32).ok()?.to_vec();
        if units.len() > MAX_UNITS || units != value.CurrentValue().ok()?.as_ref() {
            return None;
        }
        document
            .MoveEndpointByRange(
                TextPatternRangeEndpoint_End,
                &selection,
                TextPatternRangeEndpoint_Start,
            )
            .ok()?;
        let prefix = document.GetText((MAX_UNITS + 1) as i32).ok()?;
        let selected = selection.GetText((MAX_UNITS + 1) as i32).ok()?;
        let range = prefix.len()..prefix.len() + selected.len();
        if !units.starts_with(&prefix) || units.get(range.clone())? != selected.as_ref() {
            return None;
        }
        Some((
            Document {
                editor: Editor::Browser(runtime_id(element)?),
                units,
                range,
                writable: element.CurrentIsEnabled().ok()?.as_bool()
                    && !value.CurrentIsReadOnly().ok()?.as_bool(),
            },
            value,
        ))
    }
}

enum DocumentProbe {
    Document(Document),
    ReadOnly,
    Fallback,
}

impl DocumentProbe {
    fn into_document(self) -> Option<Document> {
        match self {
            Self::Document(doc) => Some(doc),
            Self::ReadOnly | Self::Fallback => None,
        }
    }
}

fn document(
    root: isize,
    control: isize,
    cancelled: &CaptureCancellation,
) -> Result<Option<Document>, &'static str> {
    probe_document(root, control, cancelled).map(DocumentProbe::into_document)
}

fn probe_document(
    root: isize,
    control: isize,
    cancelled: &CaptureCancellation,
) -> Result<DocumentProbe, &'static str> {
    let mut name = [0u16; 128];
    let len = unsafe { GetClassNameW(HWND(control as *mut _), &mut name) };
    let class = String::from_utf16_lossy(&name[..len as usize]).to_ascii_lowercase();
    let rich = matches!(
        class.as_str(),
        "richedit20w" | "richedit50w" | "richeditd2dpt"
    ) || class.starts_with("windowsforms10.richedit");
    if rich || class == "edit" || class.starts_with("windowsforms10.edit.") {
        let style = unsafe { GetWindowLongW(HWND(control as *mut _), GWL_STYLE) };
        let pw_char = message(control, EM_GETPASSWORDCHAR, 0, 0);
        if pw_char.is_none()
            && platform::window_integrity_relation(root)
                == platform::IntegrityRelation::ElevatedTarget
        {
            return Err(
                "目标窗口以管理员身份运行，系统拦截了自动取词，请手动复制或以管理员身份运行 Glosyn，也可使用截图翻译快捷键。",
            );
        }
        if style & ES_PASSWORD != 0 || pw_char.ok_or(CHANGED)? != 0 {
            return Err(PASSWORD);
        }
        return Ok(
            native_document(control, rich).map_or(DocumentProbe::Fallback, DocumentProbe::Document)
        );
    }
    let browser = platform::process_executable_name(root).is_some_and(|name| {
        matches!(
            name.to_ascii_lowercase().as_str(),
            "chrome.exe" | "msedge.exe"
        )
    });
    uia_gate()
        .query(cancelled, Duration::from_millis(600), move || unsafe {
            let _com = ComGuard::init_mta()?;
            let uia: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
            let element = uia.GetFocusedElement().ok()?;
            if element.CurrentProcessId().ok()? as u32 != platform::window_process_id(root)
                || !element.CurrentIsEnabled().ok()?.as_bool()
            {
                return Some(Ok(DocumentProbe::ReadOnly));
            }
            if element.CurrentIsPassword().ok()?.as_bool() {
                return Some(Err(PASSWORD));
            }
            if browser && let Some((doc, _)) = browser_document(root, &uia, &element) {
                return Some(Ok(DocumentProbe::Document(doc)));
            }
            if let Ok(value) =
                element.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                && value
                    .CurrentIsReadOnly()
                    .ok()
                    .is_some_and(|flag| flag.as_bool())
            {
                return Some(Ok(DocumentProbe::ReadOnly));
            }
            let control_type = element.CurrentControlType().ok()?;
            let editable = control_type == UIA_EditControlTypeId
                || (control_type == UIA_DocumentControlTypeId
                    && element.CurrentIsKeyboardFocusable().ok()?.as_bool()
                    && element
                        .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                        .ok()
                        .is_some_and(|value| {
                            value
                                .CurrentIsReadOnly()
                                .is_ok_and(|readonly| !readonly.as_bool())
                        }));
            Some(Ok(if editable {
                DocumentProbe::Fallback
            } else {
                DocumentProbe::ReadOnly
            }))
        })
        .ok_or("无法核对输入框，请重新选中后再试。")?
}

pub(crate) fn capture(
    root: isize,
    owner: isize,
    epoch: Option<u64>,
    cancelled: &CaptureCancellation,
) -> Result<Captured, CaptureError> {
    let pid = platform::window_process_id(root);
    if pid == 0
        || pid == std::process::id()
        || root != platform::foreground_window()
        || cancelled.is_cancelled()
    {
        return Err(CaptureError::Cancelled);
    }
    let control = focused_control(root).ok_or(CHANGED)?;
    let probe = probe_document(root, control, cancelled)?;
    if let DocumentProbe::Document(doc) = probe {
        if root != platform::foreground_window()
            || focused_control(root) != Some(control)
            || cancelled.is_cancelled()
        {
            return Err(CaptureError::Cancelled);
        }
        let text = doc
            .units
            .get(doc.range.clone())
            .and_then(|s| String::from_utf16(s).ok())
            .filter(|s| !s.trim().is_empty())
            .ok_or("请先选中需要翻译的文字。")?;
        let exact_writable = doc.writable
            && (matches!(doc.editor, Editor::Edit { .. }) || doc.range == (0..doc.units.len()))
            && epoch == crate::trigger::foreground_epoch();
        if exact_writable {
            let target = Target {
                epoch,
                root,
                pid,
                control,
                editor: doc.editor,
                range: doc.range,
                digest: digest(&doc.units),
            };
            return Ok(Captured {
                text,
                target: Some(target),
                warning: None,
            });
        }
        if matches!(doc.editor, Editor::Browser(_))
            && doc.writable
            && epoch == crate::trigger::foreground_epoch()
        {
            let target = paste_fallback_target(root, owner, pid, control, epoch, &text);
            return Ok(Captured {
                text,
                target,
                warning: None,
            });
        }
        return Ok(Captured {
            text,
            target: None,
            warning: None,
        });
    }
    if focused_control(root) != Some(control) || root != platform::foreground_window() {
        return Err(CaptureError::Cancelled);
    }
    let captured = capture_selected_text_detailed(root, owner, cancelled)?;
    let text = captured.text;
    diagnostics::info(
        diagnostics::Category::Replacement,
        "capture_fallback_editor",
        serde_json::json!({
            "exe": platform::process_executable_name(root),
            "control_class": platform::window_class_name(control),
            "readonly": matches!(probe, DocumentProbe::ReadOnly),
        }),
    );
    let target =
        if matches!(probe, DocumentProbe::ReadOnly) || captured.warning.is_some() || has_backup() {
            None
        } else {
            paste_fallback_target(root, owner, pid, control, epoch, &text)
        };
    Ok(Captured {
        text,
        target,
        warning: captured.warning,
    })
}

fn paste_fallback_target(
    root: isize,
    owner: isize,
    pid: u32,
    control: isize,
    epoch: Option<u64>,
    text: &str,
) -> Option<Target> {
    if owner == 0 || text.trim().is_empty() {
        return None;
    }
    if platform::window_integrity_relation(root) == platform::IntegrityRelation::ElevatedTarget {
        return None;
    }
    Some(Target {
        epoch,
        root,
        pid,
        control,
        editor: Editor::PasteFallback {
            owner,
            original_text: text.to_owned(),
        },
        range: 0..0,
        digest: [0; 32],
    })
}

fn window_alive(hwnd: isize) -> bool {
    unsafe { IsWindow(Some(HWND(hwnd as *mut _))).as_bool() }
}

fn preserve_spacing(original: &str, translation: &str, newline: &str) -> String {
    let leading = &original[..original.len() - original.trim_start().len()];
    let trailing = &original[original.trim_end().len()..];
    let body = translation
        .trim()
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\n', newline);
    format!("{leading}{body}{trailing}")
}

impl Target {
    #[cfg(test)]
    pub fn browser_for_test() -> Self {
        Self {
            epoch: Some(1),
            root: 1,
            pid: 1,
            control: 1,
            editor: Editor::Browser(Vec::new()),
            range: 0..0,
            digest: [0; 32],
        }
    }

    #[cfg(test)]
    pub fn paste_fallback_for_test() -> Self {
        Self {
            epoch: Some(1),
            root: 1,
            pid: 1,
            control: 1,
            editor: Editor::PasteFallback {
                owner: 1,
                original_text: " hello\n".into(),
            },
            range: 0..0,
            digest: [0; 32],
        }
    }

    pub fn supports_direct(&self) -> bool {
        !self.is_paste_fallback()
            && self.epoch.is_some()
            && (matches!(self.editor, Editor::Edit { rich: false, .. })
                || matches!(self.editor, Editor::Edit { rich: true, .. })
                    && platform::process_executable_name(self.root)
                        .is_some_and(|name| name.eq_ignore_ascii_case("notepad.exe")))
    }

    pub fn is_paste_fallback(&self) -> bool {
        matches!(self.editor, Editor::PasteFallback { .. })
    }

    fn focused(&self) -> bool {
        platform::foreground_window() == self.root
            && platform::window_process_id(self.root) == self.pid
            && focused_control(self.root) == Some(self.control)
    }

    pub fn write(
        self,
        translation: &str,
        preview: isize,
        cancelled: &CaptureCancellation,
    ) -> Result<WriteResult, &'static str> {
        if self.is_paste_fallback() {
            let Editor::PasteFallback {
                owner,
                ref original_text,
            } = self.editor
            else {
                unreachable!("paste fallback editor");
            };
            return self.write_paste(owner, original_text, translation, preview, cancelled);
        }
        if !wait_for_input_release(Duration::from_millis(900), cancelled)
            || cancelled.is_cancelled()
        {
            return Err(CHANGED);
        }
        if preview != 0 {
            if platform::foreground_window() != preview
                || platform::window_process_id(preview) != std::process::id()
                || platform::window_process_id(self.root) != self.pid
            {
                return Err(CHANGED);
            }
            unsafe {
                let _ = SetForegroundWindow(HWND(self.root as *mut _));
            }
            for _ in 0..20 {
                if self.focused() || cancelled.is_cancelled() {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
        }
        if !self.focused() || cancelled.is_cancelled() {
            return Err(CHANGED);
        }
        if preview == 0 && self.epoch != crate::trigger::foreground_epoch() {
            return Err(CHANGED);
        }
        let mut doc = document(self.root, self.control, cancelled)?.ok_or(CHANGED)?;
        if !doc.writable
            || doc.editor != self.editor
            || doc.range != self.range
            || digest(&doc.units) != self.digest
        {
            return Err(CHANGED);
        }
        let original = String::from_utf16(&doc.units[self.range.clone()]).map_err(|_| CHANGED)?;
        let newline = match self.editor {
            Editor::Edit { rich: true, .. } => "\r",
            Editor::Edit { .. } => "\r\n",
            Editor::Browser(_) => "\n",
            Editor::PasteFallback { .. } => "\n",
        };
        if translation.trim().is_empty() || translation.contains('\0') {
            return Err("译文内容无效，请核对后复制。");
        }
        let replacement = preserve_spacing(&original, translation, newline);
        let mut units: Vec<_> = replacement.encode_utf16().collect();
        doc.units.splice(self.range.clone(), units.iter().copied());
        if doc.units.len() > MAX_UNITS {
            return Err("内容过长，请复制译文。");
        }
        if cancelled.is_cancelled()
            || keys_held()
            || !self.focused()
            || (preview == 0 && self.epoch != crate::trigger::foreground_epoch())
        {
            return Err(CHANGED);
        }
        match self.editor {
            Editor::Edit {
                multiline, limit, ..
            } => {
                if (limit > 0 && doc.units.len() > limit)
                    || (!multiline && replacement.contains(['\n', '\r']))
                {
                    return Err("译文超出输入框限制，请复制译文。");
                }
                units.push(0);
                message(self.control, EM_REPLACESEL, 1, units.as_ptr() as isize)
                    .ok_or(UNCERTAIN)?;
            }
            Editor::Browser(_) => {
                // ValuePattern writes the full field. Never rewrite unselected text.
                if doc.units != units || replacement.chars().any(char::is_control) {
                    return Err("请选中输入框中的全部单行文字，或复制译文。");
                }
                return self
                    .write_browser(replacement, cancelled)
                    .map(|()| WriteResult { warning: None });
            }
            Editor::PasteFallback { .. } => return Err(CHANGED),
        }
        if self.focused()
            && !cancelled.is_cancelled()
            && let Ok(Some(after)) = document(self.root, self.control, cancelled)
            && after.editor == self.editor
            && after.units == doc.units
        {
            return Ok(WriteResult { warning: None });
        }
        Err(UNCERTAIN)
    }

    fn write_browser(
        self,
        replacement: String,
        cancelled: &CaptureCancellation,
    ) -> Result<(), &'static str> {
        self.write_browser_value(replacement, cancelled)
    }

    fn write_paste(
        &self,
        owner: isize,
        original: &str,
        translation: &str,
        preview: isize,
        cancelled: &CaptureCancellation,
    ) -> Result<WriteResult, &'static str> {
        if preview == 0 {
            return Err("请先确认预览后再替换。");
        }
        if !wait_for_input_release(Duration::from_millis(900), cancelled)
            || cancelled.is_cancelled()
        {
            return Err(CHANGED);
        }
        if platform::foreground_window() != preview
            || platform::window_process_id(preview) != std::process::id()
            || platform::window_process_id(self.root) != self.pid
            || !window_alive(self.root)
        {
            return Err(CHANGED);
        }
        if has_backup() {
            return Err("上次剪贴板备份仍可恢复，请先选择保留哪份内容。");
        }
        let _guard = super::CLIPBOARD_CAPTURE
            .try_lock()
            .map_err(|_| "上一次剪贴板操作尚未完成，请稍后重试。")?;
        let backup = read_clipboard().map_err(|_| "无法备份剪贴板，已取消替换。")?;
        let replacement = preserve_spacing(original, translation, "\n");
        if replacement.trim().is_empty() || replacement.contains('\0') {
            return Err("译文内容无效，请核对后复制。");
        }
        if !platform::focus_window(self.root) {
            return Err(CHANGED);
        }
        let settled_epoch = crate::trigger::foreground_epoch();
        thread::sleep(Duration::from_millis(65));
        if platform::foreground_window() != self.root
            || platform::window_process_id(self.root) != self.pid
            || !window_alive(self.root)
            || settled_epoch != crate::trigger::foreground_epoch()
            || cancelled.is_cancelled()
        {
            return Err(CHANGED);
        }
        if ClipboardStamp::current().sequence != backup.sequence {
            return Err(CHANGED);
        }
        let replacement = replacement
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .replace('\n', "\r\n");
        let own_window = HWND(owner as *mut _);
        if cancelled.is_cancelled()
            || keys_held()
            || platform::foreground_window() != self.root
            || platform::window_process_id(self.root) != self.pid
        {
            return Err(CHANGED);
        }
        let stamp = match write_clipboard_text(owner, &replacement) {
            Ok(stamp) => stamp,
            Err(_) => {
                let current = ClipboardStamp::current();
                let restore = if current.sequence == backup.sequence {
                    restore_clipboard_force(&backup, own_window)
                } else if current.owner_pid == self.pid {
                    restore_clipboard(&backup, current, own_window)
                } else {
                    Err("剪贴板已被其他应用修改。".into())
                };
                if restore.is_err() {
                    let _ = keep_backup(backup, "写入译文失败，原剪贴板需要手动恢复。");
                }
                return Err("无法写入剪贴板，已取消替换。");
            }
        };
        if cancelled.is_cancelled()
            || keys_held()
            || platform::foreground_window() != self.root
            || platform::window_process_id(self.root) != self.pid
        {
            if ClipboardStamp::current() == stamp
                && restore_clipboard(&backup, stamp, own_window).is_err()
            {
                let _ = keep_backup(backup, "替换已取消，原剪贴板需要手动恢复。");
            }
            return Err(CHANGED);
        }
        if send_ctrl_key(0x56) < 4 {
            let restore_result = if ClipboardStamp::current() == stamp {
                restore_clipboard(&backup, stamp, own_window)
            } else {
                Err("剪贴板在粘贴期间发生变化，已保留最新内容。".into())
            };
            if let Err(error) = restore_result {
                let _ = keep_backup(backup, &error);
            }
            return Err("无法发送粘贴快捷键，请复制译文。");
        }
        let deadline = Instant::now() + Duration::from_millis(280);
        while Instant::now() < deadline
            && !cancelled.is_cancelled()
            && ClipboardStamp::current() == stamp
        {
            thread::sleep(Duration::from_millis(40));
        }
        if ClipboardStamp::current() != stamp {
            return Ok(WriteResult { warning: None });
        }
        if let Err(err) = restore_clipboard(&backup, stamp, own_window) {
            let warning = keep_backup(backup, &err);
            return Ok(WriteResult {
                warning: Some(warning),
            });
        }
        Ok(WriteResult { warning: None })
    }

    fn write_browser_value(
        self,
        replacement: String,
        cancelled: &CaptureCancellation,
    ) -> Result<(), &'static str> {
        let token = cancelled.clone();
        let timeout = Duration::from_millis(900);
        let deadline = Instant::now() + timeout;
        uia_gate()
            .query(cancelled, timeout, move || unsafe {
                let _com = ComGuard::init_mta()?;
                let uia: IUIAutomation =
                    CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
                let element = uia.GetFocusedElement().ok()?;
                if element.CurrentIsPassword().ok()?.as_bool() {
                    return Some(Err(PASSWORD));
                }
                let (doc, value) = browser_document(self.root, &uia, &element)?;
                if !doc.writable
                    || self.editor != doc.editor
                    || self.range != doc.range
                    || digest(&doc.units) != self.digest
                    || !self.focused()
                    || keys_held()
                    || token.is_cancelled()
                    || Instant::now() >= deadline
                {
                    return Some(Err(CHANGED));
                }
                let text = windows::core::BSTR::from(replacement.as_str());
                if value.SetValue(&text).is_err() {
                    return Some(Err(UNCERTAIN));
                }
                while Instant::now() < deadline && !token.is_cancelled() {
                    if value.CurrentValue().ok()? == text && self.focused() && !token.is_cancelled()
                    {
                        return Some(Ok(()));
                    }
                    thread::sleep(Duration::from_millis(30));
                }
                Some(Err(UNCERTAIN))
            })
            .unwrap_or(Err(UNCERTAIN))
    }
}
