//! Windows-specific helpers shared by the application shell.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

mod toolbar;
pub(crate) use crate::config::BadgeAction;
pub(crate) use toolbar::{BadgeClick, NativeBadgeFrame};
use toolbar::{Selected, Surface};

#[cfg(not(test))]
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

#[cfg(test)]
thread_local! {
    static TEST_LOGIN: std::cell::RefCell<Option<winreg::RegValue>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn warm_graphics_driver() -> std::sync::mpsc::Sender<()> {
    use windows::Win32::Graphics::{
        Direct3D::{
            D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0,
            D3D_FEATURE_LEVEL_11_1,
        },
        Direct3D11::{D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice},
    };
    let (until_window_ready, release) = std::sync::mpsc::channel();
    let start = std::thread::Builder::new()
        .name("graphics-warmup".into())
        .spawn(move || {
            let mut device = None;
            let result = unsafe {
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_HARDWARE,
                    Default::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&[
                        D3D_FEATURE_LEVEL_11_1,
                        D3D_FEATURE_LEVEL_11_0,
                        D3D_FEATURE_LEVEL_10_1,
                    ]),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    None,
                )
            };
            if let Err(error) = result {
                crate::diagnostics::warn(
                    crate::diagnostics::Category::System,
                    "graphics_warmup_failed",
                    serde_json::json!({"reason": error.to_string()}),
                );
                return;
            }
            let _ = release.recv();
            drop(device);
        });
    if let Err(error) = start {
        crate::diagnostics::warn(
            crate::diagnostics::Category::System,
            "graphics_worker_failed",
            serde_json::json!({"reason": error.to_string()}),
        );
    }
    until_window_ready
}

fn login_command(
    mode: crate::config::LoginMode,
    exe: &std::path::Path,
) -> Result<Option<winreg::RegValue>, String> {
    use crate::config::LoginMode;
    use std::os::windows::ffi::OsStrExt;
    use winreg::types::ToRegValue;
    if mode == LoginMode::Off {
        return Ok(None);
    }
    let mut command = std::ffi::OsString::from("\"");
    command.push(exe);
    command.push("\"");
    if mode == LoginMode::Tray {
        command.push(" --hidden");
    }
    if command.encode_wide().count() > 260 {
        return Err("登录启动命令超过 260 个字符，请将 Glosyn 移至较短的路径。".into());
    }
    Ok(Some(command.to_reg_value()))
}

#[cfg(test)]
fn test_login_copy(value: &Option<winreg::RegValue>) -> Option<winreg::RegValue> {
    value.as_ref().map(|entry| winreg::RegValue {
        bytes: entry.bytes.clone(),
        vtype: entry.vtype.clone(),
    })
}

#[cfg(test)]
fn read_autostart() -> Result<Option<winreg::RegValue>, String> {
    Ok(TEST_LOGIN.with_borrow(test_login_copy))
}

#[cfg(not(test))]
fn read_autostart() -> Result<Option<winreg::RegValue>, String> {
    use winreg::{
        RegKey,
        enums::{HKEY_CURRENT_USER, KEY_QUERY_VALUE},
    };
    match RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(RUN_KEY, KEY_QUERY_VALUE)
        .and_then(|key| key.get_raw_value("glosyn"))
    {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("无法读取登录启动项：{error}")),
    }
}

fn desired_autostart(mode: crate::config::LoginMode) -> Result<Option<winreg::RegValue>, String> {
    let exe = std::env::current_exe().map_err(|error| format!("无法读取程序路径：{error}"))?;
    login_command(mode, &exe)
}

fn verify_autostart(expected: &Option<winreg::RegValue>) -> Result<(), String> {
    let actual = read_autostart()?;
    if &actual == expected {
        return Ok(());
    }
    match (actual, expected) {
        (None, _) => Err("登录启动项尚未登记。".into()),
        (_, None) => Err("仍有已登记的登录启动项。".into()),
        _ => Err("登录启动路径或启动参数已变更。".into()),
    }
}

pub fn check_autostart(mode: crate::config::LoginMode) -> Result<(), String> {
    verify_autostart(&desired_autostart(mode)?)
}

fn startup_disabled(bytes: &[u8]) -> Result<bool, String> {
    match bytes {
        [2 | 6, 0, 0, 0, ..] => Ok(false),
        [3 | 7, 0, 0, 0, ..] => Ok(true),
        _ => Err("无法识别 Windows 登录启动状态。".into()),
    }
}

#[cfg(test)]
pub(crate) fn windows_startup_disabled() -> Result<bool, String> {
    startup_disabled(&[2, 0, 0, 0])
}

#[cfg(not(test))]
pub(crate) fn windows_startup_disabled() -> Result<bool, String> {
    use winreg::{
        RegKey,
        enums::{HKEY_CURRENT_USER, KEY_QUERY_VALUE, REG_BINARY},
    };
    let state = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run",
            KEY_QUERY_VALUE,
        )
        .and_then(|key| key.get_raw_value("glosyn"));
    match state {
        Ok(value) if value.vtype == REG_BINARY => startup_disabled(&value.bytes),
        Ok(_) => Err("Windows 登录启动状态格式异常。".into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("无法读取 Windows 登录启动状态：{error}")),
    }
}

fn commit_autostart<T>(
    previous: &T,
    desired: &T,
    mut write: impl FnMut(&T) -> Result<(), String>,
    verify: impl Fn(&T) -> Result<(), String>,
    persist: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    write(desired)?;
    if let Err(mut error) = verify(desired).and_then(|()| persist()) {
        if let Err(rollback) = write(previous).and_then(|()| verify(previous)) {
            error.push_str(&format!("；还原登录启动项失败：{rollback}"));
        }
        return Err(error);
    }
    Ok(())
}

pub fn save_with_autostart(
    mode: Option<crate::config::LoginMode>,
    persist: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let Some(mode) = mode else {
        return persist();
    };
    let desired = desired_autostart(mode)?;
    let previous = read_autostart()?;
    if previous == desired {
        return persist();
    }
    commit_autostart(
        &previous,
        &desired,
        write_autostart,
        verify_autostart,
        persist,
    )
}

#[cfg(test)]
fn write_autostart(value: &Option<winreg::RegValue>) -> Result<(), String> {
    TEST_LOGIN.set(test_login_copy(value));
    Ok(())
}

#[cfg(not(test))]
fn write_autostart(value: &Option<winreg::RegValue>) -> Result<(), String> {
    use winreg::{
        RegKey,
        enums::{HKEY_CURRENT_USER, KEY_SET_VALUE},
    };
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey_with_flags(RUN_KEY, KEY_SET_VALUE)
        .map_err(|error| format!("无法打开登录启动项：{error}"))?;
    let result = match value {
        Some(value) => key.set_raw_value("glosyn", value),
        None => match key.delete_value("glosyn") {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        },
    };
    result.map_err(|error| format!("无法更新登录启动项：{error}"))
}

/// Whether Windows apps should use their dark appearance.
pub fn is_dark_mode() -> bool {
    system_state().apps_dark.load(Ordering::Relaxed)
}

/// Whether the Windows shell / taskbar uses dark appearance (independent of app theme).
pub fn is_system_dark_mode() -> bool {
    system_state().system_dark.load(Ordering::Relaxed)
}

pub(crate) fn system_dark_snapshot() -> bool {
    read_theme_state().1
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WakeupAction {
    Bubble,
    Settings,
    Restart,
}

fn auto_reset_event(name: Option<&str>) -> Result<OwnedHandle, String> {
    use windows::Win32::System::Threading::CreateEventW;
    use windows::core::PCWSTR;

    let wide = name.map(|name| name.encode_utf16().chain([0]).collect::<Vec<_>>());
    let name = wide
        .as_ref()
        .map_or(PCWSTR::null(), |wide| PCWSTR(wide.as_ptr()));
    let event = unsafe { CreateEventW(None, false, false, name) }
        .map_err(|error| format!("创建唤醒事件失败：{error}"))?;
    Ok(unsafe { OwnedHandle::from_raw_handle(event.0) })
}

pub(crate) struct ResidentWake(OwnedHandle);

impl ResidentWake {
    pub(crate) fn new() -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self(auto_reset_event(None)?)))
    }

    pub(crate) fn notify(&self) {
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::Threading::SetEvent;

        unsafe { SetEvent(HANDLE(self.0.as_raw_handle())) }.expect("resident wake event");
    }

    #[cfg(test)]
    pub(crate) fn take_notification(&self) -> bool {
        use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
        use windows::Win32::System::Threading::WaitForSingleObject;

        unsafe { WaitForSingleObject(HANDLE(self.0.as_raw_handle()), 0) == WAIT_OBJECT_0 }
    }
}

impl std::task::Wake for ResidentWake {
    fn wake(self: Arc<Self>) {
        self.notify();
    }
}

pub(crate) struct WakeupEvents([OwnedHandle; 3]);

impl WakeupEvents {
    pub(crate) fn new() -> Result<Self, String> {
        Ok(Self([
            auto_reset_event(Some(WAKEUP_BUBBLE_EVENT))?,
            auto_reset_event(Some(WAKEUP_SETTINGS_EVENT))?,
            auto_reset_event(Some(WAKEUP_RESTART_EVENT))?,
        ]))
    }

    fn handles(&self) -> [windows::Win32::Foundation::HANDLE; 3] {
        self.0
            .each_ref()
            .map(|event| windows::Win32::Foundation::HANDLE(event.as_raw_handle()))
    }

    fn action(index: u32) -> Option<WakeupAction> {
        match index {
            0 => Some(WakeupAction::Bubble),
            1 => Some(WakeupAction::Settings),
            2 => Some(WakeupAction::Restart),
            _ => None,
        }
    }

    pub(crate) fn wait_for_input(
        &self,
        wake: &ResidentWake,
        timeout: Option<std::time::Duration>,
    ) -> Result<Option<WakeupAction>, String> {
        use windows::Win32::Foundation::{HANDLE, WAIT_FAILED, WAIT_OBJECT_0};
        use windows::Win32::System::Threading::INFINITE;
        use windows::Win32::UI::WindowsAndMessaging::{
            MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, QS_ALLINPUT,
        };

        let [bubble, settings, restart] = self.handles();
        let handles = [bubble, settings, restart, HANDLE(wake.0.as_raw_handle())];
        let millis = timeout.map_or(INFINITE, |duration| {
            duration
                .as_nanos()
                .div_ceil(1_000_000)
                .min(u128::from(INFINITE - 1)) as u32
        });
        let result = unsafe {
            MsgWaitForMultipleObjectsEx(Some(&handles), millis, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        };
        if result == WAIT_FAILED {
            return Err(format!("常驻消息等待失败：{}", io::Error::last_os_error()));
        }
        Ok(Self::action(result.0 - WAIT_OBJECT_0.0))
    }
}

pub fn spawn_wakeup_listener(on_wake: impl Fn(bool, bool) + Send + 'static) {
    use windows::Win32::Foundation::WAIT_OBJECT_0;
    use windows::Win32::System::Threading::{INFINITE, WaitForMultipleObjects};

    std::thread::spawn(move || {
        let Ok(events) = WakeupEvents::new() else {
            return;
        };
        let handles = events.handles();
        loop {
            let wait = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
            match WakeupEvents::action(wait.0 - WAIT_OBJECT_0.0) {
                Some(WakeupAction::Bubble) => on_wake(false, false),
                Some(WakeupAction::Settings) => on_wake(false, true),
                Some(WakeupAction::Restart) => on_wake(true, false),
                None => break,
            }
        }
    });
}

static INSTANCE_MUTEX: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// Keep a second process from adding a duplicate tray icon and hotkeys. The
/// named mutex handle is intentionally kept alive until shutdown or self-update.
pub fn ensure_single_instance(takeover: bool) -> Result<bool, String> {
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
                if GetLastError() == ERROR_ALREADY_EXISTS && !(takeover && take_instance(handle)) {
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

fn take_instance(handle: windows::Win32::Foundation::HANDLE) -> bool {
    use windows::Win32::Foundation::{WAIT_ABANDONED, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::WaitForSingleObject;
    matches!(
        unsafe { WaitForSingleObject(handle, 0) },
        WAIT_OBJECT_0 | WAIT_ABANDONED
    )
}

pub(crate) fn handoff_instance(release: bool) -> Result<(), String> {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Threading::ReleaseMutex;
    let raw = INSTANCE_MUTEX.load(std::sync::atomic::Ordering::SeqCst);
    if raw == 0 {
        return Ok(());
    }
    let handle = HANDLE(raw as *mut _);
    if release {
        unsafe { ReleaseMutex(handle) }.map_err(|error| format!("无法交接单实例锁：{error}"))
    } else if take_instance(handle) {
        Ok(())
    } else {
        Err("旧版未能重新取得单实例锁，请关闭其他 Glosyn 实例。".into())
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
type BadgeClickHandler = Arc<dyn Fn(BadgeClick) + Send + Sync>;
type BadgeHoverHandler = Arc<dyn Fn() + Send + Sync>;
type BadgeFrameCache = std::collections::HashMap<(bool, u32), Vec<u8>>;
static BADGE_CLICK_HANDLER: OnceLock<Mutex<Option<BadgeClickHandler>>> = OnceLock::new();
static BADGE_HOVER_HANDLER: OnceLock<Mutex<Option<BadgeHoverHandler>>> = OnceLock::new();
static BADGE_HOVER_TRACKING: AtomicBool = AtomicBool::new(false);
static BADGE_MENU_ACTIVE: AtomicBool = AtomicBool::new(false);
static BADGE_FRAMES: OnceLock<Mutex<BadgeFrameCache>> = OnceLock::new();
static BADGE_CLASS: OnceLock<bool> = OnceLock::new();
static NATIVE_BADGE_FRAME: Mutex<Option<NativeBadgeFrame>> = Mutex::new(None);
static BADGE_HOVER: Mutex<Option<BadgeClick>> = Mutex::new(None);
static BADGE_PRESS: Mutex<Option<BadgeClick>> = Mutex::new(None);

pub fn set_main_window(hwnd: isize) {
    MAIN_WINDOW.store(hwnd, std::sync::atomic::Ordering::Release);
}

pub fn main_window() -> isize {
    MAIN_WINDOW.load(std::sync::atomic::Ordering::Acquire)
}

pub fn set_badge_click_handler(handler: impl Fn(BadgeClick) + Send + Sync + 'static) {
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

pub fn pump_thread_messages() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage, WM_QUIT,
    };

    let mut message = MSG::default();
    unsafe {
        for _ in 0..64 {
            if !PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                break;
            }
            if message.message == WM_QUIT {
                return false;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    true
}

pub fn show_native_badge(frame: &NativeBadgeFrame) -> Result<(), String> {
    if NATIVE_BADGE.load(Ordering::Acquire) != 0
        && NATIVE_BADGE_FRAME
            .lock()
            .is_ok_and(|current| current.as_ref() == Some(frame))
    {
        set_main_window(NATIVE_BADGE.load(Ordering::Acquire));
        return Ok(());
    }
    *BADGE_HOVER.lock().map_err(|_| "划词悬停状态不可用。")? = None;
    *BADGE_PRESS.lock().map_err(|_| "划词点击状态不可用。")? = None;
    draw_native_badge(frame, None)?;
    *NATIVE_BADGE_FRAME
        .lock()
        .map_err(|_| "划词窗口状态不可用。")? = Some(frame.clone());
    Ok(())
}

fn draw_native_badge(frame: &NativeBadgeFrame, hover: Option<BadgeClick>) -> Result<(), String> {
    use windows::Win32::Foundation::{HWND, POINT, SIZE};
    use windows::Win32::Graphics::Gdi::{
        AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
        CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, HGDIOBJ,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, HWND_TOPMOST, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_SHOWWINDOW,
        SetWindowPos, ShowWindow, ULW_ALPHA, UpdateLayeredWindow, WS_EX_LAYERED, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    };
    use windows::core::PCWSTR;

    let (left, top, width, height) = (frame.left, frame.top, frame.width, frame.height);
    if width <= 0 || height <= 0 {
        return Err("划词窗口尺寸无效。".into());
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
                left,
                top,
                width,
                height,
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

    let icon = if frame.micro_icon {
        let (size, dark) = (height as u32, frame.dark);
        let frames = BADGE_FRAMES.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
        let mut frames = frames.lock().map_err(|_| "原生微图标缓存不可用。")?;
        Some(
            frames
                .entry((dark, size))
                .or_insert_with(|| badge_frame(size, dark))
                .clone(),
        )
    } else {
        None
    };

    let byte_count = (width * height * 4) as usize;
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: byte_count as u32,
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
    let surface = Surface(dc);
    let bitmap = Selected::new(dc, HGDIOBJ(bitmap.0))?;
    let pixels = unsafe { std::slice::from_raw_parts_mut(dib_bits.cast::<u8>(), byte_count) };
    if let Some(icon) = icon {
        pixels.copy_from_slice(&icon);
    } else {
        frame.paint(dc, pixels, hover)?;
    }
    let destination = POINT { x: left, y: top };
    let dimensions = SIZE {
        cx: width,
        cy: height,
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
    drop(bitmap);
    drop(surface);
    update.map_err(|error| format!("无法绘制划词窗口：{error}"))?;
    unsafe {
        let positioned = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            left,
            top,
            width,
            height,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        if positioned.is_err() {
            return Err("无法定位原生微图标。".into());
        }
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    set_main_window(hwnd.0 as isize);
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

fn badge_menu_action(items: &[BadgeAction], command: i32) -> Option<BadgeAction> {
    let index = usize::try_from(command).ok()?.checked_sub(1)?;
    items.get(index).copied()
}

pub fn resolve_badge_click(click: BadgeClick) -> Result<Option<BadgeAction>, String> {
    let result = match click {
        BadgeClick::Run(action) => Ok(Some(action)),
        BadgeClick::Menu => show_badge_menu(),
    };
    hide_native_badge();
    result
}

pub fn show_badge_menu() -> Result<Option<BadgeAction>, String> {
    use windows::Win32::Foundation::{HWND, POINT};
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, MF_STRING, TPM_LEFTALIGN,
        TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu,
    };
    use windows::core::HSTRING;

    let raw = NATIVE_BADGE.load(Ordering::Acquire);
    if raw == 0 || !BADGE_MENU_ACTIVE.load(Ordering::Acquire) {
        return Ok(None);
    }
    let items = NATIVE_BADGE_FRAME
        .lock()
        .map_err(|_| "划词窗口状态不可用。")?
        .as_ref()
        .ok_or("划词菜单已关闭。")?
        .menu
        .clone();
    let owner = HWND(raw as *mut core::ffi::c_void);
    let mut point = POINT::default();
    unsafe {
        GetCursorPos(&mut point).map_err(|error| error.to_string())?;
        let menu = CreatePopupMenu().map_err(|error| error.to_string())?;
        let populated = items.iter().enumerate().try_for_each(|(index, action)| {
            AppendMenuW(menu, MF_STRING, index + 1, &HSTRING::from(action.label()))
        });
        let selected = populated.map(|()| {
            TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_LEFTALIGN | TPM_RIGHTBUTTON,
                point.x,
                point.y,
                None,
                owner,
                None,
            )
        });
        DestroyMenu(menu).map_err(|error| error.to_string())?;
        selected
            .map(|command| badge_menu_action(&items, command.0))
            .map_err(|error| format!("无法创建划词菜单：{error}"))
    }
}

pub(crate) fn badge_menu_active() -> bool {
    BADGE_MENU_ACTIVE.load(Ordering::Acquire)
}

pub fn badge_hover_active() -> bool {
    badge_can_prewarm(
        BADGE_HOVER_TRACKING.load(Ordering::Acquire),
        badge_menu_active(),
    )
}

fn badge_can_prewarm(tracking: bool, menu_active: bool) -> bool {
    tracking && !menu_active
}

fn badge_hit(position: isize) -> Option<BadgeClick> {
    let horizontal = position as i16 as i32;
    let vertical = (position >> 16) as i16 as i32;
    NATIVE_BADGE_FRAME
        .lock()
        .ok()?
        .as_ref()?
        .hit(horizontal, vertical)
}

fn update_badge_hover(next: Option<BadgeClick>) {
    let Ok(mut hover) = BADGE_HOVER.lock() else {
        return;
    };
    if *hover == next {
        return;
    }
    *hover = next;
    drop(hover);
    let frame = NATIVE_BADGE_FRAME
        .lock()
        .ok()
        .and_then(|current| current.clone());
    if let Some(frame) = frame
        && !frame.micro_icon
        && let Err(error) = draw_native_badge(&frame, next)
    {
        crate::diagnostics::warn(
            crate::diagnostics::Category::Trigger,
            "toolbar_redraw_failed",
            serde_json::json!({ "reason": error }),
        );
    }
}

unsafe extern "system" fn native_badge_window_proc(
    hwnd: windows::Win32::Foundation::HWND,
    message: u32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::Foundation::LRESULT;
    use windows::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, KillTimer, MA_NOACTIVATE, SetTimer, WM_DESTROY, WM_LBUTTONDOWN,
        WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_TIMER,
    };

    const HOVER_TIMER_ID: usize = 1;
    const WM_MOUSELEAVE_MESSAGE: u32 = 0x02A3;

    if message == WM_LBUTTONDOWN {
        if let Ok(mut press) = BADGE_PRESS.lock() {
            *press = badge_hit(lparam.0);
        }
        return LRESULT(0);
    }
    if message == WM_MOUSEMOVE && !badge_menu_active() {
        update_badge_hover(badge_hit(lparam.0));
    }
    if message == WM_MOUSELEAVE_MESSAGE {
        update_badge_hover(None);
        if let Ok(mut press) = BADGE_PRESS.lock() {
            *press = None;
        }
    }
    if message == WM_MOUSEMOVE
        && !BADGE_MENU_ACTIVE.load(Ordering::Acquire)
        && wparam.0 & 0x0002 == 0
        && !BADGE_HOVER_TRACKING.swap(true, Ordering::AcqRel)
    {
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
        if badge_hover_active()
            && let Some(handler) = BADGE_HOVER_HANDLER
                .get()
                .and_then(|handlers| handlers.lock().ok())
                .and_then(|handler| handler.clone())
        {
            handler();
        }
        return LRESULT(0);
    }
    if matches!(
        message,
        WM_MOUSELEAVE_MESSAGE | WM_DESTROY | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_LBUTTONUP
    ) {
        unsafe {
            let _ = KillTimer(Some(hwnd), HOVER_TIMER_ID);
        }
        BADGE_HOVER_TRACKING.store(false, Ordering::Release);
        if matches!(message, WM_MOUSELEAVE_MESSAGE | WM_RBUTTONDOWN) {
            return LRESULT(0);
        }
    }

    if matches!(message, WM_LBUTTONUP | WM_RBUTTONUP) {
        let click = if message == WM_RBUTTONUP {
            BadgeClick::Menu
        } else {
            let pressed = BADGE_PRESS.lock().ok().and_then(|mut press| press.take());
            let Some(hit) = badge_hit(lparam.0).filter(|hit| Some(*hit) == pressed) else {
                return LRESULT(0);
            };
            hit
        };
        if let Some(handler) = BADGE_CLICK_HANDLER
            .get()
            .and_then(|handlers| handlers.lock().ok())
            .and_then(|handler| handler.clone())
            && !BADGE_MENU_ACTIVE.swap(true, Ordering::AcqRel)
        {
            handler(click);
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
    BADGE_MENU_ACTIVE.store(false, Ordering::Release);
    BADGE_HOVER_TRACKING.store(false, Ordering::Release);
    if let Ok(mut frame) = NATIVE_BADGE_FRAME.lock() {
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PinAction {
    Translate,
    Copy,
    ToggleTopmost,
    Close,
}

pub(crate) fn show_pin_menu(hwnd: isize, topmost: bool) -> Result<Option<PinAction>, String> {
    use windows::Win32::Foundation::{HWND, POINT};
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, MF_STRING, TPM_NONOTIFY,
        TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu,
    };
    use windows::core::HSTRING;
    let items = [
        ("OCR 翻译\tT", PinAction::Translate),
        ("复制图片\tC", PinAction::Copy),
        (
            if topmost {
                "取消置顶"
            } else {
                "贴图置顶"
            },
            PinAction::ToggleTopmost,
        ),
        ("关闭贴图\tEsc", PinAction::Close),
    ];
    let mut point = POINT::default();
    unsafe {
        GetCursorPos(&mut point).map_err(|error| error.to_string())?;
        let menu = CreatePopupMenu().map_err(|error| error.to_string())?;
        let result = items
            .iter()
            .enumerate()
            .try_for_each(|(index, (label, _))| {
                AppendMenuW(menu, MF_STRING, index + 1, &HSTRING::from(*label))
            })
            .map(|()| {
                TrackPopupMenu(
                    menu,
                    TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                    point.x,
                    point.y,
                    None,
                    HWND(hwnd as *mut _),
                    None,
                )
                .0
            });
        DestroyMenu(menu).map_err(|error| error.to_string())?;
        let command = result.map_err(|error| format!("无法创建贴图菜单：{error}"))?;
        Ok(command
            .checked_sub(1)
            .and_then(|index| items.get(index as usize))
            .map(|item| item.1))
    }
}

pub(crate) fn set_pin_topmost(hwnd: isize, topmost: bool) -> Result<(), String> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos,
    };
    let order = if topmost {
        HWND_TOPMOST
    } else {
        HWND_NOTOPMOST
    };
    unsafe {
        SetWindowPos(
            HWND(hwnd as *mut _),
            Some(order),
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
        )
    }
    .map_err(|error| format!("无法更改贴图置顶状态：{error}"))
}

fn frame_pixels(image: &gpui_kit::RenderImage) -> Result<(i32, i32, &[u8]), String> {
    let size = image.size(0);
    let (width, height) = (size.width.0, size.height.0);
    let pixels = image.as_bytes(0).ok_or("图片没有像素数据。")?;
    if width <= 0
        || height <= 0
        || width as u64 * height as u64 * 4 != pixels.len() as u64
        || pixels.len() > 128 * 1024 * 1024
    {
        return Err("图片尺寸无效或超过 128 MiB。".into());
    }
    Ok((width, height, pixels))
}

fn dib_header(width: i32, height: i32, scale: f32, v5: bool) -> [u8; 124] {
    let mut header = [0; 124];
    let size = if v5 { 124u32 } else { 40u32 };
    let density = (96. * scale / 0.0254).round() as i32;
    header[..4].copy_from_slice(&size.to_le_bytes());
    header[4..8].copy_from_slice(&width.to_le_bytes());
    header[8..12].copy_from_slice(&(-height).to_le_bytes());
    header[12..14].copy_from_slice(&1u16.to_le_bytes());
    header[14..16].copy_from_slice(&32u16.to_le_bytes());
    header[20..24].copy_from_slice(&(width * height * 4).to_le_bytes());
    header[24..28].copy_from_slice(&density.to_le_bytes());
    header[28..32].copy_from_slice(&density.to_le_bytes());
    if v5 {
        header[16..20]
            .copy_from_slice(&windows::Win32::Graphics::Gdi::BI_BITFIELDS.0.to_le_bytes());
        header[40..44].copy_from_slice(&0x00ff0000u32.to_le_bytes());
        header[44..48].copy_from_slice(&0x0000ff00u32.to_le_bytes());
        header[48..52].copy_from_slice(&0x000000ffu32.to_le_bytes());
        header[52..56].copy_from_slice(&0xff000000u32.to_le_bytes());
        header[56..60].copy_from_slice(&u32::from_be_bytes(*b"sRGB").to_le_bytes());
        header[108..112].copy_from_slice(&4u32.to_le_bytes());
    }
    header
}

pub(crate) fn copy_snip_image(
    owner: isize,
    image: &gpui_kit::RenderImage,
    scale: f32,
) -> Result<(), String> {
    use crate::selection::{ClipboardStamp, has_backup};
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    use windows::Win32::System::Ole::{CF_DIB, CF_DIBV5};
    use windows::Win32::UI::WindowsAndMessaging::IsWindow;
    use windows::core::w;

    struct Block(HGLOBAL);
    impl Drop for Block {
        fn drop(&mut self) {
            let _ = unsafe { GlobalFree(Some(self.0)) };
        }
    }
    fn allocate(header: &[u8], data: &[u8]) -> Result<Block, String> {
        unsafe {
            let block = Block(
                GlobalAlloc(GMEM_MOVEABLE, header.len() + data.len())
                    .map_err(|error| format!("无法分配剪贴板内存：{error}"))?,
            );
            let ptr = GlobalLock(block.0).cast::<u8>();
            if ptr.is_null() {
                return Err("无法锁定剪贴板内存。".into());
            }
            std::ptr::copy_nonoverlapping(header.as_ptr(), ptr, header.len());
            std::ptr::copy_nonoverlapping(data.as_ptr(), ptr.add(header.len()), data.len());
            let _ = GlobalUnlock(block.0);
            Ok(block)
        }
    }

    let hwnd = HWND(owner as *mut _);
    if owner == 0 || !unsafe { IsWindow(Some(hwnd)) }.as_bool() || has_backup() {
        return Err("窗口不可用或剪贴板正在恢复，未复制图片。".into());
    }
    let expected = ClipboardStamp::current();
    let (width, height, pixels) = frame_pixels(image)?;
    let dib = allocate(&dib_header(width, height, scale, false)[..40], pixels)?;
    let v5 = allocate(&dib_header(width, height, scale, true), pixels)?;
    let exclude =
        unsafe { RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")) };
    let history = unsafe { RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")) };
    if exclude == 0 || history == 0 {
        return Err("无法配置剪贴板隐私标记。".into());
    }
    let formats = [
        (exclude, allocate(&[0; 4], &[])?),
        (history, allocate(&[0; 4], &[])?),
        (CF_DIBV5.0 as u32, v5),
        (CF_DIB.0 as u32, dib),
    ];
    unsafe {
        OpenClipboard(Some(hwnd)).map_err(|error| format!("剪贴板正忙，请重试：{error}"))?;
        let publish = || -> Result<(), String> {
            if ClipboardStamp::current() != expected || has_backup() {
                return Err("剪贴板内容已变化，未覆盖。".into());
            }
            EmptyClipboard().map_err(|error| format!("无法清空剪贴板：{error}"))?;
            for (format, block) in formats {
                SetClipboardData(format, Some(HANDLE(block.0.0)))
                    .map_err(|error| format!("无法写入图片格式 {format}：{error}"))?;
                std::mem::forget(block);
            }
            Ok(())
        };
        let result = publish();
        CloseClipboard().map_err(|error| format!("无法关闭剪贴板：{error}"))?;
        result
    }
}

fn edge_background(
    pixels: &[u8],
    width: i32,
    height: i32,
    area: windows::Win32::Foundation::RECT,
) -> [u8; 3] {
    let mut samples = [[0u8; 64]; 3];
    for step in 0..16 {
        let along_x = area.left + (area.right - area.left - 1) * step / 15;
        let along_y = area.top + (area.bottom - area.top - 1) * step / 15;
        let edges = [
            (along_x, (area.top - 1).max(0)),
            (along_x, area.bottom.min(height - 1)),
            ((area.left - 1).max(0), along_y),
            (area.right.min(width - 1), along_y),
        ];
        for (side, (column, row)) in edges.into_iter().enumerate() {
            let offset = (row * width + column) as usize * 4;
            for channel in 0..3 {
                samples[channel][step as usize * 4 + side] = pixels[offset + 2 - channel];
            }
        }
    }
    samples.map(|mut channel| *channel.select_nth_unstable(32).1)
}

pub(crate) fn compose_snip_overlay(
    frame: &gpui_kit::RenderImage,
    blocks: &[(windows::Win32::Foundation::RECT, String)],
) -> Result<Arc<gpui_kit::RenderImage>, String> {
    use windows::Win32::Foundation::{COLORREF, RECT};
    use windows::Win32::Graphics::Gdi::*;
    use windows::core::w;

    let (width, height, pixels) = frame_pixels(frame)?;
    if blocks.is_empty() || pixels.len() > 64 * 1024 * 1024 {
        return Err("无有效文字区域或图片过大".into());
    }
    let surface = Surface(unsafe { CreateCompatibleDC(None) });
    let dc = surface.0;
    if dc.is_invalid() || unsafe { SetBkMode(dc, TRANSPARENT) } == 0 {
        return Err("无法创建离屏绘图环境".into());
    }
    let mut output = pixels.to_vec();
    for (area, text) in blocks {
        if area.left < 0
            || area.top < 0
            || area.right > width
            || area.bottom > height
            || area.left >= area.right
            || area.top >= area.bottom
            || text.trim().is_empty()
            || text.contains('\0')
            || text.len() > 32_768
        {
            return Err("文字区域或译文无效".into());
        }
        let (wide, high) = (area.right - area.left, area.bottom - area.top);
        let bounds = RECT {
            left: 0,
            top: 0,
            right: wide,
            bottom: high,
        };
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: wide,
                biHeight: -high,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bitmap =
            unsafe { CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) }
                .map_err(|error| format!("无法创建叠字位图：{error}"))?;
        let _selected = Selected::new(dc, HGDIOBJ(bitmap.0))?;
        let [red, green, blue] = edge_background(pixels, width, height, *area);
        let background = COLORREF(u32::from_le_bytes([red, green, blue, 0]));
        let light = 299 * red as u32 + 587 * green as u32 + 114 * blue as u32 > 140_000;
        let ink = COLORREF(if light { 0x1b1818 } else { 0xeceff0 });
        unsafe {
            let brush = HBRUSH(GetStockObject(DC_BRUSH).0);
            if bits.is_null()
                || SetDCBrushColor(dc, background).0 == CLR_INVALID
                || FillRect(dc, &bounds, brush) == 0
                || SetTextColor(dc, ink).0 == CLR_INVALID
            {
                return Err("无法绘制叠字背景".into());
            }
        }
        let mut units: Vec<u16> = text.encode_utf16().collect();
        let flags = DT_NOPREFIX | DT_WORDBREAK;
        let font = |size: i32| {
            let handle = unsafe {
                CreateFontW(
                    -size,
                    0,
                    0,
                    0,
                    FW_NORMAL.0 as i32,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    ANTIALIASED_QUALITY,
                    0,
                    w!("Microsoft YaHei UI"),
                )
            };
            Selected::new(dc, HGDIOBJ(handle.0))
        };
        let (mut low, mut high_size) = (8, high.min(96));
        let mut best = None;
        while low <= high_size {
            let size = (low + high_size) / 2;
            let _font = font(size)?;
            let mut measured = bounds;
            let used = unsafe { DrawTextW(dc, &mut units, &mut measured, flags | DT_CALCRECT) };
            if used > 0 && used <= high && measured.right <= wide && measured.bottom <= high {
                best = Some((size, used));
                low = size + 1;
            } else {
                high_size = size - 1;
            }
        }
        let (size, used) = best.ok_or("译文过长，无法在原位清晰排版")?;
        let _font = font(size)?;
        let mut target = RECT {
            top: (high - used) / 2,
            ..bounds
        };
        unsafe {
            if DrawTextW(dc, &mut units, &mut target, flags) != used || !GdiFlush().as_bool() {
                return Err("叠字排版不完整".into());
            }
            let bytes = std::slice::from_raw_parts(bits.cast::<u8>(), (wide * high * 4) as usize);
            for (row, source) in bytes.chunks_exact(wide as usize * 4).enumerate() {
                let offset = ((area.top as usize + row) * width as usize + area.left as usize) * 4;
                let destination = &mut output[offset..offset + source.len()];
                destination.copy_from_slice(source);
                for pixel in destination.as_chunks_mut::<4>().0 {
                    pixel[3] = 255;
                }
            }
        }
    }
    let composed = crate::screen::BgraImage::from_raw(width as u32, height as u32, output)
        .ok_or("无法生成叠字图")?;
    Ok(crate::ocr::bgra_frame(composed))
}

pub fn show_dictionary_entry(message: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{MB_OK, MessageBoxW};
    use windows::core::{HSTRING, w};

    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(message),
            w!("Glosyn · 离线词典"),
            MB_OK,
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadgeClipboardResolution {
    Restored,
    KeptCurrent,
}

pub fn resolve_badge_clipboard(
    owner: isize,
    message: &str,
) -> Result<BadgeClipboardResolution, String> {
    use crate::selection;
    use windows::Win32::UI::WindowsAndMessaging::{
        IDNO, IDYES, MB_ICONWARNING, MB_YESNO, MessageBoxW,
    };
    use windows::core::{HSTRING, w};

    if !selection::has_backup() {
        return Err(message.to_owned());
    }
    let expected = selection::ClipboardStamp::current();
    let prompt = HSTRING::from(format!(
        "{message}\n\n恢复划词前的剪贴板？选择“否”保留当前内容并丢弃备份。"
    ));
    match unsafe { MessageBoxW(None, &prompt, w!("Glosyn"), MB_ICONWARNING | MB_YESNO) } {
        IDYES => {
            selection::recover_backup(owner, expected)?;
            Ok(BadgeClipboardResolution::Restored)
        }
        IDNO => {
            selection::discard_backup();
            Ok(BadgeClipboardResolution::KeptCurrent)
        }
        _ => Err("无法显示剪贴板恢复提示。".into()),
    }
}

pub(crate) fn confirm_cancel_download() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO, MessageBoxW,
    };
    use windows::core::w;

    unsafe {
        MessageBoxW(
            None,
            w!("更新尚未下载完成。要取消下载并退出 Glosyn 吗？"),
            w!("Glosyn · 正在下载更新"),
            MB_ICONWARNING | MB_YESNO | MB_DEFBUTTON2,
        ) == IDYES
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
    ToggleLocalOnly,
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
    pub local_only: bool,
    pub local_blocked: bool,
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
const TRAY_CMD_LOCAL_ONLY: u32 = 1011;

fn tray_action_from_cmd(cmd: i32) -> Option<TrayMenuAction> {
    match cmd as u32 {
        TRAY_CMD_OPEN => Some(TrayMenuAction::Open),
        TRAY_CMD_SELECTION => Some(TrayMenuAction::Selection),
        TRAY_CMD_OCR => Some(TrayMenuAction::Ocr),
        TRAY_CMD_TRANSLATE_CLIPBOARD => Some(TrayMenuAction::TranslateClipboard),
        TRAY_CMD_SETTINGS => Some(TrayMenuAction::Settings),
        TRAY_CMD_UPDATE => Some(TrayMenuAction::CheckUpdate),
        TRAY_CMD_TOGGLE_MINIMAL => Some(TrayMenuAction::ToggleMinimal),
        TRAY_CMD_LOCAL_ONLY => Some(TrayMenuAction::ToggleLocalOnly),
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
        let local_text = to_wide(if state.local_only {
            "结束仅本机并清空本次内容"
        } else if state.local_blocked {
            "本次仅本机（请先完成当前操作）"
        } else {
            "本次仅本机（下次查词或截图）"
        });
        let settings_text = to_wide("偏好设置…");
        let update_text = to_wide(if state.local_only {
            "更新已暂停（仅本机）"
        } else {
            state.update_label.as_deref().unwrap_or("检查更新…")
        });
        let minimal_text = with_hk("默认极简浮窗", &state.minimal_hotkey);
        let pause_text = to_wide(if state.selection_paused {
            "恢复自动划词"
        } else {
            "暂停自动划词"
        });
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
        let _ = AppendMenuW(
            menu,
            if state.selection_paused {
                MF_STRING | MF_CHECKED
            } else {
                MF_STRING
            },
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
        let local_flags = if state.local_only {
            MF_STRING | MF_CHECKED
        } else if state.local_blocked {
            MF_STRING | MF_GRAYED
        } else {
            MF_STRING
        };
        let _ = AppendMenuW(
            menu,
            local_flags,
            TRAY_CMD_LOCAL_ONLY as usize,
            PCWSTR(local_text.as_ptr()),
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
            if state.local_only {
                MF_STRING | MF_GRAYED
            } else {
                MF_STRING
            },
            TRAY_CMD_UPDATE as usize,
            PCWSTR(update_text.as_ptr()),
        );
        if let Some(warning) = state.warning.as_deref() {
            let warn_text = to_wide(&format!("快捷键：{warning}"));
            let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, PCWSTR(warn_text.as_ptr()));
        }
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
    #[test]
    fn snip_dib_and_dibv5_roundtrip_top_down_bgra_at_fractional_dpi() {
        let bgra = [
            30, 20, 10, 255, 60, 50, 40, 255, 90, 80, 70, 255, 120, 110, 100, 255,
        ];
        for (v5, size) in [(false, 40), (true, 124)] {
            let header = dib_header(2, 2, 1.5, v5);
            assert_eq!(&header[8..12], &(-2i32).to_le_bytes());
            assert_eq!(&header[24..28], &5669i32.to_le_bytes());
            assert_eq!(&header[28..32], &5669i32.to_le_bytes());
            let bytes = [&header[..size], &bgra].concat();
            let rgba = crate::selection::decode_dib_to_rgba(&bytes).unwrap();
            assert_eq!(rgba.dimensions(), (2, 2));
            assert_eq!(
                rgba.into_raw(),
                [
                    10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255,
                ]
            );
        }
    }

    #[test]
    fn snip_composition_paints_real_glyphs_only_inside_the_sampled_region() {
        use windows::Win32::Foundation::RECT;
        let background = [220, 229, 240, 255];
        let mut source = image::RgbaImage::from_pixel(160, 50, image::Rgba(background));
        let bounds = RECT {
            left: 10,
            top: 5,
            right: 150,
            bottom: 45,
        };
        for row in 5..45 {
            for column in 10..150 {
                source.put_pixel(column, row, image::Rgba([0, 0, 255, 255]));
            }
        }
        let original = crate::ocr::bgra_frame(source);
        let composed = compose_snip_overlay(&original, &[(bounds, "测试 A&B".into())]).unwrap();
        let mut changed = 0;
        let mut filled = 0;
        let pixels = composed.as_bytes(0).unwrap().as_chunks::<4>().0;
        for (index, &pixel) in pixels.iter().enumerate() {
            assert_eq!(pixel[3], 255);
            let inside = (10..150).contains(&(index % 160)) && (5..45).contains(&(index / 160));
            if !inside {
                assert_eq!(pixel, background);
            } else if pixel == background {
                filled += 1;
            } else {
                assert_ne!(pixel, [0, 0, 255, 255]);
                changed += 1;
            }
        }
        assert!(changed > 10 && filled > 100);
        assert_eq!(
            &original.as_bytes(0).unwrap()[4000..4004],
            &[0, 0, 255, 255]
        );
        let tiny = RECT {
            right: 14,
            bottom: 8,
            ..bounds
        };
        assert!(compose_snip_overlay(&original, &[(tiny, "长译文".into())]).is_err());
    }

    #[test]
    fn resident_wait_distinguishes_external_commands_and_consumes_local_wakes() {
        use std::time::Duration;
        use windows::Win32::System::Threading::SetEvent;

        let events = WakeupEvents(std::array::from_fn(|_| auto_reset_event(None).unwrap()));
        let wake = ResidentWake::new().unwrap();
        let poll = || events.wait_for_input(&wake, Some(Duration::ZERO)).unwrap();
        let actions = [
            WakeupAction::Bubble,
            WakeupAction::Settings,
            WakeupAction::Restart,
        ];
        for (handle, action) in events.handles().into_iter().zip(actions) {
            unsafe { SetEvent(handle).unwrap() };
            assert_eq!(poll(), Some(action));
            assert_eq!(poll(), None);
        }
        wake.notify();
        wake.notify();
        assert_eq!(poll(), None);
        assert!(!wake.take_notification());
    }

    #[test]
    fn badge_menu_suppresses_pending_hover_and_late_timers() {
        use super::badge_can_prewarm;

        assert!(badge_can_prewarm(true, false));
        assert!(!badge_can_prewarm(true, true));
        assert!(!badge_can_prewarm(false, true));
        assert!(!badge_can_prewarm(false, false));
    }

    #[test]
    fn badge_menu_routes_every_item_and_ignores_cancel() {
        use super::{BadgeAction, badge_menu_action};

        let items = [
            BadgeAction::Copy,
            BadgeAction::Polish,
            BadgeAction::Lookup,
            BadgeAction::Translate,
            BadgeAction::Replace,
            BadgeAction::Speak,
            BadgeAction::Customize,
        ];
        assert_eq!(badge_menu_action(&items, 0), None);
        assert_eq!(badge_menu_action(&items, -1), None);
        for (index, action) in items.iter().enumerate() {
            assert_eq!(badge_menu_action(&items, index as i32 + 1), Some(*action));
        }
        assert_eq!(badge_menu_action(&items, 8), None);
    }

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

    #[test]
    fn startup_approval_distinguishes_windows_disabled_from_path_mismatch() {
        for state in [2, 6] {
            assert!(!startup_disabled(&[state, 0, 0, 0, 3, 7, 8, 9]).unwrap());
        }
        for state in [3, 7] {
            assert!(startup_disabled(&[state, 0, 0, 0, 0, 0, 0, 0]).unwrap());
        }
        assert!(startup_disabled(&[3]).is_err());
        assert!(startup_disabled(&[255, 0, 0, 0]).is_err());
    }

    #[test]
    fn autostart_test_backend_is_isolated_and_rolls_back_failed_saves() {
        use crate::config::LoginMode;
        check_autostart(LoginMode::Off).unwrap();
        save_with_autostart(Some(LoginMode::Tray), || Ok(())).unwrap();
        check_autostart(LoginMode::Tray).unwrap();
        std::thread::spawn(|| check_autostart(LoginMode::Off).unwrap())
            .join()
            .unwrap();
        assert!(save_with_autostart(Some(LoginMode::Panel), || Err("failed".into())).is_err());
        check_autostart(LoginMode::Tray).unwrap();
        save_with_autostart(Some(LoginMode::Off), || Ok(())).unwrap();
        check_autostart(LoginMode::Off).unwrap();
    }

    #[test]
    fn autostart_distinguishes_tray_panel_and_moved_executables() {
        use crate::config::LoginMode;
        use std::path::Path;
        use winreg::types::FromRegValue;
        let path = Path::new(r"C:\我的 工具\Glosyn.exe");
        assert!(login_command(LoginMode::Off, path).unwrap().is_none());
        for (mode, expected) in [
            (LoginMode::Tray, r#""C:\我的 工具\Glosyn.exe" --hidden"#),
            (LoginMode::Panel, r#""C:\我的 工具\Glosyn.exe""#),
        ] {
            let value = login_command(mode, path).unwrap().unwrap();
            assert_eq!(String::from_reg_value(&value).unwrap(), expected);
            assert_ne!(
                Some(value),
                login_command(mode, Path::new(r"D:\Glosyn.exe")).unwrap()
            );
        }
        assert!(login_command(LoginMode::Tray, Path::new(&"a".repeat(259))).is_err());
    }

    #[test]
    fn autostart_readback_failure_restores_path_before_publishing_preference() {
        let value = std::cell::Cell::new("old");
        let result = commit_autostart(
            &"old",
            &"new",
            |path| {
                value.set(*path);
                Ok(())
            },
            |path| {
                if *path == "new" {
                    Err("readback".into())
                } else {
                    Ok(())
                }
            },
            || panic!("preference must not be published"),
        );
        assert_eq!(result.unwrap_err(), "readback");
        assert_eq!(value.get(), "old");
    }

    proptest::proptest! {
        #[test]
        fn autostart_failure_never_commits_settings_or_claims_success(previous in proptest::prelude::any::<bool>()) {
            let saved = std::cell::Cell::new(false);
            let result = commit_autostart(&previous, &!previous,
                |_| Err("registry denied".into()),
                |_| Ok(()),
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
            }, |_| Ok(()), || {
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
