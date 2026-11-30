//! Windows-specific helpers shared by the application shell.

use std::io;

/// Register or remove the current executable from the user's Run key.
pub fn set_autostart(enabled: bool) -> io::Result<()> {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (key, _) = hkcu.create_subkey(r"Software\Microsoft\Windows\CurrentVersion\Run")?;
    if enabled {
        let exe = std::env::current_exe()?;
        let command = format!("\"{}\" --hidden", exe.display());
        key.set_value("glosyn", &command)?;
    } else {
        match key.delete_value("glosyn") {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

/// Whether Windows apps should use their dark appearance.
pub fn is_dark_mode() -> bool {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;

    let key = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    match key.and_then(|key| key.get_value::<u32, _>("AppsUseLightTheme")) {
        Ok(light) => light == 0,
        Err(_) => true,
    }
}

/// Whether the Windows shell / taskbar uses dark appearance (independent of app theme).
pub fn is_system_dark_mode() -> bool {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;

    let key = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    match key.and_then(|key| key.get_value::<u32, _>("SystemUsesLightTheme")) {
        Ok(light) => light == 0,
        Err(_) => true,
    }
}

/// Read the active Windows system HTTP proxy from Internet Settings, if enabled
/// and no explicit proxy environment variable overrides it.
pub fn system_proxy_url() -> Option<String> {
    for var in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        if std::env::var(var).is_ok_and(|v| !v.trim().is_empty()) {
            return None;
        }
    }
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;

    let key = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings")
        .ok()?;
    let enabled: u32 = key.get_value("ProxyEnable").ok()?;
    if enabled == 0 {
        return None;
    }
    let raw: String = key.get_value("ProxyServer").ok()?;
    parse_windows_proxy(&raw)
}

fn parse_windows_proxy(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let chosen = if raw.contains('=') {
        let mut https = None;
        let mut http = None;
        for part in raw.split(';') {
            if let Some((scheme, addr)) = part.split_once('=') {
                let addr = addr.trim();
                if addr.is_empty() {
                    continue;
                }
                match scheme.trim().to_ascii_lowercase().as_str() {
                    "https" => https = Some(addr),
                    "http" => http = Some(addr),
                    _ => {}
                }
            }
        }
        https.or(http)?
    } else {
        raw
    };
    if chosen.starts_with("http://") || chosen.starts_with("https://") {
        Some(chosen.to_string())
    } else if chosen.contains("://") {
        None
    } else {
        Some(format!("http://{chosen}"))
    }
}

const WAKEUP_BUBBLE_EVENT: &str = "Local\\GlosynWakeupBubble\0";
const WAKEUP_SETTINGS_EVENT: &str = "Local\\GlosynWakeupSettings\0";

/// Signal an already-running Glosyn instance to show its window.
pub fn signal_existing_instance(open_settings: bool) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent};
    use windows::core::PCWSTR;

    let name = if open_settings {
        WAKEUP_SETTINGS_EVENT
    } else {
        WAKEUP_BUBBLE_EVENT
    };
    let wide: Vec<u16> = name.encode_utf16().collect();
    unsafe {
        if let Ok(handle) = OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(wide.as_ptr())) {
            let _ = SetEvent(handle);
            let _ = CloseHandle(handle);
        }
    }
}

/// Spawn a background listener that wakes the app whenever a second instance
/// is launched. Calls `on_wake(open_settings)` on each signal.
pub fn spawn_wakeup_listener(on_wake: impl Fn(bool) + Send + 'static) {
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForMultipleObjects};
    use windows::core::PCWSTR;

    std::thread::spawn(move || {
        let bubble_name: Vec<u16> = WAKEUP_BUBBLE_EVENT.encode_utf16().collect();
        let settings_name: Vec<u16> = WAKEUP_SETTINGS_EVENT.encode_utf16().collect();
        unsafe {
            let Ok(bubble_ev) = CreateEventW(None, false, false, PCWSTR(bubble_name.as_ptr()))
            else {
                return;
            };
            let Ok(settings_ev) = CreateEventW(None, false, false, PCWSTR(settings_name.as_ptr()))
            else {
                let _ = CloseHandle(bubble_ev);
                return;
            };
            let handles = [bubble_ev, settings_ev];
            loop {
                let wait = WaitForMultipleObjects(&handles, false, INFINITE);
                if wait == WAIT_OBJECT_0 {
                    on_wake(false);
                } else if wait.0 == WAIT_OBJECT_0.0 + 1 {
                    on_wake(true);
                } else {
                    break;
                }
            }
            let _ = CloseHandle(bubble_ev);
            let _ = CloseHandle(settings_ev);
        }
    });
}

static INSTANCE_MUTEX: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// Keep a second process from adding a duplicate tray icon and hotkeys. The
/// named mutex handle is intentionally kept alive until shutdown or self-update.
pub fn ensure_single_instance() -> bool {
    use std::sync::atomic::Ordering;
    use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::core::PCWSTR;

    let name: Vec<u16> = "Local\\GlosynSingleInstance\0".encode_utf16().collect();
    unsafe {
        match CreateMutexW(None, true, PCWSTR(name.as_ptr())) {
            Ok(handle) => {
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    let _ = CloseHandle(handle);
                    false
                } else {
                    INSTANCE_MUTEX.store(handle.0 as isize, Ordering::SeqCst);
                    true
                }
            }
            Err(_) => true,
        }
    }
}

/// Wait up to `timeout_ms` for a previous Glosyn process to terminate during
/// an in-place self-update handoff.
pub fn wait_for_process_exit(pid: u32, timeout_ms: u32) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };

    if pid == 0 || pid == std::process::id() {
        return;
    }
    unsafe {
        if let Ok(handle) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            let _ = WaitForSingleObject(handle, timeout_ms);
            let _ = CloseHandle(handle);
        }
    }
}

/// HWND of Glosyn's main viewport, verified against the current process ID so
/// unrelated windows sharing the "Glosyn" title are never targeted.
pub fn main_window() -> isize {
    use std::sync::atomic::{AtomicIsize, Ordering};
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsWindow,
    };
    use windows::core::BOOL;

    static CACHED_HWND: AtomicIsize = AtomicIsize::new(0);
    let cached = CACHED_HWND.load(Ordering::Relaxed);
    if cached != 0 && unsafe { IsWindow(Some(HWND(cached as *mut core::ffi::c_void))).as_bool() } {
        return cached;
    }

    struct SearchState {
        pid: u32,
        found: isize,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let state = unsafe { &mut *(lparam.0 as *mut SearchState) };
        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
        }
        if pid != state.pid {
            return BOOL(1);
        }
        let mut buf = [0u16; 32];
        let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
        if len > 0 && String::from_utf16_lossy(&buf[..len as usize]) == "Glosyn" {
            state.found = hwnd.0 as isize;
            return BOOL(0);
        }
        BOOL(1)
    }

    let mut state = SearchState {
        pid: std::process::id(),
        found: 0,
    };
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut state as *mut _ as isize));
    }
    if state.found != 0 {
        CACHED_HWND.store(state.found, Ordering::Relaxed);
    }
    state.found
}

/// Whether either physical Windows (`Super`) key is currently held down.
pub fn is_win_key_down() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LWIN, VK_RWIN};
    unsafe {
        (GetAsyncKeyState(i32::from(VK_LWIN.0)) as u16 & 0x8000 != 0)
            || (GetAsyncKeyState(i32::from(VK_RWIN.0)) as u16 & 0x8000 != 0)
    }
}

/// Open a directory in Windows Explorer.
pub fn open_dir(path: &std::path::Path) {
    let _ = std::fs::create_dir_all(path);
    let _ = std::process::Command::new("explorer").arg(path).spawn();
}

/// Show a native Windows modern folder picker (`IFileOpenDialog` + `FOS_PICKFOLDERS`),
/// parented to `owner_hwnd` so it stays above topmost tool windows.
pub fn pick_folder(
    owner_hwnd: isize,
    initial_dir: Option<&std::path::Path>,
    title: &str,
) -> Option<std::path::PathBuf> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::{
        FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog,
        IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
    };
    use windows::core::PCWSTR;

    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let should_uninit = hr.is_ok();
        let result = (|| -> Option<std::path::PathBuf> {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            let opts = dialog.GetOptions().ok()?;
            dialog
                .SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)
                .ok()?;
            if !title.is_empty() {
                let wide_title: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
                let _ = dialog.SetTitle(PCWSTR(wide_title.as_ptr()));
            }
            if let Some(dir) = initial_dir {
                let _ = std::fs::create_dir_all(dir);
                let wide_dir: Vec<u16> = dir
                    .as_os_str()
                    .to_string_lossy()
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                if let Ok(folder_item) =
                    SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wide_dir.as_ptr()), None)
                {
                    let _ = dialog.SetFolder(&folder_item);
                }
            }
            let owner = (owner_hwnd != 0).then_some(HWND(owner_hwnd as *mut core::ffi::c_void));
            dialog.Show(owner).ok()?;
            let item = dialog.GetResult().ok()?;
            let raw_pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let path_str = raw_pwstr.to_string().ok();
            CoTaskMemFree(Some(raw_pwstr.0 as *const core::ffi::c_void));
            path_str
                .filter(|s| !s.trim().is_empty())
                .map(std::path::PathBuf::from)
        })();
        if should_uninit {
            CoUninitialize();
        }
        result
    }
}

/// Current window rectangle in physical screen coordinates.
pub fn window_rect(hwnd: isize) -> Option<(i32, i32, i32, i32)> {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    if hwnd == 0 {
        return None;
    }
    let mut rect = RECT::default();
    unsafe {
        GetWindowRect(HWND(hwnd as *mut core::ffi::c_void), &mut rect).ok()?;
    }
    Some((rect.left, rect.top, rect.right, rect.bottom))
}

/// Raw HWND of the current foreground window, or 0.
pub fn foreground_window() -> isize {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    unsafe { GetForegroundWindow().0 as isize }
}

/// Process id owning a raw HWND (0 on failure).
pub fn window_process_id(hwnd: isize) -> u32 {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    if hwnd == 0 {
        return 0;
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(HWND(hwnd as *mut core::ffi::c_void), Some(&mut pid));
    }
    pid
}

/// Toggle click-through & no-activate extended styles on the main viewport so
/// the parked 1x1 hidden window never intercepts corner clicks or steals focus.
pub fn set_window_passthrough(hwnd: isize, passthrough: bool) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
        SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, WS_EX_LAYERED, WS_EX_NOACTIVATE,
        WS_EX_TRANSPARENT,
    };
    if hwnd == 0 {
        return;
    }
    unsafe {
        let w = HWND(hwnd as *mut core::ffi::c_void);
        let cur = GetWindowLongPtrW(w, GWL_EXSTYLE);
        let flags = (WS_EX_TRANSPARENT.0 | WS_EX_NOACTIVATE.0) as isize;
        let next = if passthrough {
            cur | flags | (WS_EX_LAYERED.0 as isize)
        } else {
            cur & !flags
        };
        if next != cur {
            let _ = SetWindowLongPtrW(w, GWL_EXSTYLE, next);
            let _ = SetWindowPos(
                w,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }
}

/// Configure non-activating clickability on the viewport (used by the floating
/// selection micro-badge so hovering/appearing never steals editor focus).
pub fn set_window_noactivate(hwnd: isize, no_activate: bool) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
        SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, WS_EX_NOACTIVATE, WS_EX_TRANSPARENT,
    };
    if hwnd == 0 {
        return;
    }
    unsafe {
        let w = HWND(hwnd as *mut core::ffi::c_void);
        let cur = GetWindowLongPtrW(w, GWL_EXSTYLE);
        let mut next = cur & !(WS_EX_TRANSPARENT.0 as isize);
        if no_activate {
            next |= WS_EX_NOACTIVATE.0 as isize;
        } else {
            next &= !(WS_EX_NOACTIVATE.0 as isize);
        }
        if next != cur {
            let _ = SetWindowLongPtrW(w, GWL_EXSTYLE, next);
            let _ = SetWindowPos(
                w,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }
}

/// Apply Windows 11 DWM hardware-composited rounded corners and native flyout
/// elevation shadow when `rounded` is true, or disable rounding/shadow when
/// hidden or in fullscreen snip mode. Returns `true` if Win11 DWM rounding is active.
pub fn apply_dwm_panel_frame(hwnd: isize, rounded: bool, dark: bool) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{
        DWM_WINDOW_CORNER_PREFERENCE, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE,
        DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
        DWMWCP_ROUND, DwmSetWindowAttribute,
    };
    if hwnd == 0 {
        return false;
    }
    unsafe {
        let w = HWND(hwnd as *mut core::ffi::c_void);
        let dark_flag: i32 = i32::from(dark);
        let _ = DwmSetWindowAttribute(
            w,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark_flag as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        );
        let corner: DWM_WINDOW_CORNER_PREFERENCE = if rounded {
            DWMWCP_ROUND
        } else {
            DWMWCP_DONOTROUND
        };
        let ok = DwmSetWindowAttribute(
            w,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        )
        .is_ok();
        let border_color: u32 = if !rounded {
            DWMWA_COLOR_NONE
        } else if dark {
            // BGR COLORREF: subtle obsidian edge
            0x0032_2D2A
        } else {
            // BGR COLORREF: subtle warm paper edge
            0x00D4_D7DA
        };
        let _ = DwmSetWindowAttribute(
            w,
            DWMWA_BORDER_COLOR,
            &border_color as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );
        ok && rounded
    }
}

/// Executable file name (e.g. `"Code.exe"`) owning `hwnd`, used for per-app exclusion.
pub fn process_executable_name(hwnd: isize) -> Option<String> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    use windows::core::PWSTR;

    let pid = window_process_id(hwnd);
    if pid == 0 {
        return None;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_FORMAT(0),
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok || len == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        std::path::Path::new(&full)
            .file_name()
            .and_then(|s| s.to_str())
            .map(|s| s.to_string())
    }
}

/// Whether `hwnd` belongs to the Windows desktop wallpaper or taskbar shell.
pub fn is_shell_window(hwnd: isize) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::GetClassNameW;
    if hwnd == 0 {
        return true;
    }
    let mut buf = [0u16; 64];
    let len = unsafe { GetClassNameW(HWND(hwnd as *mut core::ffi::c_void), &mut buf) };
    if len <= 0 {
        return false;
    }
    let class = String::from_utf16_lossy(&buf[..len as usize]);
    matches!(
        class.as_str(),
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
    )
}

/// Detect whether the user is currently in an exclusive fullscreen game,
/// presentation mode, or borderless fullscreen video/app.
pub fn is_fullscreen_busy() -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
    };
    use windows::Win32::UI::Shell::{
        QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GWL_STYLE, GetWindowLongPtrW, WS_CAPTION};

    unsafe {
        if let Ok(state) = SHQueryUserNotificationState()
            && (state == QUNS_RUNNING_D3D_FULL_SCREEN || state == QUNS_PRESENTATION_MODE)
        {
            return true;
        }
        let fg = foreground_window();
        if fg == 0 || window_process_id(fg) == std::process::id() || is_shell_window(fg) {
            return false;
        }
        let Some((left, top, right, bottom)) = window_rect(fg) else {
            return false;
        };
        let w = HWND(fg as *mut core::ffi::c_void);
        let style = GetWindowLongPtrW(w, GWL_STYLE) as u32;
        if style & WS_CAPTION.0 != 0 {
            return false;
        }
        let hmon = MonitorFromWindow(w, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(hmon, &mut mi).as_bool() {
            return false;
        }
        left <= mi.rcMonitor.left
            && top <= mi.rcMonitor.top
            && right >= mi.rcMonitor.right
            && bottom >= mi.rcMonitor.bottom
    }
}

/// Raise Glosyn's own window above other apps without changing its size.
pub fn raise_window(hwnd: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        HWND_TOPMOST, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowPos,
    };
    if hwnd == 0 {
        return;
    }
    unsafe {
        let _ = SetWindowPos(
            HWND(hwnd as *mut core::ffi::c_void),
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );
    }
}

/// Bring a raw HWND back to the foreground, if it still exists.
pub fn focus_window(hwnd: isize) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
    use windows::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, IsIconic, IsWindow,
        SW_RESTORE, SetForegroundWindow, ShowWindow,
    };
    if hwnd == 0 {
        return false;
    }
    unsafe {
        let window = HWND(hwnd as *mut core::ffi::c_void);
        if !IsWindow(Some(window)).as_bool() {
            return false;
        }
        if IsIconic(window).as_bool() {
            let _ = ShowWindow(window, SW_RESTORE);
        }
        // SetForegroundWindow is rejected for background processes. Attaching to
        // the target's input queue is the standard way to restore focus when a
        // global hotkey hides our own foreground window before simulating Ctrl+C.
        let target_thread = GetWindowThreadProcessId(window, None);
        let current_thread = GetCurrentThreadId();
        // Windows only lets the foreground thread hand over activation. Attach
        // to both queues: the one we are taking focus from and our own.
        let foreground = GetForegroundWindow();
        let foreground_thread = if foreground.0.is_null() {
            0
        } else {
            GetWindowThreadProcessId(foreground, None)
        };
        let attached_foreground = foreground_thread != 0
            && foreground_thread != current_thread
            && foreground_thread != target_thread
            && AttachThreadInput(current_thread, foreground_thread, true).as_bool();
        let attached_target = target_thread != 0
            && target_thread != current_thread
            && AttachThreadInput(current_thread, target_thread, true).as_bool();
        let _ = BringWindowToTop(window);
        let ok = SetForegroundWindow(window).as_bool();
        let _ = SetFocus(Some(window));
        if attached_target {
            let _ = AttachThreadInput(current_thread, target_thread, false);
        }
        if attached_foreground {
            let _ = AttachThreadInput(current_thread, foreground_thread, false);
        }
        ok
    }
}

/// Action returned synchronously by the native Win32 tray popup menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayMenuAction {
    Open,
    Selection,
    Ocr,
    Settings,
    CheckUpdate,
    Quit,
}

#[derive(Clone, Default)]
pub struct TrayMenuState {
    pub panel_hotkey: String,
    pub selection_hotkey: String,
    pub ocr_hotkey: String,
    pub update_label: Option<String>,
    pub warning: Option<String>,
}

const TRAY_CMD_OPEN: u32 = 1001;
const TRAY_CMD_OCR: u32 = 1002;
const TRAY_CMD_SETTINGS: u32 = 1003;
const TRAY_CMD_QUIT: u32 = 1004;
const TRAY_CMD_SELECTION: u32 = 1005;
const TRAY_CMD_UPDATE: u32 = 1006;

fn tray_action_from_cmd(cmd: i32) -> Option<TrayMenuAction> {
    match cmd as u32 {
        TRAY_CMD_OPEN => Some(TrayMenuAction::Open),
        TRAY_CMD_SELECTION => Some(TrayMenuAction::Selection),
        TRAY_CMD_OCR => Some(TrayMenuAction::Ocr),
        TRAY_CMD_SETTINGS => Some(TrayMenuAction::Settings),
        TRAY_CMD_UPDATE => Some(TrayMenuAction::CheckUpdate),
        TRAY_CMD_QUIT => Some(TrayMenuAction::Quit),
        _ => None,
    }
}

/// Create a tiny hidden non-winit Win32 window on the current thread to host
/// `TrackPopupMenu` safely without re-entering winit's `WndProc`.
pub fn create_tray_popup_host() -> isize {
    use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, WINDOW_EX_STYLE, WINDOW_STYLE};
    use windows::core::PCWSTR;

    let cls: Vec<u16> = "STATIC\0".encode_utf16().collect();
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(cls.as_ptr()),
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            None,
            None,
        )
        .map(|h| h.0 as isize)
        .unwrap_or(0)
    }
}

/// Destroy a raw Win32 HWND created by `create_tray_popup_host`.
pub fn destroy_window(hwnd: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

    if hwnd != 0 {
        unsafe {
            let _ = DestroyWindow(HWND(hwnd as *mut core::ffi::c_void));
        }
    }
}

/// Show the tray context menu at the cursor using `TPM_RETURNCMD` so the chosen
/// item ID is returned directly without relying on `WM_COMMAND` subclassing.
pub fn show_tray_menu(host_hwnd: isize, state: &TrayMenuState) -> Option<TrayMenuAction> {
    use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, MF_GRAYED, MF_SEPARATOR,
        MF_STRING, PostMessageW, SetForegroundWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY,
        TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WM_NULL,
    };
    use windows::core::PCWSTR;

    if host_hwnd == 0 {
        return None;
    }
    let hwnd = HWND(host_hwnd as *mut core::ffi::c_void);
    let to_wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
    let with_hk = |label: &str, hk: &str| -> Vec<u16> {
        if hk.trim().is_empty() {
            to_wide(label)
        } else {
            to_wide(&format!("{label}\t{hk}"))
        }
    };

    unsafe {
        let menu = CreatePopupMenu().ok()?;
        let open_text = with_hk("打开翻译面板", &state.panel_hotkey);
        let sel_text = with_hk("划词翻译", &state.selection_hotkey);
        let ocr_text = with_hk("截图翻译", &state.ocr_hotkey);
        let settings_text = to_wide("偏好设置…");
        let update_text = to_wide(state.update_label.as_deref().unwrap_or("检查更新…"));
        let quit_text = to_wide("退出 Glosyn");

        let _ = AppendMenuW(
            menu,
            MF_STRING,
            TRAY_CMD_OPEN as usize,
            PCWSTR(open_text.as_ptr()),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            TRAY_CMD_SELECTION as usize,
            PCWSTR(sel_text.as_ptr()),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            TRAY_CMD_OCR as usize,
            PCWSTR(ocr_text.as_ptr()),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            TRAY_CMD_SETTINGS as usize,
            PCWSTR(settings_text.as_ptr()),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            TRAY_CMD_UPDATE as usize,
            PCWSTR(update_text.as_ptr()),
        );
        if let Some(warning) = state.warning.as_deref() {
            let warn_text = to_wide(&format!("快捷键：{warning}"));
            let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, PCWSTR(warn_text.as_ptr()));
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            TRAY_CMD_QUIT as usize,
            PCWSTR(quit_text.as_ptr()),
        );

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let selected = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_BOTTOMALIGN | TPM_LEFTALIGN | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            Some(0),
            hwnd,
            None,
        );
        // Official Win32 requirement (KB135788) so clicking outside dismisses cleanly.
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        tray_action_from_cmd(selected.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_tray_command_ids() {
        assert_eq!(tray_action_from_cmd(0), None);
        assert_eq!(
            tray_action_from_cmd(TRAY_CMD_OPEN as i32),
            Some(TrayMenuAction::Open)
        );
        assert_eq!(
            tray_action_from_cmd(TRAY_CMD_SELECTION as i32),
            Some(TrayMenuAction::Selection)
        );
        assert_eq!(
            tray_action_from_cmd(TRAY_CMD_OCR as i32),
            Some(TrayMenuAction::Ocr)
        );
        assert_eq!(
            tray_action_from_cmd(TRAY_CMD_SETTINGS as i32),
            Some(TrayMenuAction::Settings)
        );
        assert_eq!(
            tray_action_from_cmd(TRAY_CMD_QUIT as i32),
            Some(TrayMenuAction::Quit)
        );
    }

    #[test]
    fn parses_windows_proxy_formats() {
        assert_eq!(
            parse_windows_proxy("127.0.0.1:7890"),
            Some("http://127.0.0.1:7890".into())
        );
        assert_eq!(
            parse_windows_proxy("http=127.0.0.1:8080;https=127.0.0.1:8443"),
            Some("http://127.0.0.1:8443".into())
        );
        assert_eq!(
            parse_windows_proxy("http=127.0.0.1:7890;socks=127.0.0.1:7891"),
            Some("http://127.0.0.1:7890".into())
        );
        assert_eq!(parse_windows_proxy("socks=127.0.0.1:1080"), None);
        assert_eq!(parse_windows_proxy(""), None);
    }
}
