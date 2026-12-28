use super::*;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command};
use windows::Win32::UI::Controls::{EM_GETPASSWORDCHAR, EM_SETREADONLY, EM_SETSEL, EM_UNDO};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DispatchMessageW, FindWindowW, GetWindowTextW, MSG, PM_REMOVE, PeekMessageW,
    SW_SHOW, ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WM_CLOSE, WS_OVERLAPPEDWINDOW,
};

const SAMPLE: &str = "left  hello  right hello";

#[test]
fn replacement_preserves_whitespace_and_newlines() {
    assert_eq!(
        preserve_spacing(" \t hello \r\n", " 你好\n世界 ", "\r\n"),
        " \t 你好\r\n世界 \r\n"
    );
    assert_eq!(
        preserve_spacing("\nhello\t", " first\r\nsecond ", "\n"),
        "\nfirst\nsecond\t"
    );
}

#[test]
fn native_selection_snapshot_rejects_identical_text_at_another_position_and_read_only_controls() {
    use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    use windows::Win32::UI::Controls::EM_SETPASSWORDCHAR;
    use windows::core::w;

    let Some(_clipboard) = crate::selection::isolated_clipboard() else {
        return;
    };
    let station_stamp = ClipboardStamp::current();
    let _rich_edit =
        unsafe { LoadLibraryExW(w!("Msftedit.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }.unwrap();
    let token = CaptureCancellation::default();
    for (class, rich) in [(w!("EDIT"), false), (w!("RICHEDIT50W"), true)] {
        let editor = TestWindow::new(class, w!("hello hello"));
        let control = editor.0;
        message(control, EM_SETSEL, 0, 5).unwrap();
        assert_eq!(native_edit_kind(control), Some(rich));
        assert_eq!(
            read_native_selection(control, rich).as_deref(),
            Some("hello")
        );
        let selected = document(control, control, &token).unwrap().unwrap();
        let target = Target::from_document(control, std::process::id(), control, Some(1), selected);
        let snapshot = SelectionSnapshot {
            editor: target.editor.source().clone(),
            control,
            range: target.range.clone(),
            digest: target.digest,
        };
        assert!(snapshot.matches(&target));
        assert_eq!(target.supports_direct(), !rich);
        let capture = |target| Captured {
            text: "hello".into(),
            target: Some(target),
            warning: None,
        };
        let target = capture(target)
            .restrict_to_snapshot(Some(&snapshot))
            .unwrap()
            .target
            .unwrap();
        message(control, EM_SETSEL, 6, 11).unwrap();
        let moved = document(control, control, &token).unwrap().unwrap();
        assert!(moved.selection_is("hello"));
        assert!(!target.matches_document(&moved));
        let moved = Target::from_document(control, std::process::id(), control, Some(1), moved);
        assert!(!snapshot.matches(&moved));
        assert!(
            capture(moved)
                .restrict_to_snapshot(Some(&snapshot))
                .is_err()
        );
        message(control, EM_SETSEL, 0, 5).unwrap();
        message(control, EM_SETREADONLY, 1, 0).unwrap();
        let locked = document(control, control, &token).unwrap().unwrap();
        assert!(!locked.writable);
        assert!(!target.matches_document(&locked));
        if !rich {
            message(control, EM_SETPASSWORDCHAR, b'*' as usize, 0).unwrap();
            assert!(read_native_selection(control, false).is_none());
            assert!(matches!(
                probe_document(control, control, &token),
                Err(PASSWORD)
            ));
        }
    }
    assert_eq!(station_stamp, ClipboardStamp::current());
}

#[test]
fn toolbar_deferred_capture_cannot_upgrade_to_a_writable_target() {
    let captured = Captured {
        text: "new selection".into(),
        target: Some(Target::edit_for_test()),
        warning: Some("保留剪贴板备份".into()),
    }
    .restrict_to_snapshot(None)
    .unwrap();
    assert!(captured.target.is_none());
    assert_eq!(captured.text, "new selection");
    assert_eq!(captured.warning.as_deref(), Some("保留剪贴板备份"));
}

#[test]
fn deferred_badge_capture_uses_clipboard_when_uia_cannot_reread_selection() {
    let selection = crate::ipc::BadgeSelection::new(42, Some("selected text".into()));
    let mut clipboard_reads = 0;
    let captured = capture_deferred_badge_text(&selection, None, || {
        clipboard_reads += 1;
        Ok(CaptureResult {
            text: "selected text".into(),
            warning: Some("clipboard restored".into()),
        })
    });

    assert_eq!(clipboard_reads, 1);
    let captured = captured.unwrap();
    assert_eq!(captured.text, "selected text");
    assert!(captured.target.is_none());
    assert_eq!(captured.warning.as_deref(), Some("clipboard restored"));
}

#[test]
fn changed_deferred_selection_preserves_recovery() {
    let selection = crate::ipc::BadgeSelection::new(42, Some("selected text".into()));
    let result = capture_deferred_badge_text(&selection, None, || {
        Ok(CaptureResult {
            text: "different text".into(),
            warning: Some("backup pending".into()),
        })
    });
    assert!(
        matches!(result, Err(CaptureError::RecoveryRequired(message)) if message == "backup pending")
    );
}

#[test]
fn deferred_badge_capture_rejects_a_mismatched_uia_selection() {
    let selection = crate::ipc::BadgeSelection::new(42, Some("selected text".into()));
    let mut clipboard_reads = 0;
    let error = match capture_deferred_badge_text(&selection, Some("changed text".into()), || {
        clipboard_reads += 1;
        Ok(CaptureResult::from("selected text"))
    }) {
        Err(error) => error,
        Ok(_) => panic!("a changed selection must be rejected"),
    };

    assert_eq!(clipboard_reads, 0);
    assert_eq!(error, CaptureError::from("选区已变化，请重新选中原文。"));
}

#[test]
fn isolated_native_editor_rejects_write_without_foreground_focus() {
    use windows::core::w;
    let Some(_clipboard) = crate::selection::isolated_clipboard() else {
        return;
    };
    let editor = TestWindow::new(w!("EDIT"), w!("hello hello"));
    let control = editor.0;
    let token = CaptureCancellation::default();
    let stamp = ClipboardStamp::current();
    assert_ne!(platform::foreground_window(), control);
    message(control, EM_SETSEL, 0, 5).unwrap();
    let selected = document(control, control, &token).unwrap().unwrap();
    let target = Target::from_document(
        control,
        std::process::id(),
        control,
        crate::trigger::foreground_epoch(),
        selected,
    );
    assert!(badge_snapshot(control, Some("hello")).is_none());
    assert_eq!(target.write("wrong", 0, &token), Err(CHANGED));
    assert_eq!(native_text(control, false), "hello hello");
    assert_eq!(stamp, ClipboardStamp::current());
}

#[test]
fn paste_fallback_never_supports_direct_write() {
    let target = Target::paste_fallback_for_test();
    assert!(target.is_paste_fallback());
    assert!(!target.supports_direct());
    let token = CaptureCancellation::default();
    let error = target.write("你好", 0, &token).unwrap_err();
    assert!(error.contains("预览"));
}

#[test]
fn browser_direct_write_requires_a_single_line_full_field_selection() {
    let full_field = Target::browser_for_test();
    assert!(full_field.supports_direct());

    let mut partial = Target::browser_for_test();
    partial.range = 1..4;
    assert!(!partial.supports_direct());

    let multiline = Target {
        editor: Editor::Verified(DocumentEditor::Browser {
            runtime_id: Vec::new(),
            multiline: true,
        }),
        ..full_field
    };
    assert!(!multiline.supports_direct());
}

#[test]
fn replacement_input_guard_rejects_missing_or_changed_input_ticks() {
    assert!(input_tick_matches(Some(12), Some(12)));
    assert!(!input_tick_matches(Some(12), Some(13)));
    assert!(!input_tick_matches(Some(12), None));
    assert!(!input_tick_matches(None, None));
}

#[test]
fn accept_current_input_refreshes_a_stale_tick() {
    let Some(current) = current_input_tick() else {
        return;
    };
    let stale = current.wrapping_sub(1);
    let mut target = Target::browser_for_test();
    target.input_tick = Some(stale);
    assert!(!target.input_is_unchanged());
    assert!(target.accept_current_input());
    assert_ne!(target.input_tick, Some(stale));
    assert!(target.input_tick.is_some());
}

struct Fixture(Child);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_window(pid: u32, title: &str) -> (isize, isize) {
    let deadline = Instant::now() + Duration::from_secs(12);
    let title_w = windows::core::HSTRING::from(title);
    loop {
        let root = platform::foreground_window();
        if pid != 0
            && platform::window_process_id(root) != pid
            && let Ok(fixture) = unsafe { FindWindowW(None, &title_w) }
            && platform::window_process_id(fixture.0 as isize) == pid
        {
            platform::focus_window(fixture.0 as isize);
        }
        let mut name = [0u16; 256];
        let size = unsafe { GetWindowTextW(HWND(root as *mut _), &mut name) };
        if (pid == 0 || platform::window_process_id(root) == pid)
            && String::from_utf16_lossy(&name[..size as usize]).contains(title)
            && let Some(control) = focused_control(root)
            && (control != root || title.starts_with("glosyn-"))
        {
            return (root, control);
        }
        assert!(
            Instant::now() < deadline,
            "fixture did not acquire focus (pid matches: {}, title matches: {}, focused: {})",
            platform::window_process_id(root) == pid,
            String::from_utf16_lossy(&name[..size as usize]).contains(title),
            focused_control(root).is_some()
        );
        thread::sleep(Duration::from_millis(30));
    }
}

fn native_text(control: isize, rich: bool) -> String {
    String::from_utf16(&native_document(control, rich).unwrap().units).unwrap()
}

pub(crate) struct TestEditor {
    _process: Fixture,
    pub root: isize,
    control: isize,
}

impl TestEditor {
    pub fn new(text: &str, password: bool) -> Self {
        let title = format!("Glosyn replacement {}", uuid::Uuid::new_v4());
        let fixture = Fixture(
            Command::new("powershell.exe")
                .creation_flags(0x0800_0000)
                .args([
                    "-NoProfile",
                    "-STA",
                    "-Command",
                    r#"
        Add-Type -AssemblyName System.Windows.Forms
        $form = New-Object System.Windows.Forms.Form
        $box = New-Object System.Windows.Forms.TextBox
        $box.Multiline = $env:GLOSYN_PASSWORD -eq '0'
        if (!$box.Multiline) { $box.PasswordChar = '*' }
        $box.Dock = 'Fill'
        $box.Text = $env:GLOSYN_SAMPLE
        $form.Controls.Add($box)
        $form.Add_Shown({ $form.Activate(); [void]$box.Focus(); $form.Text = $env:GLOSYN_TITLE })
        $form.Add_Activated({ [void]$box.Focus() })
        [void]$form.ShowDialog()
        "#,
                ])
                .env("GLOSYN_TITLE", &title)
                .env("GLOSYN_SAMPLE", text)
                .env("GLOSYN_PASSWORD", if password { "1" } else { "0" })
                .spawn()
                .unwrap(),
        );
        let (root, control) = wait_window(fixture.0.id(), &title);
        Self {
            _process: fixture,
            root,
            control,
        }
    }

    pub fn select(&self, start: usize, end: isize) {
        message(self.control, EM_SETSEL, start, end).unwrap();
    }

    pub fn text(&self) -> String {
        native_text(self.control, false)
    }

    pub fn undo(&self) {
        assert_ne!(message(self.control, EM_UNDO, 0, 0), Some(0));
    }

    pub fn focused(&self) -> bool {
        focused_control(self.root) == Some(self.control)
    }
}

struct TestWindow(isize);

impl TestWindow {
    fn new(class: windows::core::PCWSTR, title: windows::core::PCWSTR) -> Self {
        let window = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                title,
                WS_OVERLAPPEDWINDOW,
                80,
                80,
                320,
                120,
                None,
                None,
                None,
                None,
            )
        }
        .expect("create a hidden test window");
        Self(window.0 as isize)
    }

    fn preview() -> Self {
        Self::new(
            windows::core::w!("STATIC"),
            windows::core::w!("glosyn-paste-preview"),
        )
    }

    fn confirm(
        &self,
        target: Target,
        translation: &'static str,
    ) -> Result<WriteResult, &'static str> {
        unsafe {
            let _ = ShowWindow(HWND(self.0 as *mut _), SW_SHOW);
        }
        assert_eq!(
            wait_window(std::process::id(), "glosyn-paste-preview").0,
            self.0
        );
        let hwnd = self.0;
        let (finished, completion) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let result = target.write(translation, hwnd, &CaptureCancellation::default());
            finished.send(result).unwrap();
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            unsafe {
                let mut message = MSG::default();
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
            match completion.recv_timeout(Duration::from_millis(15)) {
                Ok(result) => return result,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    assert!(Instant::now() < deadline, "paste confirmation timed out");
                }
                Err(error) => panic!("paste confirmation did not finish: {error}"),
            }
        }
    }
}

impl Drop for TestWindow {
    fn drop(&mut self) {
        platform::destroy_window(self.0);
    }
}

#[test]
fn paste_fallback_target_keeps_the_captured_selection() {
    let owner = TestWindow::preview();
    let editor = TestWindow::new(windows::core::w!("EDIT"), windows::core::w!("hello hello"));
    message(editor.0, EM_SETSEL, 6, 11).unwrap();

    let original = read_native_selection(editor.0, false).unwrap();
    assert_eq!(original, "hello");
    let target = paste_fallback_target(
        editor.0,
        owner.0,
        std::process::id(),
        editor.0,
        None,
        &original,
    )
    .expect("capture the original selection for clipboard paste");
    assert!(matches!(
        &target.editor,
        Editor::PasteFallback { original_text, .. } if original_text == "hello"
    ));
    assert_eq!(target.range, 6..11);
}

fn capture_native_selection_as_paste_fallback(editor: &TestEditor, owner: isize) -> Target {
    editor.select(6, 11);
    let token = CaptureCancellation::default();
    let epoch = crate::trigger::foreground_epoch();
    let selected = capture(editor.root, owner, epoch, &token).unwrap();
    assert_eq!(selected.text, "hello");
    paste_fallback_target(
        editor.root,
        owner,
        platform::window_process_id(editor.root),
        editor.control,
        epoch,
        &selected.text,
    )
    .expect("capture the clipboard paste target")
}

#[test]
#[ignore = "opens an isolated Chromium profile and uses the system clipboard"]
fn paste_fallback_pastes_the_unchanged_selection() {
    check_browser_badge_paste(false, "你好", "left  你好  right hello");
}

#[test]
#[ignore = "opens an isolated Chromium textarea and uses the system clipboard"]
fn toolbar_pastes_only_the_selected_text_in_a_multiline_browser_field() {
    check_browser_badge_paste(true, "第一行\n第二行", "left  第一行\n第二行\nright hello");
}

fn check_browser_badge_paste(multiline: bool, replacement: &'static str, expected: &str) {
    let preview = TestWindow::preview();
    let dir = tempfile::tempdir().unwrap();
    let token = CaptureCancellation::default();
    let (browser, root, control) = browser_with_selection(dir.path(), 6..11, multiline, &token);
    let _clipboard = super::super::preserve_clipboard_for_test(browser.0.id());
    let point = crate::screen::cursor_position().unwrap();
    let text = capture_via_uia_at_point(root, point);
    let badge = crate::ipc::BadgeSelection::at_point(root, text, point, point);
    assert!(badge.is_current());
    assert!(badge.snapshot.is_some());
    let selected = capture_badge(&badge, preview.0, &token).unwrap();
    assert_eq!(selected.text, "hello");
    let target = selected
        .target
        .expect("capture the partial browser selection");
    assert!(target.is_paste_fallback());

    write_clipboard_text(preview.0, "clipboard before paste").unwrap();
    assert_eq!(
        preview.confirm(target, replacement),
        Ok(WriteResult { warning: None })
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    let actual = loop {
        let doc = document(root, control, &token).unwrap().unwrap();
        let text = String::from_utf16(&doc.units).unwrap();
        if text == expected || Instant::now() >= deadline {
            break text;
        }
        thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(actual, expected);
    assert_eq!(
        arboard::Clipboard::new().unwrap().get_text().unwrap(),
        "clipboard before paste"
    );
}

#[test]
#[ignore = "opens isolated Windows editors and uses the system clipboard"]
fn paste_fallback_rejects_the_same_text_at_a_different_position() {
    let preview = TestWindow::preview();
    let editor = TestEditor::new(SAMPLE, false);
    let _clipboard = super::super::preserve_clipboard_for_test(editor._process.0.id());
    let target = capture_native_selection_as_paste_fallback(&editor, preview.0);
    editor.select(19, 24);
    assert_eq!(
        native_document(editor.control, false).unwrap().range,
        19..24
    );
    let clipboard = ClipboardStamp::current();
    assert_eq!(preview.confirm(target, "误写"), Err(CHANGED));
    assert_eq!(editor.text(), SAMPLE);
    assert_eq!(ClipboardStamp::current(), clipboard);
}

#[test]
#[ignore = "opens isolated Windows editors and uses the system clipboard"]
fn paste_fallback_rejects_changed_text_at_the_same_position() {
    let preview = TestWindow::preview();
    let editor = TestEditor::new(SAMPLE, false);
    let _clipboard = super::super::preserve_clipboard_for_test(editor._process.0.id());
    let target = capture_native_selection_as_paste_fallback(&editor, preview.0);
    let changed_text = windows::core::w!("world");
    message(
        editor.control,
        EM_REPLACESEL,
        1,
        changed_text.as_ptr() as isize,
    )
    .unwrap();
    editor.select(6, 11);
    assert_eq!(editor.text(), "left  world  right hello");
    let clipboard = ClipboardStamp::current();
    assert_eq!(preview.confirm(target, "误写"), Err(CHANGED));
    assert_eq!(editor.text(), "left  world  right hello");
    assert_eq!(ClipboardStamp::current(), clipboard);
}

#[test]
#[ignore = "opens an isolated Windows Forms editor"]
fn native_replacement_checks_selection_and_undo() {
    let editor = TestEditor::new(SAMPLE, false);
    let (root, control) = (editor.root, editor.control);
    let token = CaptureCancellation::default();
    let read = || capture(root, 0, crate::trigger::foreground_epoch(), &token);
    let stamp = ClipboardStamp::current();
    editor.select(6, 11);
    let old = read().unwrap().target.unwrap();
    editor.select(19, 24);
    assert_eq!(old.write("误写", 0, &token), Err(CHANGED));
    assert_eq!(native_text(control, false), SAMPLE);
    let cancelled = CaptureCancellation::default();
    cancelled.cancel();
    assert_eq!(
        read().unwrap().target.unwrap().write("误写", 0, &cancelled),
        Err(CHANGED)
    );
    let old = read().unwrap().target.unwrap();
    message(control, EM_SETREADONLY, 1, 0).unwrap();
    assert!(read().unwrap().target.is_none());
    assert_eq!(old.write("误写", 0, &token), Err(CHANGED));
    message(control, EM_SETREADONLY, 0, 0).unwrap();
    editor.select(4, 13);
    let current = read().unwrap();
    assert_eq!(current.text, "  hello  ");
    current
        .target
        .unwrap()
        .write("你好\n世界", 0, &token)
        .unwrap();
    assert_eq!(editor.text(), "left  你好\r\n世界  right hello");
    editor.undo();
    assert_eq!(editor.text(), SAMPLE);
    let private = TestEditor::new(SAMPLE, true);
    private.select(0, -1);
    assert_eq!(message(private.control, EM_GETPASSWORDCHAR, 0, 0), Some(42));
    assert!(
        matches!(capture(private.root, 0, None, &token), Err(CaptureError::Failed(error)) if error == PASSWORD)
    );
    assert_eq!(ClipboardStamp::current(), stamp);
}

#[test]
#[ignore = "opens a temporary file in Windows Notepad"]
fn notepad_replacement_and_undo() {
    let dir = tempfile::tempdir().unwrap();
    let name = format!("glosyn-{}", uuid::Uuid::new_v4());
    let path = dir.path().join(format!("{name}.txt"));
    std::fs::write(&path, SAMPLE).unwrap();
    let mut child = Command::new("notepad.exe").arg(&path).spawn().unwrap();
    let (root, control) = wait_window(0, &name);
    assert!(
        platform::process_executable_name(root)
            .unwrap()
            .eq_ignore_ascii_case("notepad.exe")
    );
    assert_eq!(native_text(control, true), SAMPLE);
    let token = CaptureCancellation::default();
    let stamp = ClipboardStamp::current();
    assert!(platform::window_class_name(control).is_some());
    message(control, EM_SETSEL, 6, 11).unwrap();
    let selected = capture(root, 0, None, &token).unwrap();
    assert_eq!(selected.text, "hello");
    let result = selected
        .target
        .expect("Notepad editable selection")
        .write("你好", 0, &token);
    let replaced = native_text(control, true);
    if replaced != SAMPLE {
        message(control, EM_UNDO, 0, 0).unwrap();
    }
    assert_eq!(native_text(control, true), SAMPLE);
    assert_eq!(ClipboardStamp::current(), stamp);
    if focused_control(root) == Some(control) {
        message(root, WM_CLOSE, 0, 0);
    }
    let _ = child.try_wait();
    result.unwrap();
    assert_eq!(replaced, "left  你好  right hello");
}

fn browser_with_selection(
    dir: &std::path::Path,
    range: Range<usize>,
    multiline: bool,
    token: &CaptureCancellation,
) -> (Fixture, isize, isize) {
    let path = dir.join("field.html");
    let name = format!("glosyn-{}", uuid::Uuid::new_v4());
    let editor = if multiline {
        "<textarea autofocus>left  hello\nright hello</textarea>".to_owned()
    } else {
        format!(r#"<input autofocus value="{SAMPLE}">"#)
    };
    std::fs::write(
        &path,
        format!(
            r#"<!doctype html><meta charset=utf-8><title>{name}</title>{editor}<input value="untouched"><script>
                const field = document.querySelector('[autofocus]');
                field.focus();
                field.setSelectionRange({}, {});
                if (field.tagName === 'TEXTAREA') {{
                    field.onkeydown = event => {{
                        if (!event.ctrlKey || event.key.toLowerCase() !== 'v') return;
                        const resume = performance.now() + 450;
                        while (performance.now() < resume) {{}}
                    }};
                }}
                field.oninput = () => {{ if (field.nextElementSibling.value !== 'untouched') document.title = 'wrong field' }};
            </script>"#,
            range.start, range.end,
        ),
    )
    .unwrap();
    let exe = std::env::var("GLOSYN_TEST_BROWSER")
        .unwrap_or_else(|_| r"C:\Program Files\Google\Chrome\Application\chrome.exe".to_owned());
    let fixture = Fixture(
        Command::new(exe)
            .arg(format!("--user-data-dir={}", dir.join("profile").display()))
            .args([
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-background-networking",
                "--force-renderer-accessibility",
            ])
            .arg(format!(
                "--app=file:///{}",
                path.display().to_string().replace('\\', "/")
            ))
            .spawn()
            .unwrap(),
    );
    let (root, control) = wait_window(fixture.0.id(), &name);
    let start = Instant::now();
    loop {
        if document(root, control, token).is_ok_and(|doc| doc.is_some_and(|doc| doc.range == range))
        {
            return (fixture, root, control);
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "browser did not expose the selected field"
        );
        thread::sleep(Duration::from_millis(80));
    }
}

#[test]
#[ignore = "opens an isolated Chromium profile with a single test field"]
fn browser_replacement_targets_only_a_verified_field() {
    let dir = tempfile::tempdir().unwrap();
    let token = CaptureCancellation::default();
    let (_browser, root, control) =
        browser_with_selection(dir.path(), 0..SAMPLE.len(), false, &token);
    let stamp = ClipboardStamp::current();
    let selected = capture(root, 0, None, &token).unwrap();
    assert_eq!(selected.text, SAMPLE);
    let target = selected.target.expect("browser selection must be editable");
    assert!(!target.supports_direct());
    target.write("已翻译", 0, &token).unwrap();
    let actual = document(root, control, &token).unwrap().unwrap();
    assert_eq!(String::from_utf16(&actual.units).unwrap(), "已翻译");
    assert_eq!(ClipboardStamp::current(), stamp);
    message(root, WM_CLOSE, 0, 0);
    thread::sleep(Duration::from_millis(250));
}
