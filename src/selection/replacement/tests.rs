use super::*;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command};
use windows::Win32::UI::Controls::{EM_GETPASSWORDCHAR, EM_SETREADONLY, EM_SETSEL, EM_UNDO};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetWindowTextW, WM_CLOSE};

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
fn paste_fallback_never_supports_direct_write() {
    let target = Target::paste_fallback_for_test();
    assert!(target.is_paste_fallback());
    assert!(!target.supports_direct());
    let token = CaptureCancellation::default();
    let error = target.write("你好", 0, &token).unwrap_err();
    assert!(error.contains("预览"));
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
        $form.Text = $env:GLOSYN_TITLE
        $box = New-Object System.Windows.Forms.TextBox
        $box.Multiline = $env:GLOSYN_PASSWORD -eq '0'
        if (!$box.Multiline) { $box.PasswordChar = '*' }
        $box.Dock = 'Fill'
        $box.Text = $env:GLOSYN_SAMPLE
        $form.Controls.Add($box)
        $form.Add_Shown({ $form.Activate(); [void]$box.Focus() })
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
    let mut class = [0u16; 128];
    let len = unsafe { GetClassNameW(HWND(control as *mut _), &mut class) };
    assert!(len > 0);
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

#[test]
#[ignore = "opens an isolated Chromium profile with a single test field"]
fn browser_replacement_targets_only_a_verified_field() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("field.html");
    let name = format!("glosyn-{}", uuid::Uuid::new_v4());
    std::fs::write(&path, format!(r#"<!doctype html><meta charset=utf-8><title>{name}</title><input autofocus value="{SAMPLE}"><input value="untouched"><script>
        const field=document.querySelector('input'); field.focus(); field.select();
        field.oninput=()=>{{ if (field.nextElementSibling.value!=='untouched') document.title='wrong field' }}
    </script>"#)).unwrap();
    let exe = std::env::var("GLOSYN_TEST_BROWSER")
        .unwrap_or_else(|_| r"C:\Program Files\Google\Chrome\Application\chrome.exe".to_owned());
    let fixture = Fixture(
        Command::new(exe)
            .arg(format!(
                "--user-data-dir={}",
                dir.path().join("profile").display()
            ))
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
    let token = CaptureCancellation::default();
    let stamp = ClipboardStamp::current();
    let start = Instant::now();
    loop {
        if document(root, control, &token)
            .is_ok_and(|doc| doc.is_some_and(|d| d.range == (0..SAMPLE.len())))
        {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "browser did not expose the selected field"
        );
        thread::sleep(Duration::from_millis(80));
    }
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
