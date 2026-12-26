//! Windows-specific helpers shared by the application shell.

use std::io;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

/// Register or remove the current executable from the user's Run key.
pub fn set_autostart(enabled: bool) -> io::Result<()> {
    save_with_autostart(Some(enabled), || Ok(())).map_err(io::Error::other)
}

fn commit_autostart<T>(
    previous: &T,
    desired: &T,
    mut write: impl FnMut(&T) -> Result<(), String>,
    persist: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    write(desired)?;
    if let Err(mut error) = persist() {
        if let Err(rollback) = write(previous) {
            error.push_str(&format!("；还原开机启动项失败：{rollback}"));
        }
        return Err(error);
    }
    Ok(())
}

/// Change the Run value before publishing settings, restoring the exact old bytes
/// if persistence fails (including an older executable path or registry value type).
pub fn save_with_autostart(
    enabled: Option<bool>,
    persist: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    use winreg::{
        RegKey, RegValue,
        enums::{HKEY_CURRENT_USER, KEY_READ},
        types::ToRegValue,
    };
    let Some(enabled) = enabled else {
        return persist();
    };
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    if !enabled {
        match hkcu
            .open_subkey_with_flags(r"Software\Microsoft\Windows\CurrentVersion\Run", KEY_READ)
        {
            Ok(key) => match key.get_raw_value("glosyn") {
                Ok(_) => drop(key),
                Err(error) if error.kind() == io::ErrorKind::NotFound => return persist(),
                Err(error) => return Err(format!("无法读取开机启动项：{error}")),
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => return persist(),
            Err(error) => return Err(format!("无法读取开机启动项：{error}")),
        }
    }
    let (key, _) = hkcu
        .create_subkey(r"Software\Microsoft\Windows\CurrentVersion\Run")
        .map_err(|error| format!("无法打开开机启动项：{error}"))?;
    let previous = match key.get_raw_value("glosyn") {
        Ok(value) => Some(value),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(format!("无法读取开机启动项：{error}")),
    };
    let desired = if enabled {
        let exe = std::env::current_exe().map_err(|error| format!("无法读取程序路径：{error}"))?;
        Some(format!("\"{}\" --hidden", exe.display()).to_reg_value())
    } else {
        None
    };
    commit_autostart(
        &previous,
        &desired,
        |value: &Option<RegValue>| {
            let result = match value {
                Some(value) => key.set_raw_value("glosyn", value),
                None => match key.delete_value("glosyn") {
                    Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                    result => result,
                },
            };
            result.map_err(|error| format!("无法更新开机启动项：{error}"))
        },
        persist,
    )
}

/// Whether Windows apps should use their dark appearance.
pub fn is_dark_mode() -> bool {
    system_state().apps_dark.load(Ordering::Relaxed)
}

/// Whether the Windows shell / taskbar uses dark appearance (independent of app theme).
pub fn is_system_dark_mode() -> bool {
    system_state().system_dark.load(Ordering::Relaxed)
}

/// Whether Windows "Transparency effects" (`EnableTransparency`) is enabled.
pub fn system_transparency_enabled() -> bool {
    system_state().transparency.load(Ordering::Relaxed)
}

/// Returns `true` when any standard HTTP/HTTPS proxy environment variable is configured.
pub fn has_env_proxy() -> bool {
    [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ]
    .iter()
    .any(|var| std::env::var(var).is_ok_and(|v| !v.trim().is_empty()))
}

/// Returns `true` when either an environment proxy or the Windows system proxy is active.
pub fn has_system_or_env_proxy() -> bool {
    has_env_proxy() || system_proxy_url().is_some()
}

/// Read the active Windows system HTTP proxy from Internet Settings, if enabled
/// and no explicit proxy environment variable overrides it.
pub fn system_proxy_url() -> Option<String> {
    if has_env_proxy() {
        return None;
    }
    system_state().proxy.read().ok()?.clone()
}

#[cfg(test)]
fn cached_system_proxy_url(state: &SystemStateCache) -> Option<String> {
    state.proxy.read().ok()?.clone()
}

fn read_system_proxy_url() -> Option<String> {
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

struct SystemStateCache {
    apps_dark: AtomicBool,
    system_dark: AtomicBool,
    transparency: AtomicBool,
    proxy: RwLock<Option<String>>,
}

static SYSTEM_STATE: OnceLock<SystemStateCache> = OnceLock::new();
static SYSTEM_STATE_LISTENER: OnceLock<()> = OnceLock::new();

fn system_state() -> &'static SystemStateCache {
    let state = SYSTEM_STATE.get_or_init(|| {
        let (apps_dark, system_dark, transparency) = read_theme_state();
        SystemStateCache {
            apps_dark: AtomicBool::new(apps_dark),
            system_dark: AtomicBool::new(system_dark),
            transparency: AtomicBool::new(transparency),
            proxy: RwLock::new(read_system_proxy_url()),
        }
    });
    SYSTEM_STATE_LISTENER.get_or_init(spawn_system_state_listener);
    state
}

fn read_theme_state() -> (bool, bool, bool) {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;

    let key = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let apps_dark = key
        .as_ref()
        .ok()
        .and_then(|key| key.get_value::<u32, _>("AppsUseLightTheme").ok())
        .is_none_or(|light| light == 0);
    let system_dark = key
        .as_ref()
        .ok()
        .and_then(|key| key.get_value::<u32, _>("SystemUsesLightTheme").ok())
        .is_none_or(|light| light == 0);
    let transparency = key
        .as_ref()
        .ok()
        .and_then(|key| key.get_value::<u32, _>("EnableTransparency").ok())
        .is_none_or(|enabled| enabled != 0);
    (apps_dark, system_dark, transparency)
}

fn spawn_system_state_listener() {
    use windows::Win32::Foundation::WAIT_OBJECT_0;
    use windows::Win32::System::Registry::{REG_NOTIFY_CHANGE_LAST_SET, RegNotifyChangeKeyValue};
    use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForMultipleObjects};
    use windows::core::PCWSTR;
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;

    std::thread::spawn(|| unsafe {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let Ok(proxy_key) =
            hkcu.open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings")
        else {
            return;
        };
        let Ok(theme_key) =
            hkcu.open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
        else {
            return;
        };
        let Ok(proxy_event) = CreateEventW(None, false, false, PCWSTR::null()) else {
            return;
        };
        let Ok(theme_event) = CreateEventW(None, false, false, PCWSTR::null()) else {
            let _ = windows::Win32::Foundation::CloseHandle(proxy_event);
            return;
        };
        let events = [proxy_event, theme_event];
        if RegNotifyChangeKeyValue(
            windows::Win32::System::Registry::HKEY(proxy_key.raw_handle() as _),
            false,
            REG_NOTIFY_CHANGE_LAST_SET,
            Some(proxy_event),
            true,
        )
        .is_err()
            || RegNotifyChangeKeyValue(
                windows::Win32::System::Registry::HKEY(theme_key.raw_handle() as _),
                false,
                REG_NOTIFY_CHANGE_LAST_SET,
                Some(theme_event),
                true,
            )
            .is_err()
        {
            let _ = windows::Win32::Foundation::CloseHandle(proxy_event);
            let _ = windows::Win32::Foundation::CloseHandle(theme_event);
            return;
        }
        loop {
            let wait = WaitForMultipleObjects(&events, false, INFINITE);
            if wait != WAIT_OBJECT_0 && wait.0 != WAIT_OBJECT_0.0 + 1 {
                break;
            }
            let notified_key = if wait == WAIT_OBJECT_0 {
                proxy_key.raw_handle()
            } else {
                theme_key.raw_handle()
            };
            let notified_event = if wait == WAIT_OBJECT_0 {
                proxy_event
            } else {
                theme_event
            };
            if RegNotifyChangeKeyValue(
                windows::Win32::System::Registry::HKEY(notified_key as _),
                false,
                REG_NOTIFY_CHANGE_LAST_SET,
                Some(notified_event),
                true,
            )
            .is_err()
            {
                break;
            }
            if let Some(state) = SYSTEM_STATE.get() {
                if wait == WAIT_OBJECT_0 {
                    if let Ok(mut proxy) = state.proxy.write() {
                        *proxy = read_system_proxy_url();
                    }
                } else {
                    let (apps_dark, system_dark, transparency) = read_theme_state();
                    state.apps_dark.store(apps_dark, Ordering::Relaxed);
                    state.system_dark.store(system_dark, Ordering::Relaxed);
                    state.transparency.store(transparency, Ordering::Relaxed);
                }
            } else {
                break;
            }
        }
        let _ = windows::Win32::Foundation::CloseHandle(proxy_event);
        let _ = windows::Win32::Foundation::CloseHandle(theme_event);
    });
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
const WAKEUP_RESTART_EVENT: &str = "Local\\GlosynWakeupRestart\0";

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

pub fn signal_existing_restart_instance() {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent};
    use windows::core::PCWSTR;

    let wide: Vec<u16> = WAKEUP_RESTART_EVENT.encode_utf16().collect();
    unsafe {
        if let Ok(handle) = OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(wide.as_ptr())) {
            let _ = SetEvent(handle);
            let _ = CloseHandle(handle);
        }
    }
}

/// Spawn a background listener that wakes the app whenever a second instance
/// is launched. Calls `on_wake(open_settings)` on each signal.
pub fn spawn_wakeup_listener(on_wake: impl Fn(bool, bool) + Send + 'static) {
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForMultipleObjects};
    use windows::core::PCWSTR;

    std::thread::spawn(move || {
        let bubble_name: Vec<u16> = WAKEUP_BUBBLE_EVENT.encode_utf16().collect();
        let settings_name: Vec<u16> = WAKEUP_SETTINGS_EVENT.encode_utf16().collect();
        let restart_name: Vec<u16> = WAKEUP_RESTART_EVENT.encode_utf16().collect();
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
            let Ok(restart_ev) = CreateEventW(None, false, false, PCWSTR(restart_name.as_ptr()))
            else {
                let _ = CloseHandle(bubble_ev);
                let _ = CloseHandle(settings_ev);
                return;
            };
            let handles = [bubble_ev, settings_ev, restart_ev];
            loop {
                let wait = WaitForMultipleObjects(&handles, false, INFINITE);
                if wait == WAIT_OBJECT_0 {
                    on_wake(false, false);
                } else if wait.0 == WAIT_OBJECT_0.0 + 1 {
                    on_wake(false, true);
                } else if wait.0 == WAIT_OBJECT_0.0 + 2 {
                    on_wake(true, false);
                } else {
                    break;
                }
            }
            let _ = CloseHandle(bubble_ev);
            let _ = CloseHandle(settings_ev);
            let _ = CloseHandle(restart_ev);
        }
    });
}

static INSTANCE_MUTEX: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// Keep a second process from adding a duplicate tray icon and hotkeys. The
/// named mutex handle is intentionally kept alive until shutdown or self-update.
pub fn ensure_single_instance() -> Result<bool, String> {
    use std::sync::atomic::Ordering;
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, GetLastError,
    };
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::core::PCWSTR;

    let name: Vec<u16> = "Local\\GlosynSingleInstance\0".encode_utf16().collect();
    unsafe {
        match CreateMutexW(None, true, PCWSTR(name.as_ptr())) {
            Ok(handle) => {
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    let _ = CloseHandle(handle);
                    Ok(false)
                } else {
                    INSTANCE_MUTEX.store(handle.0 as isize, Ordering::SeqCst);
                    Ok(true)
                }
            }
            Err(err) if err.code() == ERROR_ACCESS_DENIED.to_hresult() => Ok(false),
            Err(err) => Err(format!("无法检查已运行的实例：{err}")),
        }
    }
}

/// Wait up to `timeout_ms` for a previous Glosyn process to terminate during
/// an in-place self-update handoff.
pub fn wait_for_process_exit(pid: u32, timeout_ms: u32) -> Result<(), String> {
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        QueryFullProcessImageNameW, WaitForSingleObject,
    };
    use windows::core::PWSTR;

    if pid == 0 || pid == std::process::id() {
        return Err("更新交接的进程编号无效。".into());
    }
    unsafe {
        let handle = match OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            pid,
        ) {
            Ok(handle) => handle,
            Err(e) if e.code() == ERROR_INVALID_PARAMETER.to_hresult() => return Ok(()),
            Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => return Ok(()),
            Err(e) => return Err(format!("无法检查旧版进程：{e}")),
        };
        let mut path = vec![0u16; 32768];
        let mut length = path.len() as u32;
        if QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut length,
        )
        .is_err()
        {
            let _ = CloseHandle(handle);
            return Ok(());
        }
        let process = std::path::PathBuf::from(String::from_utf16_lossy(&path[..length as usize]));
        let current_exe = std::env::current_exe().ok();
        let current_exe_name = current_exe
            .as_deref()
            .and_then(std::path::Path::file_name)
            .and_then(|name| name.to_str());
        if !is_glosyn_handoff_image(&process, current_exe_name) {
            let _ = CloseHandle(handle);
            return Ok(());
        }
        let wait = WaitForSingleObject(handle, timeout_ms);
        let error = windows::core::Error::from_win32();
        let _ = CloseHandle(handle);
        match wait {
            WAIT_OBJECT_0 => Ok(()),
            WAIT_TIMEOUT => Err("旧版进程未在时限内退出。请关闭旧版后重新启动程序。".into()),
            _ => Err(format!("等待旧版进程失败：{error}")),
        }
    }
}

fn is_glosyn_handoff_image(path: &std::path::Path, current_exe_name: Option<&str>) -> bool {
    let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let bases = [Some("glosyn.exe"), current_exe_name];
    if bases
        .into_iter()
        .flatten()
        .any(|base| file_name.eq_ignore_ascii_case(base))
    {
        return true;
    }
    bases.into_iter().flatten().any(|base| {
        let prefix = format!("{base}.glosyn-update-");
        let Some(uuid) = file_name
            .get(..prefix.len())
            .filter(|head| head.eq_ignore_ascii_case(&prefix))
            .and_then(|_| file_name.get(prefix.len()..))
            .and_then(|suffix| suffix.get(..suffix.len().saturating_sub(4)))
        else {
            return false;
        };
        file_name
            .get(file_name.len().saturating_sub(4)..)
            .is_some_and(|ext| ext.eq_ignore_ascii_case(".old"))
            && uuid::Uuid::parse_str(uuid).is_ok()
    })
}

static MAIN_WINDOW: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
static NATIVE_BADGE: AtomicIsize = AtomicIsize::new(0);
type BadgeClickHandler = Arc<dyn Fn() + Send + Sync>;
type BadgeFrameCache = std::collections::HashMap<(bool, u32), Vec<u8>>;
type NativeBadgeFrame = (i32, i32, u32, bool);
static BADGE_CLICK_HANDLER: OnceLock<Mutex<Option<BadgeClickHandler>>> = OnceLock::new();
static BADGE_HOVER_HANDLER: OnceLock<Mutex<Option<BadgeClickHandler>>> = OnceLock::new();
static BADGE_HOVER_TRACKING: AtomicBool = AtomicBool::new(false);
static BADGE_FRAMES: OnceLock<Mutex<BadgeFrameCache>> = OnceLock::new();
static BADGE_CLASS: OnceLock<bool> = OnceLock::new();
static NATIVE_BADGE_FRAME: OnceLock<Mutex<Option<NativeBadgeFrame>>> = OnceLock::new();

pub fn set_main_window(hwnd: isize) {
    MAIN_WINDOW.store(hwnd, std::sync::atomic::Ordering::Release);
}

pub fn main_window() -> isize {
    MAIN_WINDOW.load(std::sync::atomic::Ordering::Acquire)
}

pub fn set_badge_click_handler(handler: impl Fn() + Send + Sync + 'static) {
    let handlers = BADGE_CLICK_HANDLER.get_or_init(|| Mutex::new(None));
    if let Ok(mut current) = handlers.lock() {
        *current = Some(Arc::new(handler));
    }
}

pub fn clear_badge_click_handler() {
    if let Some(handlers) = BADGE_CLICK_HANDLER.get()
        && let Ok(mut handler) = handlers.lock()
    {
        *handler = None;
    }
}

pub fn set_badge_hover_handler(handler: impl Fn() + Send + Sync + 'static) {
    let handlers = BADGE_HOVER_HANDLER.get_or_init(|| Mutex::new(None));
    if let Ok(mut current) = handlers.lock() {
        *current = Some(Arc::new(handler));
    }
}

pub fn clear_badge_hover_handler() {
    if let Some(handlers) = BADGE_HOVER_HANDLER.get()
        && let Ok(mut handler) = handlers.lock()
    {
        *handler = None;
    }
}

pub fn pump_thread_messages() {
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
    };

    let mut message = MSG::default();
    unsafe {
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

pub fn show_native_badge(x: i32, y: i32, size: u32, dark: bool) -> Result<(), String> {
    use windows::Win32::Foundation::{HWND, POINT, SIZE};
    use windows::Win32::Graphics::Gdi::{
        AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
        CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, HGDIOBJ,
        SelectObject,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, HWND_TOPMOST, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_SHOWWINDOW,
        SetWindowPos, ShowWindow, ULW_ALPHA, UpdateLayeredWindow, WS_EX_LAYERED, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    };
    use windows::core::PCWSTR;

    if size == 0 {
        return Err("原生微图标尺寸无效。".into());
    }
    if NATIVE_BADGE.load(Ordering::Acquire) != 0
        && NATIVE_BADGE_FRAME
            .get_or_init(|| Mutex::new(None))
            .lock()
            .is_ok_and(|frame| *frame == Some((x, y, size, dark)))
    {
        set_main_window(NATIVE_BADGE.load(Ordering::Acquire));
        return Ok(());
    }
    register_badge_class()?;
    let hwnd = if let Some(hwnd) =
        std::ptr::NonNull::new(NATIVE_BADGE.load(Ordering::Acquire) as *mut core::ffi::c_void)
    {
        HWND(hwnd.as_ptr())
    } else {
        let class_name: Vec<u16> = "GlosynNativeBadge"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
                PCWSTR(class_name.as_ptr()),
                PCWSTR::null(),
                WS_POPUP,
                x,
                y,
                size as i32,
                size as i32,
                None,
                None,
                None,
                None,
            )
        }
        .map_err(|error| format!("无法创建原生微图标：{error}"))?;
        NATIVE_BADGE.store(hwnd.0 as isize, Ordering::Release);
        hwnd
    };

    let pixels = {
        let frames = BADGE_FRAMES.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
        let mut frames = frames.lock().map_err(|_| "原生微图标缓存不可用。")?;
        frames
            .entry((dark, size))
            .or_insert_with(|| badge_frame(size, dark))
            .clone()
    };

    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size as i32,
            biHeight: -(size as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: pixels.len() as u32,
            ..Default::default()
        },
        ..Default::default()
    };
    let dc = unsafe { CreateCompatibleDC(None) };
    if dc.0.is_null() {
        return Err("无法创建原生微图标绘制设备。".into());
    }
    let mut dib_bits = std::ptr::null_mut();
    let bitmap =
        unsafe { CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut dib_bits, None, 0) }
            .map_err(|error| {
                unsafe {
                    let _ = DeleteDC(dc);
                }
                format!("无法创建原生微图标位图：{error}")
            })?;
    if dib_bits.is_null() {
        unsafe {
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            let _ = DeleteDC(dc);
        }
        return Err("原生微图标位图没有像素缓冲区。".into());
    }
    unsafe {
        std::ptr::copy_nonoverlapping(pixels.as_ptr(), dib_bits.cast::<u8>(), pixels.len());
    }
    let previous = unsafe { SelectObject(dc, HGDIOBJ(bitmap.0)) };
    if previous.0.is_null() || previous.0 as isize == -1 {
        unsafe {
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            let _ = DeleteDC(dc);
        }
        return Err("无法选择原生微图标位图。".into());
    }
    let destination = POINT { x, y };
    let dimensions = SIZE {
        cx: size as i32,
        cy: size as i32,
    };
    let source = POINT { x: 0, y: 0 };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let update = unsafe {
        UpdateLayeredWindow(
            hwnd,
            None,
            Some(&destination),
            Some(&dimensions),
            Some(dc),
            Some(&source),
            windows::Win32::Foundation::COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        )
    };
    unsafe {
        let _ = SelectObject(dc, previous);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        let _ = DeleteDC(dc);
    }
    update.map_err(|error| format!("无法绘制原生微图标：{error}"))?;
    unsafe {
        let positioned = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            size as i32,
            size as i32,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        if positioned.is_err() {
            return Err("无法定位原生微图标。".into());
        }
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    set_main_window(hwnd.0 as isize);
    if let Ok(mut frame) = NATIVE_BADGE_FRAME.get_or_init(|| Mutex::new(None)).lock() {
        *frame = Some((x, y, size, dark));
    }
    Ok(())
}

fn badge_frame(size: u32, dark: bool) -> Vec<u8> {
    let encoded = if dark {
        include_bytes!("../assets/icon.png").as_slice()
    } else {
        include_bytes!("../assets/icon-light.png").as_slice()
    };
    let Ok(icon) = image::load_from_memory(encoded) else {
        return vec![0; size as usize * size as usize * 4];
    };
    let icon_size = (size * 68 / 100).max(1);
    let icon = image::imageops::resize(
        &icon.to_rgba8(),
        icon_size,
        icon_size,
        image::imageops::FilterType::Lanczos3,
    );
    let mut pixels = vec![0; size as usize * size as usize * 4];
    let radius = size as f32 * 0.24;
    let background = if dark { [39, 42, 48] } else { [248, 249, 251] };
    let offset = (size - icon_size) / 2;
    for y in 0..size {
        for x in 0..size {
            let edge_x = (x as f32).min(size as f32 - 1.0 - x as f32);
            let edge_y = (y as f32).min(size as f32 - 1.0 - y as f32);
            let inside = (edge_x >= radius || edge_y >= radius)
                || (edge_x - radius).powi(2) + (edge_y - radius).powi(2) <= radius.powi(2);
            if !inside {
                continue;
            }
            let (red, green, blue, alpha) =
                if x >= offset && y >= offset && x < offset + icon_size && y < offset + icon_size {
                    let foreground = icon.get_pixel(x - offset, y - offset).0;
                    let inverse = 255 - u16::from(foreground[3]);
                    (
                        ((u16::from(foreground[0]) * u16::from(foreground[3])
                            + u16::from(background[0]) * inverse)
                            / 255) as u8,
                        ((u16::from(foreground[1]) * u16::from(foreground[3])
                            + u16::from(background[1]) * inverse)
                            / 255) as u8,
                        ((u16::from(foreground[2]) * u16::from(foreground[3])
                            + u16::from(background[2]) * inverse)
                            / 255) as u8,
                        255,
                    )
                } else {
                    (background[0], background[1], background[2], 255)
                };
            let index = (y as usize * size as usize + x as usize) * 4;
            pixels[index] = ((u16::from(blue) * u16::from(alpha)) / 255) as u8;
            pixels[index + 1] = ((u16::from(green) * u16::from(alpha)) / 255) as u8;
            pixels[index + 2] = ((u16::from(red) * u16::from(alpha)) / 255) as u8;
            pixels[index + 3] = alpha;
        }
    }
    pixels
}

fn register_badge_class() -> Result<(), String> {
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        IDC_HAND, LoadCursorW, RegisterClassW, WNDCLASSW,
    };
    use windows::core::PCWSTR;

    if BADGE_CLASS.get().is_some() {
        return Ok(());
    }
    let module = unsafe { GetModuleHandleW(PCWSTR::null()) }
        .map_err(|error| format!("无法读取微图标窗口实例：{error}"))?;
    let class_name: Vec<u16> = "GlosynNativeBadge"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let class = WNDCLASSW {
        lpfnWndProc: Some(native_badge_window_proc),
        hInstance: module.into(),
        hCursor: unsafe { LoadCursorW(None, IDC_HAND) }.unwrap_or_default(),
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    let registered = unsafe { RegisterClassW(&class) };
    if registered == 0 {
        return Err("无法注册原生微图标窗口类。".into());
    }
    let _ = BADGE_CLASS.set(true);
    Ok(())
}

unsafe extern "system" fn native_badge_window_proc(
    hwnd: windows::Win32::Foundation::HWND,
    message: u32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::Foundation::LRESULT;
    use windows::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, KillTimer, MA_NOACTIVATE, SetTimer, WM_DESTROY, WM_LBUTTONUP,
        WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_TIMER,
    };

    const HOVER_TIMER_ID: usize = 1;
    const WM_MOUSELEAVE_MESSAGE: u32 = 0x02A3;

    if message == WM_MOUSEMOVE && !BADGE_HOVER_TRACKING.swap(true, Ordering::AcqRel) {
        let mut tracking = NativeTrackMouseEvent {
            size: std::mem::size_of::<NativeTrackMouseEvent>() as u32,
            flags: 0x0000_0002,
            hwnd_track: hwnd,
            hover_time: 0,
        };
        if unsafe { TrackMouseEvent(&mut tracking) } == 0
            || unsafe { SetTimer(Some(hwnd), HOVER_TIMER_ID, 120, None) } == 0
        {
            BADGE_HOVER_TRACKING.store(false, Ordering::Release);
        }
        return LRESULT(0);
    }
    if message == WM_TIMER && wparam.0 == HOVER_TIMER_ID {
        unsafe {
            let _ = KillTimer(Some(hwnd), HOVER_TIMER_ID);
        }
        if let Some(handler) = BADGE_HOVER_HANDLER
            .get()
            .and_then(|handlers| handlers.lock().ok())
            .and_then(|handler| handler.clone())
        {
            handler();
        }
        return LRESULT(0);
    }
    if message == WM_MOUSELEAVE_MESSAGE || message == WM_DESTROY {
        unsafe {
            let _ = KillTimer(Some(hwnd), HOVER_TIMER_ID);
        }
        BADGE_HOVER_TRACKING.store(false, Ordering::Release);
        if message == WM_MOUSELEAVE_MESSAGE {
            return LRESULT(0);
        }
    }

    if message == WM_LBUTTONUP {
        if let Some(handler) = BADGE_CLICK_HANDLER
            .get()
            .and_then(|handlers| handlers.lock().ok())
            .and_then(|handler| handler.clone())
        {
            handler();
        }
        return LRESULT(0);
    }
    if message == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

#[repr(C)]
struct NativeTrackMouseEvent {
    size: u32,
    flags: u32,
    hwnd_track: windows::Win32::Foundation::HWND,
    hover_time: u32,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn TrackMouseEvent(event: *mut NativeTrackMouseEvent) -> i32;
}

pub fn hide_native_badge() {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, SW_HIDE, ShowWindow};

    let raw = NATIVE_BADGE.swap(0, Ordering::AcqRel);
    if let Some(frame) = NATIVE_BADGE_FRAME.get()
        && let Ok(mut frame) = frame.lock()
    {
        *frame = None;
    }
    if raw != 0 {
        let hwnd = HWND(raw as *mut core::ffi::c_void);
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
            let _ = DestroyWindow(hwnd);
        }
        if main_window() == raw {
            set_main_window(0);
        }
    }
}

pub fn hide_window(hwnd: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, ShowWindow};

    if hwnd != 0 {
        unsafe {
            let _ = ShowWindow(HWND(hwnd as *mut core::ffi::c_void), SW_HIDE);
        }
    }
}

pub fn trim_working_set() {
    use windows::Win32::System::Memory::{
        SETPROCESSWORKINGSETSIZEEX_FLAGS, SetProcessWorkingSetSizeEx,
    };
    use windows::Win32::System::Threading::GetCurrentProcess;

    unsafe {
        let _ = SetProcessWorkingSetSizeEx(
            GetCurrentProcess(),
            usize::MAX,
            usize::MAX,
            SETPROCESSWORKINGSETSIZEEX_FLAGS(0),
        );
    }
}

pub fn window_is_moving(hwnd: isize) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        GUI_INMOVESIZE, GUITHREADINFO, GetGUIThreadInfo,
    };
    let mut info = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetGUIThreadInfo(0, &mut info) }.is_ok()
        && info.flags.contains(GUI_INMOVESIZE)
        && info.hwndMoveSize.0 as isize == hwnd
}

pub fn place_window(hwnd: isize, x: i32, y: i32, width: i32, height: i32) {
    use windows::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOCOPYBITS, SWP_NOZORDER, SetWindowPos},
    };
    if hwnd != 0 {
        unsafe {
            let _ = SetWindowPos(
                HWND(hwnd as *mut _),
                None,
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE | SWP_NOCOPYBITS | SWP_NOZORDER,
            );
        }
    }
}

pub fn show_error(message: &str) {
    use windows::{
        Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW},
        core::{HSTRING, w},
    };
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(message),
            w!("Glosyn"),
            MB_ICONERROR | MB_OK,
        );
    }
}

/// Open a directory in Windows Explorer.
pub fn open_dir(path: &std::path::Path) {
    let _ = std::fs::create_dir_all(path);
    let _ = std::process::Command::new("explorer").arg(path).spawn();
}

/// Open Windows Explorer and highlight the given file.
pub fn open_dir_and_select(path: &std::path::Path) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let arg = format!("/select,{}", path.display());
    let _ = std::process::Command::new("explorer").arg(arg).spawn();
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

/// The same borderless HWND serves as both a taskbar window and a translation popup.
pub fn show_panel(hwnd: isize, mode: crate::app::Mode, x: i32, y: i32, width: i32, height: i32) {
    use crate::app::Mode;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GWL_STYLE, GetWindowLongPtrW, HWND_NOTOPMOST, HWND_TOPMOST, IsIconic,
        IsWindowVisible, SW_RESTORE, SWP_FRAMECHANGED, SWP_HIDEWINDOW, SWP_NOACTIVATE,
        SWP_NOCOPYBITS, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetWindowLongPtrW,
        SetWindowPos, ShowWindow, WS_CAPTION, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        WS_EX_TRANSPARENT, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
    };
    if hwnd == 0 {
        return;
    }
    unsafe {
        let w = HWND(hwnd as *mut core::ffi::c_void);
        let settings = mode == Mode::Settings;
        let shell_style = match mode {
            Mode::Settings => WS_EX_APPWINDOW,
            Mode::Badge => WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            _ => WS_EX_TOOLWINDOW,
        };
        let ex_style = GetWindowLongPtrW(w, GWL_EXSTYLE);
        let shell_mask = WS_EX_APPWINDOW | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT;
        let next_ex = (ex_style & !(shell_mask.0 as isize)) | shell_style.0 as isize;
        // Explorer updates the taskbar button when a window with the new style is shown.
        if (ex_style ^ next_ex) & WS_EX_TOOLWINDOW.0 as isize != 0 && IsWindowVisible(w).as_bool() {
            let _ = SetWindowPos(
                w,
                None,
                0,
                0,
                0,
                0,
                SWP_HIDEWINDOW | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
            );
        }
        let mut flags = SWP_NOACTIVATE | SWP_NOCOPYBITS | SWP_SHOWWINDOW;
        if ex_style != next_ex {
            let _ = SetWindowLongPtrW(w, GWL_EXSTYLE, next_ex);
            flags |= SWP_FRAMECHANGED;
        }
        let style = GetWindowLongPtrW(w, GWL_STYLE);
        let mask = WS_CAPTION | WS_THICKFRAME | WS_SYSMENU | WS_MINIMIZEBOX;
        let mut borderless = (style & !(mask.0 as isize)) | WS_POPUP.0 as isize;
        if settings {
            borderless |= (WS_SYSMENU | WS_MINIMIZEBOX).0 as isize;
        }
        if style != borderless {
            let _ = SetWindowLongPtrW(w, GWL_STYLE, borderless);
            flags |= SWP_FRAMECHANGED;
        }
        if IsIconic(w).as_bool() {
            let _ = ShowWindow(w, SW_RESTORE);
        }
        let z_order = if settings {
            HWND_NOTOPMOST
        } else {
            HWND_TOPMOST
        };
        let _ = SetWindowPos(w, Some(z_order), x, y, width, height, flags);
    }
}

/// Apply Windows 11 DWM hardware-composited rounded corners and native flyout
/// elevation shadow when `rounded` is true, or disable rounding/shadow when
/// hidden or in fullscreen snip mode. Returns `true` if Win11 DWM rounding is active.
pub fn apply_dwm_panel_frame(
    hwnd: isize,
    rounded: bool,
    dark: bool,
    backdrop_style: crate::config::BackdropStyle,
) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{
        DWM_SYSTEMBACKDROP_TYPE, DWM_WINDOW_CORNER_PREFERENCE, DWMWA_BORDER_COLOR,
        DWMWA_COLOR_NONE, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_TRANSITIONS_FORCEDISABLED,
        DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
        DWMWCP_ROUND, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
    };
    use windows::Win32::UI::Controls::MARGINS;
    if hwnd == 0 {
        return false;
    }
    unsafe {
        let w = HWND(hwnd as *mut core::ffi::c_void);
        let dark_flag: i32 = i32::from(dark);
        // These popups resize to their content. DWM's window transition can leave
        // an outline of the previous rectangle around the new client surface.
        let disable_transitions = 1i32;
        let _ = DwmSetWindowAttribute(
            w,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            (&raw const disable_transitions).cast(),
            std::mem::size_of_val(&disable_transitions) as u32,
        );
        let _ = DwmSetWindowAttribute(
            w,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark_flag as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        );
        // Borderless WS_POPUP windows must extend the DWM glass sheet into the
        // client area for Mica / Acrylic system backdrops to render behind DX.
        let extend = rounded && backdrop_style != crate::config::BackdropStyle::Solid;
        let margins = if extend {
            MARGINS {
                cxLeftWidth: -1,
                cxRightWidth: -1,
                cyTopHeight: -1,
                cyBottomHeight: -1,
            }
        } else {
            MARGINS {
                cxLeftWidth: 0,
                cxRightWidth: 0,
                cyTopHeight: 0,
                cyBottomHeight: 0,
            }
        };
        let _ = DwmExtendFrameIntoClientArea(w, &margins);
        let backdrop = dwm_backdrop_type(backdrop_style);
        let _ = DwmSetWindowAttribute(
            w,
            DWMWA_SYSTEMBACKDROP_TYPE,
            (&raw const backdrop).cast(),
            std::mem::size_of::<DWM_SYSTEMBACKDROP_TYPE>() as u32,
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
        let border_color = DWMWA_COLOR_NONE;
        let _ = DwmSetWindowAttribute(
            w,
            DWMWA_BORDER_COLOR,
            &border_color as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );
        ok && rounded
    }
}

pub fn supports_system_backdrop() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        use winreg::{RegKey, enums::HKEY_LOCAL_MACHINE};
        let Ok(key) = RegKey::predef(HKEY_LOCAL_MACHINE)
            .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
        else {
            return false;
        };
        let build: String = key.get_value("CurrentBuildNumber").unwrap_or_default();
        windows_build_supports_system_backdrop(&build)
    })
}

fn windows_build_supports_system_backdrop(build: &str) -> bool {
    build.parse::<u32>().is_ok_and(|build| build >= 22_621)
}

fn dwm_backdrop_type(
    style: crate::config::BackdropStyle,
) -> windows::Win32::Graphics::Dwm::DWM_SYSTEMBACKDROP_TYPE {
    use windows::Win32::Graphics::Dwm::{DWMSBT_MAINWINDOW, DWMSBT_NONE, DWMSBT_TRANSIENTWINDOW};

    match style {
        crate::config::BackdropStyle::Solid => DWMSBT_NONE,
        crate::config::BackdropStyle::Mica => DWMSBT_MAINWINDOW,
        crate::config::BackdropStyle::Acrylic => DWMSBT_TRANSIENTWINDOW,
    }
}

/// Full image path owning `pid`, if accessible.
pub fn process_image_path(pid: u32) -> Option<String> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    use windows::core::PWSTR;

    if pid == 0 {
        return None;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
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
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }
}

/// Executable file name (e.g. `"Code.exe"`) owning `pid`.
pub fn process_name_for_pid(pid: u32) -> Option<String> {
    let full = process_image_path(pid)?;
    std::path::Path::new(&full)
        .file_name()
        .and_then(|s| s.to_str())
        .map(|s| s.to_string())
}

/// Executable file name (e.g. `"Code.exe"`) owning `hwnd`, used for per-app exclusion.
pub fn process_executable_name(hwnd: isize) -> Option<String> {
    process_name_for_pid(window_process_id(hwnd))
}

/// Win32 class name for `hwnd`.
pub fn window_class_name(hwnd: isize) -> Option<String> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::GetClassNameW;
    if hwnd == 0 {
        return None;
    }
    let mut buf = [0u16; 128];
    let len = unsafe { GetClassNameW(HWND(hwnd as *mut core::ffi::c_void), &mut buf) };
    if len <= 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

pub fn window_title(hwnd: isize) -> Option<String> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowTextLengthW, GetWindowTextW};
    if hwnd == 0 {
        return None;
    }
    let window = HWND(hwnd as *mut core::ffi::c_void);
    let length = unsafe { GetWindowTextLengthW(window) };
    if length <= 0 {
        return None;
    }
    let mut buffer = vec![0u16; length as usize + 1];
    let written = unsafe { GetWindowTextW(window, &mut buffer) };
    (written > 0).then(|| String::from_utf16_lossy(&buffer[..written as usize]))
}

pub fn window_root_at_point(x: i32, y: i32) -> isize {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, WindowFromPoint};
    let window = unsafe { WindowFromPoint(POINT { x, y }) };
    if window.0.is_null() {
        return 0;
    }
    unsafe { GetAncestor(window, GA_ROOT) }.0 as isize
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntegrityRelation {
    Accessible,
    ElevatedTarget,
    Unknown,
}

impl IntegrityRelation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accessible => "accessible",
            Self::ElevatedTarget => "elevated_target",
            Self::Unknown => "unknown",
        }
    }
}

fn query_token_elevated(process: windows::Win32::Foundation::HANDLE) -> Result<bool, u32> {
    use windows::Win32::Foundation::{CloseHandle, GetLastError, HANDLE};
    use windows::Win32::Security::{
        GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
    };
    use windows::Win32::System::Threading::OpenProcessToken;

    let mut token = HANDLE::default();
    unsafe {
        if OpenProcessToken(process, TOKEN_QUERY, &mut token).is_err() {
            return Err(GetLastError().0);
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut returned = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some((&raw mut elevation).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        );
        let err = GetLastError().0;
        let _ = CloseHandle(token);
        if ok.is_ok() {
            Ok(elevation.TokenIsElevated != 0)
        } else {
            Err(err)
        }
    }
}

/// Whether the current Glosyn process is running with elevated (Administrator) privileges.
pub fn is_current_process_elevated() -> Option<bool> {
    use windows::Win32::System::Threading::GetCurrentProcess;
    query_token_elevated(unsafe { GetCurrentProcess() }).ok()
}

/// Check whether `hwnd` belongs to an elevated process unreachable across UIPI
/// from the current process.
pub fn window_integrity_relation(hwnd: isize) -> IntegrityRelation {
    use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, GetLastError};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    let pid = window_process_id(hwnd);
    if pid == 0 || pid == std::process::id() {
        return IntegrityRelation::Accessible;
    }
    if is_current_process_elevated() == Some(true) {
        return IntegrityRelation::Accessible;
    }
    unsafe {
        let handle = match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(h) => h,
            Err(_) => {
                return if GetLastError() == ERROR_ACCESS_DENIED {
                    IntegrityRelation::ElevatedTarget
                } else {
                    IntegrityRelation::Unknown
                };
            }
        };
        let result = query_token_elevated(handle);
        let _ = CloseHandle(handle);
        match result {
            Ok(true) => IntegrityRelation::ElevatedTarget,
            Ok(false) => IntegrityRelation::Accessible,
            Err(code) if code == ERROR_ACCESS_DENIED.0 => IntegrityRelation::ElevatedTarget,
            Err(_) => IntegrityRelation::Unknown,
        }
    }
}

/// Whether the current system mouse cursor is an `IDC_IBEAM` text-selection cursor.
pub fn is_cursor_ibeam() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        CURSOR_SHOWING, CURSORINFO, GetCursorInfo, IDC_IBEAM, LoadCursorW,
    };
    unsafe {
        let Ok(ibeam) = LoadCursorW(None, IDC_IBEAM) else {
            return false;
        };
        let mut info = CURSORINFO {
            cbSize: std::mem::size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        GetCursorInfo(&mut info).is_ok()
            && (info.flags.0 & CURSOR_SHOWING.0) != 0
            && info.hCursor == ibeam
    }
}

/// Human-readable Windows OS build string for diagnostics.
pub fn windows_version_string() -> String {
    use winreg::{RegKey, enums::HKEY_LOCAL_MACHINE};
    let Ok(key) = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
    else {
        return "Windows (unknown)".into();
    };
    let display: String = key.get_value("DisplayVersion").unwrap_or_default();
    let build: String = key.get_value("CurrentBuildNumber").unwrap_or_default();
    let ubr: u32 = key.get_value("UBR").unwrap_or(0);
    let build_num: u32 = build.parse().unwrap_or(0);
    let os = if build_num >= 22000 {
        "Windows 11"
    } else if build_num > 0 {
        "Windows 10"
    } else {
        "Windows"
    };
    match (display.is_empty(), build.is_empty()) {
        (false, false) => format!("{os} {display} (Build {build}.{ubr})"),
        (true, false) => format!("{os} (Build {build}.{ubr})"),
        _ => os.into(),
    }
}

/// Whether `hwnd` belongs to the Windows desktop wallpaper or taskbar shell.
pub fn is_shell_window(hwnd: isize) -> bool {
    let Some(class) = window_class_name(hwnd) else {
        return hwnd == 0;
    };
    matches!(
        class.as_str(),
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FullscreenReason {
    None,
    D3dFullscreen,
    PresentationMode,
    BorderlessFullscreen,
}

impl FullscreenReason {
    pub fn is_busy(self) -> bool {
        self != Self::None
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::D3dFullscreen => "d3d_fullscreen",
            Self::PresentationMode => "presentation_mode",
            Self::BorderlessFullscreen => "borderless_fullscreen",
        }
    }
}

/// Visible window rectangle via DWM extended frame bounds, falling back to `GetWindowRect`.
pub fn visible_window_rect(hwnd: isize) -> Option<(i32, i32, i32, i32)> {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
    if hwnd == 0 {
        return None;
    }
    let mut rect = RECT::default();
    let dwm_ok = unsafe {
        DwmGetWindowAttribute(
            HWND(hwnd as *mut core::ffi::c_void),
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut rect).cast(),
            std::mem::size_of::<RECT>() as u32,
        )
        .is_ok()
    };
    if dwm_ok && rect.right > rect.left && rect.bottom > rect.top {
        return Some((rect.left, rect.top, rect.right, rect.bottom));
    }
    window_rect(hwnd)
}

fn is_borderless_fullscreen_window(
    style: u32,
    zoomed: bool,
    visible: (i32, i32, i32, i32),
    monitor: (i32, i32, i32, i32),
) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{WS_CAPTION, WS_THICKFRAME};
    // Maximized or resizable custom-chrome windows (VS Code, Chrome, Electron,
    // Terminal) strip WS_CAPTION or fill the monitor on auto-hide/secondary screens
    // but are ordinary desktop windows, not exclusive/borderless fullscreen apps.
    if zoomed || (style & WS_CAPTION.0 != 0) || (style & WS_THICKFRAME.0 != 0) {
        return false;
    }
    let (left, top, right, bottom) = visible;
    let (ml, mt, mr, mb) = monitor;
    left <= ml && top <= mt && right >= mr && bottom >= mb
}

/// Inspect why the current foreground window is (or is not) considered fullscreen busy.
pub fn fullscreen_reason() -> FullscreenReason {
    use windows::Win32::Foundation::{HWND, POINT};
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, MonitorFromWindow,
    };
    use windows::Win32::UI::Shell::{
        QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_STYLE, GetCursorPos, GetWindowLongPtrW, IsZoomed,
    };

    unsafe {
        let fg = foreground_window();
        if fg == 0 || window_process_id(fg) == std::process::id() || is_shell_window(fg) {
            return FullscreenReason::None;
        }
        let mut cursor = POINT::default();
        let cursor_on_foreground_monitor = GetCursorPos(&mut cursor).is_ok()
            && MonitorFromWindow(HWND(fg as *mut core::ffi::c_void), MONITOR_DEFAULTTONEAREST)
                == MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST);
        if cursor_on_foreground_monitor && let Ok(state) = SHQueryUserNotificationState() {
            if state == QUNS_RUNNING_D3D_FULL_SCREEN {
                return FullscreenReason::D3dFullscreen;
            }
            if state == QUNS_PRESENTATION_MODE {
                return FullscreenReason::PresentationMode;
            }
        }
        let Some(visible) = visible_window_rect(fg) else {
            return FullscreenReason::None;
        };
        let w = HWND(fg as *mut core::ffi::c_void);
        let style = GetWindowLongPtrW(w, GWL_STYLE) as u32;
        let zoomed = IsZoomed(w).as_bool();
        let hmon = MonitorFromWindow(w, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(hmon, &mut mi).as_bool() {
            return FullscreenReason::None;
        }
        let monitor = (
            mi.rcMonitor.left,
            mi.rcMonitor.top,
            mi.rcMonitor.right,
            mi.rcMonitor.bottom,
        );
        if is_borderless_fullscreen_window(style, zoomed, visible, monitor) {
            FullscreenReason::BorderlessFullscreen
        } else {
            FullscreenReason::None
        }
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
        // Let external windows restore the child control that owned the selection.
        if window_process_id(hwnd) == std::process::id() {
            let _ = SetFocus(Some(window));
        }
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
    TranslateClipboard,
    Settings,
    CheckUpdate,
    ToggleMinimal,
    TogglePauseSelection,
    TogglePinFollow,
    Quit,
}

#[derive(Clone, Default)]
pub struct TrayMenuState {
    pub panel_hotkey: String,
    pub selection_hotkey: String,
    pub ocr_hotkey: String,
    pub minimal_hotkey: String,
    pub update_label: Option<String>,
    pub warning: Option<String>,
    pub minimal_default: bool,
    pub selection_paused: bool,
    pub pin_follow_selection: bool,
}

const TRAY_CMD_OPEN: u32 = 1001;
const TRAY_CMD_OCR: u32 = 1002;
const TRAY_CMD_SETTINGS: u32 = 1003;
const TRAY_CMD_QUIT: u32 = 1004;
const TRAY_CMD_SELECTION: u32 = 1005;
const TRAY_CMD_UPDATE: u32 = 1006;
const TRAY_CMD_TRANSLATE_CLIPBOARD: u32 = 1007;
const TRAY_CMD_TOGGLE_MINIMAL: u32 = 1008;
const TRAY_CMD_TOGGLE_PAUSE_SELECTION: u32 = 1009;
const TRAY_CMD_TOGGLE_PIN_FOLLOW: u32 = 1010;

fn tray_action_from_cmd(cmd: i32) -> Option<TrayMenuAction> {
    match cmd as u32 {
        TRAY_CMD_OPEN => Some(TrayMenuAction::Open),
        TRAY_CMD_SELECTION => Some(TrayMenuAction::Selection),
        TRAY_CMD_OCR => Some(TrayMenuAction::Ocr),
        TRAY_CMD_TRANSLATE_CLIPBOARD => Some(TrayMenuAction::TranslateClipboard),
        TRAY_CMD_SETTINGS => Some(TrayMenuAction::Settings),
        TRAY_CMD_UPDATE => Some(TrayMenuAction::CheckUpdate),
        TRAY_CMD_TOGGLE_MINIMAL => Some(TrayMenuAction::ToggleMinimal),
        TRAY_CMD_TOGGLE_PAUSE_SELECTION => Some(TrayMenuAction::TogglePauseSelection),
        TRAY_CMD_TOGGLE_PIN_FOLLOW => Some(TrayMenuAction::TogglePinFollow),
        TRAY_CMD_QUIT => Some(TrayMenuAction::Quit),
        _ => None,
    }
}

/// Create a tiny hidden Win32 window on the current thread to host
/// `TrackPopupMenu` safely without re-entering the renderer’s window procedure.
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
        AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, MF_CHECKED, MF_GRAYED,
        MF_SEPARATOR, MF_STRING, PostMessageW, SetForegroundWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN,
        TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WM_NULL,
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
        let clipboard_text = to_wide("翻译剪贴板");
        let settings_text = to_wide("偏好设置…");
        let update_text = to_wide(state.update_label.as_deref().unwrap_or("检查更新…"));
        let minimal_text = with_hk("默认极简浮窗", &state.minimal_hotkey);
        let pause_text = to_wide("暂停自动划词（免打扰）");
        let pin_follow_label = if state.pin_follow_selection && state.selection_paused {
            "固定窗口跟随划词（已暂停）"
        } else {
            "固定窗口跟随划词"
        };
        let pin_follow_text = to_wide(pin_follow_label);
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
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            TRAY_CMD_TRANSLATE_CLIPBOARD as usize,
            PCWSTR(clipboard_text.as_ptr()),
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
        let minimal_flags = if state.minimal_default {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        let _ = AppendMenuW(
            menu,
            minimal_flags,
            TRAY_CMD_TOGGLE_MINIMAL as usize,
            PCWSTR(minimal_text.as_ptr()),
        );
        let pause_flags = if state.selection_paused {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        let _ = AppendMenuW(
            menu,
            pause_flags,
            TRAY_CMD_TOGGLE_PAUSE_SELECTION as usize,
            PCWSTR(pause_text.as_ptr()),
        );
        let pin_follow_flags = if state.pin_follow_selection {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        let _ = AppendMenuW(
            menu,
            pin_follow_flags,
            TRAY_CMD_TOGGLE_PIN_FOLLOW as usize,
            PCWSTR(pin_follow_text.as_ptr()),
        );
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
    fn maps_configured_backdrops_to_dwm_values() {
        assert_eq!(dwm_backdrop_type(crate::config::BackdropStyle::Solid).0, 1);
        assert_eq!(dwm_backdrop_type(crate::config::BackdropStyle::Mica).0, 2);
        assert_eq!(
            dwm_backdrop_type(crate::config::BackdropStyle::Acrylic).0,
            3
        );
    }

    #[test]
    fn enables_system_backdrop_only_on_supported_windows_builds() {
        assert!(!windows_build_supports_system_backdrop("19045"));
        assert!(!windows_build_supports_system_backdrop("22000"));
        assert!(windows_build_supports_system_backdrop("22621"));
        assert!(windows_build_supports_system_backdrop("26100"));
        assert!(!windows_build_supports_system_backdrop("unknown"));
    }

    #[test]
    fn system_state_cache_returns_updated_proxy_and_theme_values() {
        let state = SystemStateCache {
            apps_dark: AtomicBool::new(true),
            system_dark: AtomicBool::new(false),
            transparency: AtomicBool::new(true),
            proxy: RwLock::new(Some("http://127.0.0.1:8080".into())),
        };
        assert_eq!(
            cached_system_proxy_url(&state),
            Some("http://127.0.0.1:8080".into())
        );
        assert!(state.apps_dark.load(Ordering::Relaxed));
        assert!(!state.system_dark.load(Ordering::Relaxed));
        assert!(state.transparency.load(Ordering::Relaxed));

        *state.proxy.write().unwrap() = Some("http://127.0.0.1:9090".into());
        state.apps_dark.store(false, Ordering::Relaxed);
        state.transparency.store(false, Ordering::Relaxed);
        assert_eq!(
            cached_system_proxy_url(&state),
            Some("http://127.0.0.1:9090".into())
        );
        assert!(!state.apps_dark.load(Ordering::Relaxed));
        assert!(!state.transparency.load(Ordering::Relaxed));
    }

    #[test]
    fn native_badge_frames_are_premultiplied_and_cache_sized() {
        for dark in [false, true] {
            let pixels = badge_frame(30, dark);
            assert_eq!(pixels.len(), 30 * 30 * 4);
            assert_eq!(pixels[3], 0);
            assert_eq!(pixels[29 * 30 * 4 + 3], 0);
            assert_eq!(pixels[(15 * 30 + 15) * 4 + 3], 255);
            assert!(pixels.chunks(4).all(|pixel| {
                pixel[0] <= pixel[3] && pixel[1] <= pixel[3] && pixel[2] <= pixel[3]
            }));
        }
    }

    proptest::proptest! {
        #[test]
        fn autostart_failure_never_commits_settings_or_claims_success(previous in proptest::prelude::any::<bool>()) {
            let saved = std::cell::Cell::new(false);
            let result = commit_autostart(&previous, &!previous,
                |_| Err("registry denied".into()),
                || { saved.set(true); Ok(()) },
            );
            proptest::prop_assert!(result.is_err());
            proptest::prop_assert!(!saved.get());
        }
    }

    proptest::proptest! {
        #[test]
        fn failed_settings_restore_the_exact_previous_autostart_value(
            previous in proptest::option::of(proptest::collection::vec(proptest::prelude::any::<u8>(), 0..100)),
            desired in proptest::option::of(proptest::collection::vec(proptest::prelude::any::<u8>(), 0..100)),
            rollback_fails in proptest::prelude::any::<bool>(),
        ) {
            let registry = std::cell::RefCell::new(previous.clone());
            let writes = std::cell::Cell::new(0);
            let result = commit_autostart(&previous, &desired, |value| {
                writes.set(writes.get() + 1);
                if rollback_fails && writes.get() == 2 { return Err("rollback denied".into()); }
                *registry.borrow_mut() = value.clone();
                Ok(())
            }, || {
                assert_eq!(*registry.borrow(), desired);
                Err("settings write failed".into())
            });
            let error = result.unwrap_err();
            proptest::prop_assert!(error.contains("settings write failed"));
            if rollback_fails { proptest::prop_assert!(error.contains("rollback denied")); }
            else { proptest::prop_assert_eq!(&*registry.borrow(), &previous); }
        }
    }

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
            tray_action_from_cmd(TRAY_CMD_TRANSLATE_CLIPBOARD as i32),
            Some(TrayMenuAction::TranslateClipboard)
        );
        assert_eq!(
            tray_action_from_cmd(TRAY_CMD_TOGGLE_MINIMAL as i32),
            Some(TrayMenuAction::ToggleMinimal)
        );
        assert_eq!(
            tray_action_from_cmd(TRAY_CMD_TOGGLE_PAUSE_SELECTION as i32),
            Some(TrayMenuAction::TogglePauseSelection)
        );
        assert_eq!(
            tray_action_from_cmd(TRAY_CMD_TOGGLE_PIN_FOLLOW as i32),
            Some(TrayMenuAction::TogglePinFollow)
        );
        assert_eq!(
            tray_action_from_cmd(TRAY_CMD_UPDATE as i32),
            Some(TrayMenuAction::CheckUpdate)
        );
        assert_eq!(
            tray_action_from_cmd(TRAY_CMD_QUIT as i32),
            Some(TrayMenuAction::Quit)
        );
    }

    #[test]
    fn recognizes_glosyn_handoff_image_names_and_rejects_spoofs() {
        let token = uuid::Uuid::new_v4().to_string();
        assert!(is_glosyn_handoff_image(
            std::path::Path::new("glosyn.exe"),
            None
        ));
        assert!(is_glosyn_handoff_image(
            std::path::Path::new(&format!("glosyn.exe.glosyn-update-{token}.old")),
            None
        ));
        assert!(is_glosyn_handoff_image(
            std::path::Path::new(&format!("custom.exe.glosyn-update-{token}.old")),
            Some("Custom.exe")
        ));
        assert!(!is_glosyn_handoff_image(
            std::path::Path::new("notepad.exe"),
            Some("custom.exe")
        ));
        assert!(!is_glosyn_handoff_image(
            std::path::Path::new("glosyn.exe.glosyn-update-not-a-guid.old"),
            None
        ));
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

    #[test]
    fn borderless_fullscreen_ignores_maximized_or_resizable_desktop_apps() {
        use windows::Win32::UI::WindowsAndMessaging::{WS_CAPTION, WS_POPUP, WS_THICKFRAME};
        let mon = (0, 0, 1920, 1080);
        // True borderless fullscreen popup game/video:
        assert!(is_borderless_fullscreen_window(WS_POPUP.0, false, mon, mon));
        // Maximized custom-chrome app (e.g. VS Code / Electron / Chrome) on auto-hide/secondary monitor:
        assert!(!is_borderless_fullscreen_window(WS_POPUP.0, true, mon, mon));
        // Resizable borderless app (has WS_THICKFRAME):
        assert!(!is_borderless_fullscreen_window(
            WS_POPUP.0 | WS_THICKFRAME.0,
            false,
            mon,
            mon
        ));
        // Standard captioned window:
        assert!(!is_borderless_fullscreen_window(
            WS_CAPTION.0,
            false,
            mon,
            mon
        ));
        // Non-fullscreen popup covering only work area:
        assert!(!is_borderless_fullscreen_window(
            WS_POPUP.0,
            false,
            (0, 0, 1920, 1032),
            mon
        ));
    }
}
