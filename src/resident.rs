use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{Sender, unbounded};
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use tray_icon::{TrayIcon, TrayIconBuilder};

use crate::app::{self, HotkeyAction};
use crate::config::{self, Settings};
use crate::ipc::{self, PipeConnection, ResidentToUi, UiToResident};
use crate::platform::{self, TrayMenuAction, TrayMenuState};
use crate::trigger::{self, TriggerEvent, TriggerHandle};

const MAX_PENDING_COMMANDS: usize = 128;

enum Event {
    Wakeup(WakeupAction),
    Tray(TrayAction),
    Connected(PipeConnection),
    UiMessage(UiToResident),
    Disconnected,
    BadgeHover,
    BadgeClick,
}

#[derive(Clone, Copy)]
enum WakeupAction {
    Bubble,
    Settings,
    Restart,
}

#[derive(Clone, Copy)]
enum TrayAction {
    TogglePanel,
    Command(TrayMenuAction),
}

struct Hotkeys {
    manager: GlobalHotKeyManager,
    actions: HashMap<u32, HotkeyAction>,
    errors: Vec<String>,
    registered: Vec<HotKey>,
}

impl Hotkeys {
    fn new(settings: &Settings) -> Result<Self, String> {
        let mut hotkeys = Self {
            manager: GlobalHotKeyManager::new().map_err(|error| error.to_string())?,
            actions: HashMap::new(),
            errors: Vec::new(),
            registered: Vec::new(),
        };
        hotkeys.configure(settings);
        Ok(hotkeys)
    }

    fn configure(&mut self, settings: &Settings) {
        for registered in self.registered.drain(..) {
            let _ = self.manager.unregister(registered);
        }
        self.actions.clear();
        self.errors.clear();
        for &(id, label, action) in app::GLOBAL_SHORTCUTS {
            let Some(combo) = settings.hotkeys.active_combo(id) else {
                continue;
            };
            let Some((modifiers, code)) = app::parse_hotkey(combo) else {
                self.errors
                    .push(format!("「{label}」快捷键 {combo} 格式无效"));
                continue;
            };
            if modifiers.is_empty() {
                self.errors
                    .push(format!("「{label}」快捷键 {combo} 格式无效"));
                continue;
            }
            let hotkey = HotKey::new(Some(modifiers), code);
            match self.manager.register(hotkey) {
                Ok(()) => {
                    self.actions.insert(hotkey.id(), action);
                    self.registered.push(hotkey);
                }
                Err(_) => self.errors.push(format!(
                    "「{label}」快捷键 {combo} 被占用，可在设置中修改或关闭"
                )),
            }
        }
    }
}

struct UiHost {
    child: Child,
    connection: Option<Arc<PipeConnection>>,
    ready: bool,
    expected_exit: bool,
    started_at: Instant,
    accept_thread: Option<JoinHandle<()>>,
    pending: VecDeque<ResidentToUi>,
}

pub fn run(settings: Settings, open_settings: bool, hidden: bool) -> Result<(), String> {
    let job = Job::new()?;
    let (event_tx, event_rx) = unbounded();
    let pump_rx = crossbeam_channel::tick(Duration::from_millis(20));
    let hotkeys = Hotkeys::new(&settings)?;
    let mut errors = hotkeys.errors.clone();
    let mut tray_dark = platform::is_system_dark_mode();
    let mut tray_icon = build_tray(&errors, tray_dark);
    if tray_icon.is_none() {
        errors.push("托盘图标创建失败，请重启 Glosyn 后重试。".into());
    }
    let tray_state = Arc::new(Mutex::new(build_tray_state(
        &settings, &errors, None, false,
    )));
    let tray_popup = platform::create_tray_popup_host();
    let (tray_tx, tray_rx) = unbounded();
    install_tray_events(tray_tx, tray_state.clone(), tray_popup);

    let trigger_config = resident_trigger_config(&settings, false);
    let (trigger_handle, trigger_rx) = trigger::spawn(trigger_config, Arc::new(|| {}));
    let hotkey_rx = GlobalHotKeyEvent::receiver();
    let wake_tx = event_tx.clone();
    platform::spawn_wakeup_listener(move |restart, open_settings| {
        let action = if restart {
            WakeupAction::Restart
        } else if open_settings {
            WakeupAction::Settings
        } else {
            WakeupAction::Bubble
        };
        let _ = wake_tx.send(Event::Wakeup(action));
    });
    let hover_tx = event_tx.clone();
    platform::set_badge_hover_handler(move || {
        let _ = hover_tx.send(Event::BadgeHover);
    });
    let click_tx = event_tx.clone();
    platform::set_badge_click_handler(move || {
        let _ = click_tx.send(Event::BadgeClick);
    });

    let mut settings = settings;
    let mut hotkeys = hotkeys;
    let mut selection_paused = false;
    let mut tray_state_value = build_tray_state(&settings, &errors, None, selection_paused);
    if let Ok(mut shared) = tray_state.lock() {
        *shared = tray_state_value.clone();
    }
    let mut ui_host = None;

    if let Some(command) = initial_ui_command(hidden, open_settings) {
        start_ui_host(&mut ui_host, &job, &event_tx, command, false)?;
    }

    loop {
        crossbeam_channel::select! {
            recv(event_rx) -> event => match event {
                Ok(Event::Wakeup(WakeupAction::Restart)) => break,
                Ok(Event::Wakeup(WakeupAction::Settings)) => enqueue_ui_command(&mut ui_host, &job, &event_tx, ResidentToUi::OpenSettings)?,
                Ok(Event::Wakeup(WakeupAction::Bubble)) => enqueue_ui_command(&mut ui_host, &job, &event_tx, ResidentToUi::OpenPanel)?,
                Ok(Event::Tray(TrayAction::TogglePanel)) => enqueue_ui_command(&mut ui_host, &job, &event_tx, ResidentToUi::OpenPanel)?,
                Ok(Event::Tray(TrayAction::Command(action))) => match action {
                    TrayMenuAction::Open => enqueue_ui_command(&mut ui_host, &job, &event_tx, ResidentToUi::OpenPanel)?,
                    TrayMenuAction::Selection => enqueue_ui_command(&mut ui_host, &job, &event_tx, ResidentToUi::CaptureSelection)?,
                    TrayMenuAction::Ocr => enqueue_ui_command(&mut ui_host, &job, &event_tx, ResidentToUi::StartSnip)?,
                    TrayMenuAction::TranslateClipboard => enqueue_ui_command(&mut ui_host, &job, &event_tx, ResidentToUi::TranslateClipboard)?,
                    TrayMenuAction::Settings => enqueue_ui_command(&mut ui_host, &job, &event_tx, ResidentToUi::OpenSettings)?,
                    TrayMenuAction::CheckUpdate => enqueue_ui_command(&mut ui_host, &job, &event_tx, ResidentToUi::OpenSettingsAbout)?,
                    TrayMenuAction::ToggleMinimal => enqueue_ui_command(&mut ui_host, &job, &event_tx, ResidentToUi::ToggleMinimal)?,
                    TrayMenuAction::TogglePauseSelection => {
                        selection_paused = !selection_paused;
                        trigger_handle.update_config(resident_trigger_config(&settings, selection_paused));
                        send_ui(&ui_host, ResidentToUi::SelectionPaused(selection_paused))?;
                        tray_state_value.selection_paused = selection_paused;
                        if let Ok(mut shared) = tray_state.lock() { *shared = tray_state_value.clone(); }
                    }
                    TrayMenuAction::TogglePinFollow => {
                        settings.pin_follow_selection = !settings.pin_follow_selection;
                        config::save(&settings)?;
                        trigger_handle.update_config(resident_trigger_config(&settings, selection_paused));
                        send_ui(&ui_host, ResidentToUi::ReloadSettings)?;
                        tray_state_value.pin_follow_selection = settings.pin_follow_selection;
                        if let Ok(mut shared) = tray_state.lock() { *shared = tray_state_value.clone(); }
                    }
                    TrayMenuAction::Quit => {
                        if ui_host.is_some() {
                            enqueue_ui_command(&mut ui_host, &job, &event_tx, ResidentToUi::Shutdown)?;
                        } else {
                            break;
                        }
                    }
                },
                Ok(Event::BadgeClick) => {
                    platform::hide_native_badge();
                    trigger_handle.set_badge_visible(false);
                    enqueue_ui_command(&mut ui_host, &job, &event_tx, ResidentToUi::CaptureSelection)?;
                }
                Ok(Event::BadgeHover) => {
                    if ui_host.is_none() {
                        let (command, prewarm) = badge_hover_start();
                        start_ui_host(&mut ui_host, &job, &event_tx, command, prewarm)?;
                    }
                }
                Ok(Event::Connected(connection)) => {
                    let connection = Arc::new(connection);
                    if let Some(host) = &mut ui_host { host.connection = Some(connection.clone()); }
                    let reader_tx = event_tx.clone();
                    std::thread::spawn(move || {
                        while let Ok((_, Some(message))) = connection.receive() {
                            if reader_tx.send(Event::UiMessage(message)).is_err() {
                                break;
                            }
                        }
                        let _ = reader_tx.send(Event::Disconnected);
                    });
                }
                Ok(Event::UiMessage(message)) => match message {
                    UiToResident::Ready => if let Some(host) = &mut ui_host { host.ready = true; flush_pending(host)?; },
                    UiToResident::HideToResident => {},
                    UiToResident::IdleExit => if let Some(host) = &mut ui_host { host.expected_exit = true; },
                    UiToResident::QuitAll | UiToResident::RequestRestart { .. } => break,
                    UiToResident::HotkeySuspend(suspended) => trigger_handle.set_suspended(suspended || selection_paused),
                    UiToResident::SelectionPaused(paused) => {
                        selection_paused = paused;
                        trigger_handle.update_config(resident_trigger_config(&settings, paused));
                        tray_state_value.selection_paused = paused;
                        if let Ok(mut shared) = tray_state.lock() { *shared = tray_state_value.clone(); }
                    }
                    UiToResident::TraySync { paused, pin_follow, minimal, hotkey_errors, update_label, dark, .. } => {
                        if !hotkey_errors.is_empty() {
                            errors = hotkey_errors;
                        }
                        let follow_changed = settings.pin_follow_selection != pin_follow;
                        settings.pin_follow_selection = pin_follow;
                        if follow_changed { trigger_handle.update_config(resident_trigger_config(&settings, selection_paused)); }
                        tray_state_value.minimal_default = minimal;
                        tray_state_value.selection_paused = paused || selection_paused;
                        tray_state_value.pin_follow_selection = pin_follow;
                        tray_state_value.update_label = update_label;
                        tray_state_value.warning = errors.first().cloned();
                        if let Ok(mut shared) = tray_state.lock() { *shared = tray_state_value.clone(); }
                        if tray_dark != dark {
                            tray_dark = dark;
                            if let (Some(icon), Some(image)) = (&tray_icon, load_tray_icon(dark)) { let _ = icon.set_icon(Some(image)); }
                        }
                    }
                    UiToResident::ConfigChanged => {
                        settings = config::load()?;
                        hotkeys.configure(&settings);
                        errors = hotkeys.errors.clone();
                        trigger_handle.update_config(resident_trigger_config(&settings, selection_paused));
                        tray_state_value = build_tray_state(&settings, &errors, tray_state_value.update_label.clone(), selection_paused);
                        if let Ok(mut shared) = tray_state.lock() { *shared = tray_state_value.clone(); }
                    }
                },
                Ok(Event::Disconnected) => {
                    let failed_during_startup = ui_host.as_ref().is_some_and(|host| !host.ready);
                    if let Some(mut host) = ui_host.take() {
                        if host.expected_exit {
                            let _ = host.child.wait();
                        } else {
                            let _ = host.child.kill();
                            let _ = host.child.wait();
                        }
                    }
                    if failed_during_startup { return Err("UI 子进程在握手完成前退出。".into()); }
                }
                Err(_) => return Err("常驻事件通道已关闭。".into()),
            },
            recv(tray_rx) -> event => if let Ok(action) = event { let _ = event_tx.send(Event::Tray(action)); },
            recv(trigger_rx) -> event => if let Ok(event) = event { handle_trigger(event, settings.pin_follow_selection, &mut ui_host, &job, &event_tx, &trigger_handle)?; },
            recv(hotkey_rx) -> event => if let Ok(event) = event && event.state == HotKeyState::Pressed && let Some(action) = hotkeys.actions.get(&event.id).copied() {
                let command = match action {
                    HotkeyAction::Panel => ResidentToUi::OpenPanel,
                    HotkeyAction::Selection => ResidentToUi::CaptureSelection,
                    HotkeyAction::Replace => ResidentToUi::ReplaceSelection,
                    HotkeyAction::Ocr => ResidentToUi::StartSnip,
                    HotkeyAction::Minimal => ResidentToUi::ToggleMinimal,
                };
                enqueue_ui_command(&mut ui_host, &job, &event_tx, command)?;
            },
            recv(pump_rx) -> _ => {
                platform::pump_thread_messages();
                if ui_host.as_ref().is_some_and(|host| !host.ready && host.started_at.elapsed() >= Duration::from_secs(5)) {
                    return Err("UI 子进程 IPC 握手超时。".into());
                }
            },
        }
    }

    platform::hide_native_badge();
    platform::clear_badge_hover_handler();
    platform::clear_badge_click_handler();
    platform::destroy_window(tray_popup);
    drop(tray_icon.take());
    drop(job);
    Ok(())
}

fn handle_trigger(
    event: TriggerEvent,
    pin_follow: bool,
    ui_host: &mut Option<UiHost>,
    job: &Job,
    event_tx: &Sender<Event>,
    trigger: &TriggerHandle,
) -> Result<(), String> {
    match event {
        TriggerEvent::DoubleCtrl { .. } => {
            enqueue_ui_command(ui_host, job, event_tx, ResidentToUi::CaptureSelection)?
        }
        TriggerEvent::HoverSelection {
            text,
            cursor_phys,
            source_hwnd,
        } => {
            if pin_follow && let Some(text) = text {
                enqueue_ui_command(
                    ui_host,
                    job,
                    event_tx,
                    ResidentToUi::FollowSelection { text, source_hwnd },
                )?;
            } else {
                platform::show_native_badge(
                    cursor_phys.0 + 10,
                    cursor_phys.1 + 12,
                    30,
                    platform::is_system_dark_mode(),
                )?;
                trigger.set_badge_visible(true);
            }
        }
        TriggerEvent::FollowSelection { text, source_hwnd } => enqueue_ui_command(
            ui_host,
            job,
            event_tx,
            ResidentToUi::FollowSelection { text, source_hwnd },
        )?,
        TriggerEvent::FollowSelectionCapture { source_hwnd } => enqueue_ui_command(
            ui_host,
            job,
            event_tx,
            ResidentToUi::FollowCapture { source_hwnd },
        )?,
        TriggerEvent::DismissBadge => {
            platform::hide_native_badge();
            trigger.set_badge_visible(false);
            enqueue_ui_command(ui_host, job, event_tx, ResidentToUi::DismissBadge)?;
        }
    }
    Ok(())
}

fn enqueue_ui_command(
    ui_host: &mut Option<UiHost>,
    job: &Job,
    event_tx: &Sender<Event>,
    command: ResidentToUi,
) -> Result<(), String> {
    if ui_host.is_none() {
        let hidden = !matches!(
            command,
            ResidentToUi::OpenPanel | ResidentToUi::OpenSettings | ResidentToUi::OpenSettingsAbout
        );
        start_ui_host(ui_host, job, event_tx, command, hidden)?;
        return Ok(());
    }
    let host = ui_host.as_mut().expect("UI host was checked above");
    if host.pending.len() >= MAX_PENDING_COMMANDS {
        return Err("UI 握手期间的待发命令已满。".into());
    }
    host.pending.push_back(command);
    flush_pending(host)
}

fn send_ui(ui_host: &Option<UiHost>, command: ResidentToUi) -> Result<(), String> {
    if let Some(host) = ui_host
        && host.ready
        && let Some(connection) = &host.connection
    {
        return connection.send_resident(command);
    }
    Ok(())
}

fn flush_pending(host: &mut UiHost) -> Result<(), String> {
    if !host.ready {
        return Ok(());
    }
    let Some(connection) = &host.connection else {
        return Ok(());
    };
    while let Some(command) = host.pending.front().cloned() {
        connection.send_resident(command)?;
        host.pending.pop_front();
    }
    Ok(())
}

fn start_ui_host(
    ui_host: &mut Option<UiHost>,
    job: &Job,
    event_tx: &Sender<Event>,
    command: ResidentToUi,
    prewarm: bool,
) -> Result<(), String> {
    if ui_host.is_some() {
        return enqueue_ui_command(ui_host, job, event_tx, command);
    }
    let pipe_name = ipc::pipe_name_for_current_user(std::process::id())?;
    let server = ipc::PipeServer::new(&pipe_name)?;
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    let mut child = Command::new(exe)
        .arg("--ui-host")
        .arg("--pipe")
        .arg(&pipe_name)
        .args(prewarm.then_some("--hidden-prewarm"))
        .spawn()
        .map_err(|error| format!("无法启动 UI 子进程：{error}"))?;
    if let Err(error) = job.assign(child.id()) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    let accept_tx = event_tx.clone();
    let accept_thread = std::thread::spawn(move || match server.accept() {
        Ok(connection) => {
            let _ = accept_tx.send(Event::Connected(connection));
        }
        Err(_) => {
            let _ = accept_tx.send(Event::Disconnected);
        }
    });
    *ui_host = Some(UiHost {
        child,
        connection: None,
        ready: false,
        expected_exit: false,
        started_at: Instant::now(),
        accept_thread: Some(accept_thread),
        pending: VecDeque::from([command]),
    });
    Ok(())
}

fn resident_trigger_config(settings: &Settings, paused: bool) -> trigger::TriggerConfig {
    let mut config = app::build_trigger_config(settings);
    config.paused = paused;
    config.follow_selection = settings.pin_follow_selection && !paused;
    config
}

/// A badge hover starts the hidden UI host only to prewarm the preferred
/// engine; it must dismiss the badge without opening any window.
fn badge_hover_start() -> (ResidentToUi, bool) {
    (ResidentToUi::DismissBadge, true)
}

fn initial_ui_command(hidden: bool, open_settings: bool) -> Option<ResidentToUi> {
    if hidden {
        None
    } else if open_settings {
        Some(ResidentToUi::OpenSettings)
    } else {
        Some(ResidentToUi::OpenPanel)
    }
}

fn build_tray_state(
    settings: &Settings,
    errors: &[String],
    update_label: Option<String>,
    paused: bool,
) -> TrayMenuState {
    let effective = |id: &str| {
        settings
            .hotkeys
            .active_combo(id)
            .map_or_else(String::new, str::to_owned)
    };
    TrayMenuState {
        panel_hotkey: effective(config::HK_PANEL),
        selection_hotkey: effective(config::HK_SELECTION),
        ocr_hotkey: effective(config::HK_OCR),
        minimal_hotkey: effective(config::HK_MINIMAL),
        update_label,
        warning: errors.first().cloned(),
        minimal_default: settings.minimal_translation,
        selection_paused: paused,
        pin_follow_selection: settings.pin_follow_selection,
    }
}

fn install_tray_events(
    tray_tx: Sender<TrayAction>,
    state: Arc<Mutex<TrayMenuState>>,
    popup_hwnd: isize,
) {
    use std::sync::atomic::{AtomicBool, Ordering};
    let menu_open = Arc::new(AtomicBool::new(false));
    tray_icon::TrayIconEvent::set_event_handler(Some(move |event| match event {
        tray_icon::TrayIconEvent::Click {
            button: tray_icon::MouseButton::Left,
            button_state: tray_icon::MouseButtonState::Up,
            ..
        } => {
            let _ = tray_tx.send(TrayAction::TogglePanel);
        }
        tray_icon::TrayIconEvent::Click {
            button: tray_icon::MouseButton::Right,
            button_state: tray_icon::MouseButtonState::Up,
            ..
        } if menu_open
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok() =>
        {
            let current = state.lock().map(|value| value.clone()).unwrap_or_default();
            if let Some(action) = platform::show_tray_menu(popup_hwnd, &current) {
                let _ = tray_tx.send(TrayAction::Command(action));
            }
            menu_open.store(false, Ordering::SeqCst);
        }
        _ => {}
    }));
}

fn load_tray_icon(dark: bool) -> Option<tray_icon::Icon> {
    let bytes: &[u8] = if dark {
        include_bytes!("../assets/tray-dark.png")
    } else {
        include_bytes!("../assets/tray-light.png")
    };
    let image = image::load_from_memory(bytes)
        .ok()?
        .resize_exact(32, 32, image::imageops::FilterType::Lanczos3)
        .to_rgba8();
    let (width, height) = image.dimensions();
    tray_icon::Icon::from_rgba(image.into_raw(), width, height).ok()
}

fn build_tray(errors: &[String], dark: bool) -> Option<TrayIcon> {
    TrayIconBuilder::new()
        .with_tooltip(if let Some(error) = errors.first() {
            format!("Glosyn v{} — 桌面翻译\n{error}", env!("CARGO_PKG_VERSION"))
        } else {
            format!("Glosyn v{} — 桌面翻译", env!("CARGO_PKG_VERSION"))
        })
        .with_icon(load_tray_icon(dark)?)
        .with_menu_on_left_click(false)
        .build()
        .ok()
}

struct Job(OwnedHandle);

impl Drop for UiHost {
    fn drop(&mut self) {
        if let Some(thread) = self.accept_thread.take() {
            unsafe {
                let _ = CancelSynchronousIo(thread.as_raw_handle().cast());
            }
            let _ = thread.join();
        }
    }
}

impl Job {
    fn new() -> Result<Self, String> {
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let job = Self(unsafe { OwnedHandle::from_raw_handle(handle) });
        let mut limits = JobExtendedLimitInformation::default();
        limits.basic.limit_flags = 0x0000_2000;
        if unsafe {
            SetInformationJobObject(
                job.0.as_raw_handle().cast(),
                9,
                (&raw const limits).cast(),
                std::mem::size_of::<JobExtendedLimitInformation>() as u32,
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(job)
    }

    fn assign(&self, pid: u32) -> Result<(), String> {
        let process = unsafe { OpenProcess(0x0101, 0, pid) };
        if process.is_null() {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let process = unsafe { OwnedHandle::from_raw_handle(process) };
        if unsafe {
            AssignProcessToJobObject(
                self.0.as_raw_handle().cast(),
                process.as_raw_handle().cast(),
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(())
    }
}

#[repr(C)]
#[derive(Default)]
struct JobBasicLimitInformation {
    per_process_user_time_limit: i64,
    per_job_user_time_limit: i64,
    limit_flags: u32,
    minimum_working_set_size: usize,
    maximum_working_set_size: usize,
    active_process_limit: u32,
    affinity: usize,
    priority_class: u32,
    scheduling_class: u32,
}

#[repr(C)]
#[derive(Default)]
struct IoCounters {
    read_operation_count: u64,
    write_operation_count: u64,
    other_operation_count: u64,
    read_transfer_count: u64,
    write_transfer_count: u64,
    other_transfer_count: u64,
}

#[repr(C)]
#[derive(Default)]
struct JobExtendedLimitInformation {
    basic: JobBasicLimitInformation,
    io: IoCounters,
    process_memory_limit: usize,
    job_memory_limit: usize,
    peak_process_memory_used: usize,
    peak_job_memory_used: usize,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateJobObjectW(attributes: *const c_void, name: *const u16) -> *mut c_void;
    fn SetInformationJobObject(
        job: *mut c_void,
        class: u32,
        information: *const c_void,
        length: u32,
    ) -> i32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
    fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
    fn CancelSynchronousIo(thread: *mut c_void) -> i32;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn badge_hover_starts_hidden_prewarm_host_with_dismiss_badge() {
        assert_eq!(
            badge_hover_start(),
            (ResidentToUi::DismissBadge, true),
            "hover must dismiss the badge and run the hidden prewarm host"
        );
    }

    #[test]
    fn hidden_resident_startup_does_not_request_a_ui_child() {
        assert_eq!(initial_ui_command(true, false), None);
        assert_eq!(initial_ui_command(true, true), None);
        assert_eq!(
            initial_ui_command(false, true),
            Some(ResidentToUi::OpenSettings)
        );
    }
}
