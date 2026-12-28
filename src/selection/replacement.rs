//! A replacement is bound to one document revision, control and selection.
//! Only the selected text leaves this module. The paste fallback verifies the
//! selection again before sending input to the foreground window.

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
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetLastInputInfo, IsWindowEnabled, LASTINPUTINFO,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ES_MULTILINE, ES_PASSWORD, ES_READONLY, GWL_STYLE, GetWindowLongW, IsWindow, SMTO_ABORTIFHUNG,
    SendMessageTimeoutW, SetForegroundWindow, WM_GETTEXT, WM_GETTEXTLENGTH,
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

impl Captured {
    fn restrict_to_snapshot(
        mut self,
        snapshot: Option<&SelectionSnapshot>,
    ) -> Result<Self, CaptureError> {
        let Some(snapshot) = snapshot else {
            self.target = None;
            return Ok(self);
        };
        if !self
            .target
            .as_ref()
            .is_some_and(|target| snapshot.matches(target))
        {
            return Err("原选区已变化，请重新选中原文。".into());
        }
        Ok(self)
    }
}

fn capture_deferred_badge_text(
    selection: &crate::ipc::BadgeSelection,
    uia_text: Option<String>,
    clipboard_capture: impl FnOnce() -> Result<CaptureResult, CaptureError>,
) -> Result<Captured, CaptureError> {
    let captured = match uia_text {
        Some(text) => CaptureResult::from(text),
        None => clipboard_capture()?,
    };
    if !selection.matches_text(&captured.text) {
        return Err(match captured.warning {
            Some(warning) => CaptureError::RecoveryRequired(warning),
            None => "选区已变化，请重新选中原文。".into(),
        });
    }
    Ok(Captured {
        text: captured.text,
        target: None,
        warning: captured.warning,
    })
}

impl From<Captured> for CaptureResult {
    fn from(captured: Captured) -> Self {
        Self {
            text: captured.text,
            warning: captured.warning,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WriteResult {
    pub warning: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum DocumentEditor {
    Edit {
        rich: bool,
        multiline: bool,
        limit: usize,
    },
    Browser {
        runtime_id: Vec<i32>,
        multiline: bool,
    },
}

enum Editor {
    Verified(DocumentEditor),
    PasteFallback {
        owner: isize,
        original_text: String,
        source: DocumentEditor,
    },
}

impl Editor {
    fn source(&self) -> &DocumentEditor {
        match self {
            Self::Verified(source) | Self::PasteFallback { source, .. } => source,
        }
    }
}

struct Document {
    editor: DocumentEditor,
    units: Vec<u16>,
    range: Range<usize>,
    writable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct SelectionSnapshot {
    control: isize,
    editor: DocumentEditor,
    range: Range<usize>,
    digest: [u8; 32],
}

impl SelectionSnapshot {
    fn matches(&self, target: &Target) -> bool {
        self.control == target.control
            && &self.editor == target.editor.source()
            && self.range == target.range
            && self.digest == target.digest
    }
}

pub(crate) struct Target {
    epoch: Option<u64>,
    input_tick: Option<u32>,
    root: isize,
    pid: u32,
    control: isize,
    editor: Editor,
    range: Range<usize>,
    field_length: usize,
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
        editor: DocumentEditor::Edit {
            rich,
            multiline: style & ES_MULTILINE != 0,
            limit,
        },
        units,
        range: start as usize..end as usize,
        writable: style & ES_READONLY == 0 && unsafe { IsWindowEnabled(hwnd).as_bool() },
    })
}

pub(super) fn verify_native_field(control: isize) -> Result<(), &'static str> {
    let hwnd = HWND(control as *mut _);
    let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) };
    if style & ES_PASSWORD != 0 {
        return Err(PASSWORD);
    }
    match message(control, EM_GETPASSWORDCHAR, 0, 0) {
        Some(0) => Ok(()),
        Some(_) => Err(PASSWORD),
        None if platform::window_integrity_relation(control)
            == platform::IntegrityRelation::ElevatedTarget =>
        {
            Err(elevated_capture_message())
        }
        None => Err(CHANGED),
    }
}

pub(super) fn read_native_selection(control: isize, rich: bool) -> Option<String> {
    verify_native_field(control).ok()?;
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
        let multiline = element
            .CurrentAriaProperties()
            .ok()?
            .to_string()
            .split(';')
            .find_map(|property| property.strip_prefix("multiline="))?
            .parse::<bool>()
            .ok()?;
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
        if units.len() > MAX_UNITS
            || (!multiline && units.iter().any(|&unit| matches!(unit, 0x0A | 0x0D)))
            || units != value.CurrentValue().ok()?.as_ref()
        {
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
        let editor = DocumentEditor::Browser {
            runtime_id: runtime_id(element)?,
            multiline,
        };
        let writable = element.CurrentIsEnabled().ok()?.as_bool()
            && !value.CurrentIsReadOnly().ok()?.as_bool();
        if !element.CurrentHasKeyboardFocus().ok()?.as_bool() {
            return None;
        }
        Some((
            Document {
                editor,
                units,
                range,
                writable,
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

pub(super) fn native_edit_kind(control: isize) -> Option<bool> {
    let class = platform::window_class_name(control)?.to_ascii_lowercase();
    let rich = matches!(
        class.as_str(),
        "richedit20w" | "richedit50w" | "richeditd2dpt"
    ) || class.starts_with("windowsforms10.richedit");
    (rich || class == "edit" || class.starts_with("windowsforms10.edit.")).then_some(rich)
}

fn supported_browser(root: isize) -> bool {
    platform::process_executable_name(root).is_some_and(|name| {
        matches!(
            name.to_ascii_lowercase().as_str(),
            "chrome.exe" | "msedge.exe"
        )
    })
}

pub(crate) fn badge_snapshot(root: isize, text: Option<&str>) -> Option<SelectionSnapshot> {
    let control = focused_control(root)?;
    let native = text.is_some() && native_edit_kind(control).is_some();
    if platform::foreground_window() != root
        || platform::window_process_id(control) != platform::window_process_id(root)
        || (!native && !supported_browser(root))
    {
        return None;
    }
    let doc = document(root, control, &CaptureCancellation::default()).ok()??;
    let selected = String::from_utf16(doc.units.get(doc.range.clone())?).ok()?;
    let selected = selected.trim();
    if !doc.writable
        || selected.is_empty()
        || selected.chars().count() > 4_000
        || text.is_some_and(|expected| selected != expected.trim())
        || focused_control(root) != Some(control)
    {
        return None;
    }
    Some(SelectionSnapshot {
        control,
        editor: doc.editor,
        range: doc.range,
        digest: digest(&doc.units),
    })
}

fn probe_document(
    root: isize,
    control: isize,
    cancelled: &CaptureCancellation,
) -> Result<DocumentProbe, &'static str> {
    if let Some(rich) = native_edit_kind(control) {
        verify_native_field(control)?;
        return Ok(
            native_document(control, rich).map_or(DocumentProbe::Fallback, DocumentProbe::Document)
        );
    }
    let browser = supported_browser(root);
    uia_gate()
        .query(cancelled, Duration::from_millis(600), move || unsafe {
            let _com = ComGuard::init_mta()?;
            let uia: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
            let element = uia.GetFocusedElement().ok()?;
            if element.CurrentIsPassword().ok()?.as_bool() {
                return Some(Err(PASSWORD));
            }
            if element.CurrentProcessId().ok()? as u32 != platform::window_process_id(root)
                || !element.CurrentIsEnabled().ok()?.as_bool()
            {
                return Some(Ok(DocumentProbe::ReadOnly));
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
    capture_checked(root, owner, epoch, cancelled, None)
}

pub(crate) fn capture_badge(
    selection: &crate::ipc::BadgeSelection,
    owner: isize,
    cancelled: &CaptureCancellation,
) -> Result<Captured, CaptureError> {
    if !selection.is_current() || cancelled.is_cancelled() {
        return Err(CaptureError::Cancelled);
    }
    let root = selection.source_hwnd;
    if selection.snapshot.is_none() && selection.text.is_some() {
        let exe = platform::process_executable_name(root);
        let uia_text = bounded_uia_query(root, exe.as_deref(), selection.cursor, cancelled);
        return capture_deferred_badge_text(selection, uia_text, || {
            capture_checked(
                root,
                owner,
                selection.local_foreground_epoch,
                cancelled,
                None,
            )
            .map(CaptureResult::from)
        });
    }
    let snapshot = selection.snapshot.as_ref();
    capture_checked(
        root,
        owner,
        selection.local_foreground_epoch,
        cancelled,
        snapshot,
    )?
    .restrict_to_snapshot(snapshot)
}

fn capture_checked(
    root: isize,
    owner: isize,
    epoch: Option<u64>,
    cancelled: &CaptureCancellation,
    expected: Option<&SelectionSnapshot>,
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
    if expected.is_some_and(|snapshot| snapshot.control != control) {
        return Err("焦点已变化，请重新选中原文。".into());
    }
    let probe = probe_document(root, control, cancelled)?;
    if let DocumentProbe::Document(doc) = probe {
        if root != platform::foreground_window()
            || platform::window_process_id(root) != pid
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
        let target = if doc.writable
            && platform::window_process_id(control) == pid
            && epoch == crate::trigger::foreground_epoch()
        {
            let needs_paste = matches!(doc.editor, DocumentEditor::Browser { multiline, .. }
                if multiline || doc.range != (0..doc.units.len()));
            let target = Target::from_document(root, pid, control, epoch, doc);
            if needs_paste {
                target.into_paste_fallback(owner, &text)
            } else {
                Some(target)
            }
        } else {
            None
        };
        return Ok(Captured {
            text,
            target,
            warning: None,
        });
    }
    if expected.is_some()
        || focused_control(root) != Some(control)
        || root != platform::foreground_window()
    {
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
    Ok(Captured {
        text,
        target: None,
        warning: captured.warning,
    })
}

#[cfg(test)]
fn paste_fallback_target(
    root: isize,
    owner: isize,
    pid: u32,
    control: isize,
    epoch: Option<u64>,
    text: &str,
) -> Option<Target> {
    let doc = document(root, control, &CaptureCancellation::default()).ok()??;
    if !doc.writable || !doc.selection_is(text) {
        return None;
    }
    Target::from_document(root, pid, control, epoch, doc).into_paste_fallback(owner, text)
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

impl Document {
    fn selection_is(&self, text: &str) -> bool {
        self.units
            .get(self.range.clone())
            .is_some_and(|selected| selected.iter().copied().eq(text.encode_utf16()))
    }
}

impl Target {
    pub(crate) fn application_name(&self) -> Option<String> {
        platform::process_name_for_pid(self.pid)
    }

    fn from_document(
        root: isize,
        pid: u32,
        control: isize,
        epoch: Option<u64>,
        doc: Document,
    ) -> Self {
        Self {
            epoch,
            input_tick: current_input_tick(),
            root,
            pid,
            control,
            editor: Editor::Verified(doc.editor),
            range: doc.range,
            field_length: doc.units.len(),
            digest: digest(&doc.units),
        }
    }

    pub(crate) fn accept_current_input(&mut self) -> bool {
        let Some(input_tick) = current_input_tick() else {
            return false;
        };
        self.input_tick = Some(input_tick);
        true
    }

    fn into_paste_fallback(mut self, owner: isize, text: &str) -> Option<Self> {
        if owner == 0 || text.trim().is_empty() || self.range.is_empty() {
            return None;
        }
        if platform::window_integrity_relation(self.root)
            == platform::IntegrityRelation::ElevatedTarget
        {
            return None;
        }
        let Editor::Verified(source) = self.editor else {
            return None;
        };
        self.editor = Editor::PasteFallback {
            owner,
            original_text: text.to_owned(),
            source,
        };
        Some(self)
    }

    #[cfg(test)]
    pub fn browser_for_test() -> Self {
        let units: Vec<_> = "hello".encode_utf16().collect();
        Self {
            epoch: Some(1),
            input_tick: Some(1),
            root: 1,
            pid: 1,
            control: 1,
            editor: Editor::Verified(DocumentEditor::Browser {
                runtime_id: Vec::new(),
                multiline: false,
            }),
            range: 0..units.len(),
            field_length: units.len(),
            digest: digest(&units),
        }
    }

    #[cfg(test)]
    pub fn edit_for_test() -> Self {
        Self {
            editor: Editor::Verified(DocumentEditor::Edit {
                rich: false,
                multiline: true,
                limit: 32_000,
            }),
            ..Self::browser_for_test()
        }
    }

    #[cfg(test)]
    pub fn paste_fallback_for_test() -> Self {
        Self {
            epoch: Some(1),
            input_tick: Some(1),
            root: 1,
            pid: 1,
            control: 1,
            editor: Editor::PasteFallback {
                owner: 1,
                original_text: " hello\n".into(),
                source: DocumentEditor::Browser {
                    runtime_id: Vec::new(),
                    multiline: false,
                },
            },
            range: 0..0,
            field_length: 0,
            digest: [0; 32],
        }
    }

    pub fn supports_direct(&self) -> bool {
        if self.epoch.is_none() || self.input_tick.is_none() {
            return false;
        }
        match self.editor {
            Editor::Verified(DocumentEditor::Edit { rich, .. }) => {
                !rich
                    || platform::process_executable_name(self.root)
                        .is_some_and(|name| name.eq_ignore_ascii_case("notepad.exe"))
            }
            Editor::Verified(DocumentEditor::Browser {
                multiline: false, ..
            }) => self.range == (0..self.field_length),
            Editor::Verified(DocumentEditor::Browser {
                multiline: true, ..
            })
            | Editor::PasteFallback { .. } => false,
        }
    }

    pub fn is_paste_fallback(&self) -> bool {
        matches!(self.editor, Editor::PasteFallback { .. })
    }

    fn focused(&self) -> bool {
        platform::foreground_window() == self.root
            && platform::window_process_id(self.root) == self.pid
            && focused_control(self.root) == Some(self.control)
            && platform::window_process_id(self.control) == self.pid
    }

    fn matches_document(&self, doc: &Document) -> bool {
        doc.writable
            && &doc.editor == self.editor.source()
            && doc.range == self.range
            && digest(&doc.units) == self.digest
    }

    pub fn write(
        self,
        translation: &str,
        preview: isize,
        cancelled: &CaptureCancellation,
    ) -> Result<WriteResult, &'static str> {
        if let Editor::PasteFallback {
            owner,
            original_text,
            ..
        } = &self.editor
        {
            return self.write_paste(*owner, original_text, translation, preview, cancelled);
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
        if !self.input_is_unchanged() {
            return Err(CHANGED);
        }
        if preview == 0 && self.epoch != crate::trigger::foreground_epoch() {
            return Err(CHANGED);
        }
        let mut doc = document(self.root, self.control, cancelled)?.ok_or(CHANGED)?;
        if !self.matches_document(&doc) {
            return Err(CHANGED);
        }
        let original = String::from_utf16(&doc.units[self.range.clone()]).map_err(|_| CHANGED)?;
        let newline = match self.editor.source() {
            DocumentEditor::Edit { rich: true, .. } => "\r",
            DocumentEditor::Edit { .. } => "\r\n",
            DocumentEditor::Browser { .. } => "\n",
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
            || !self.input_is_unchanged()
            || (preview == 0 && self.epoch != crate::trigger::foreground_epoch())
        {
            return Err(CHANGED);
        }
        match *self.editor.source() {
            DocumentEditor::Edit {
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
            DocumentEditor::Browser { multiline, .. } => {
                // ValuePattern writes the full field. Never rewrite unselected text.
                if multiline || doc.units != units || replacement.chars().any(char::is_control) {
                    return Err("请选中输入框中的全部单行文字，或复制译文。");
                }
                return self
                    .write_browser(replacement, cancelled)
                    .map(|()| WriteResult { warning: None });
            }
        }
        if self.focused()
            && !cancelled.is_cancelled()
            && let Ok(Some(after)) = document(self.root, self.control, cancelled)
            && &after.editor == self.editor.source()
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
        if let DocumentEditor::Browser { multiline, .. } = self.editor.source()
            && replacement
                .chars()
                .any(|ch| ch.is_control() && !(*multiline && matches!(ch, '\r' | '\n')))
        {
            return Err("译文超出输入框限制，请复制译文。");
        }
        let replacement = replacement.replace("\r\n", "\n").replace('\r', "\n");
        let clipboard_text = replacement.replace('\n', "\r\n");
        if !platform::focus_window(self.root) {
            return Err(CHANGED);
        }
        thread::sleep(Duration::from_millis(65));
        let settled_epoch = crate::trigger::foreground_epoch();
        let ready = || {
            !cancelled.is_cancelled()
                && !keys_held()
                && self.input_is_unchanged()
                && self.focused()
                && settled_epoch == crate::trigger::foreground_epoch()
        };
        let verified_selection = || {
            if !ready() {
                return None;
            }
            let doc = document(self.root, self.control, cancelled).ok()??;
            (self.matches_document(&doc) && doc.selection_is(original) && ready()).then_some(doc)
        };
        let mut expected = verified_selection().ok_or(CHANGED)?;
        let inserted = match expected.editor {
            DocumentEditor::Browser { .. } => &replacement,
            DocumentEditor::Edit { .. } => &clipboard_text,
        };
        if original == inserted {
            return Ok(WriteResult { warning: None });
        }
        expected
            .units
            .splice(self.range.clone(), inserted.encode_utf16());
        if expected.units.len() > MAX_UNITS {
            return Err("内容过长，请复制译文。");
        }
        if ClipboardStamp::current().sequence != backup.sequence {
            return Err(CHANGED);
        }
        let own_window = HWND(owner as *mut _);
        let owns_clipboard = || unsafe { GetClipboardOwner().ok() } == Some(own_window);
        let stamp = match write_clipboard_text(owner, &clipboard_text) {
            Ok(_) => {
                let closed_stamp = ClipboardStamp::current();
                if closed_stamp.owner_pid != std::process::id() || !owns_clipboard() {
                    return Err("剪贴板在替换前发生变化，请复制译文。");
                }
                closed_stamp
            }
            Err(_) => {
                let current = ClipboardStamp::current();
                let restore = if current.sequence == backup.sequence {
                    restore_clipboard_force(&backup, own_window)
                } else if current.owner_pid == std::process::id() && owns_clipboard() {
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
        if verified_selection().is_none() || ClipboardStamp::current() != stamp || !owns_clipboard()
        {
            if ClipboardStamp::current() == stamp
                && restore_clipboard(&backup, stamp, own_window).is_err()
            {
                let _ = keep_backup(backup, "替换已取消，原剪贴板需要手动恢复。");
            }
            return Err(CHANGED);
        }
        let sent = send_ctrl_key(0x56);
        if sent < 2 {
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
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            thread::sleep(Duration::from_millis(40));
            if self.focused()
                && !cancelled.is_cancelled()
                && self.input_is_unchanged()
                && let Ok(Some(after)) = document(self.root, self.control, cancelled)
                && after.editor == expected.editor
                && after.units == expected.units
            {
                break;
            }
            if Instant::now() >= deadline || cancelled.is_cancelled() || !self.focused() {
                if ClipboardStamp::current() == stamp {
                    keep_backup(backup, UNCERTAIN);
                }
                return Err(UNCERTAIN);
            }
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
                if !self.matches_document(&doc)
                    || !self.focused()
                    || keys_held()
                    || !self.input_is_unchanged()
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
                    if value.CurrentValue().ok()? == text && !token.is_cancelled() {
                        return Some(Ok(()));
                    }
                    thread::sleep(Duration::from_millis(30));
                }
                Some(Err(UNCERTAIN))
            })
            .unwrap_or(Err(UNCERTAIN))
    }

    fn input_is_unchanged(&self) -> bool {
        self.input_tick.is_some() && self.input_tick == current_input_tick()
    }
}

fn current_input_tick() -> Option<u32> {
    let mut input = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    unsafe { GetLastInputInfo(&mut input) }
        .as_bool()
        .then_some(input.dwTime)
}

#[cfg(test)]
fn input_tick_matches(captured: Option<u32>, current: Option<u32>) -> bool {
    captured.is_some() && captured == current
}
