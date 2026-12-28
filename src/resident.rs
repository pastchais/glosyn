use std::collections::VecDeque;
use std::ffi::c_void;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{Sender, unbounded};
use futures_util::Stream;
use global_hotkey::{GlobalHotKeyEvent, HotKeyState};
use tray_icon::{TrayIcon, TrayIconBuilder};

use crate::app::{self, BadgeState, HotkeyAction, Hotkeys};
use crate::config::{self, Settings};
use crate::ipc::{self, BadgeSelection, PipeConnection, ResidentToUi, UiToResident};
use crate::platform::{self, BadgeAction, TrayMenuAction, TrayMenuState, WakeupAction};
use crate::trigger::{self, TriggerEvent, TriggerHandle};
use crate::updater::{UpdateState, session};
use crate::{audio, desktop::Wake, screen, selection, translate::dictionary};

const MAX_PENDING_COMMANDS: usize = 128;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const BADGE_CHECK_INTERVAL: Duration = Duration::from_millis(90);

enum Event {
    Update(Box<session::Event>),
    Wakeup(WakeupAction),
    Tray(TrayAction),
    Connected(PipeConnection),
    UiMessage(UiToResident),
    Disconnected,
    BadgeHover,
    BadgeClick(platform::BadgeClick),
}

#[derive(Clone)]
struct EventSender {
    sender: Sender<Event>,
    wake: Arc<platform::ResidentWake>,
}

impl EventSender {
    fn send(&self, event: Event) -> bool {
        if self.sender.send(event).is_err() {
            return false;
        }
        self.wake.notify();
        true
    }
}

fn wait_timeout(
    now: Instant,
    handshake_deadline: Option<Instant>,
    badge_deadline: Option<Instant>,
) -> Result<Option<Duration>, String> {
    if handshake_deadline.is_some_and(|deadline| deadline <= now) {
        return Err("UI 子进程 IPC 握手超时。".into());
    }
    let handshake = handshake_deadline.map(|deadline| deadline.duration_since(now));
    let badge = badge_deadline.map(|deadline| {
        let remaining = deadline.saturating_duration_since(now);
        if remaining.is_zero() {
            BADGE_CHECK_INTERVAL
        } else {
            remaining.min(BADGE_CHECK_INTERVAL)
        }
    });
    Ok(handshake.into_iter().chain(badge).min())
}

fn dismiss_badge(badge: &mut Option<BadgeState>, trigger: &TriggerHandle) {
    if !platform::badge_menu_active() && badge.take().is_some() {
        platform::hide_native_badge();
        trigger.set_badge_visible(false);
    }
}

#[derive(Clone, Copy)]
enum TrayAction {
    TogglePanel,
    Command(TrayMenuAction),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RegistrationChange {
    Suspend,
    Resume,
    Configure,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct ResidentInput {
    selection_paused: bool,
    local_session: Option<uuid::Uuid>,
    local_blocked: bool,
    badge_blocked: bool,
    pinned: bool,
    recording: bool,
    pending_config: bool,
}

impl ResidentInput {
    fn end_local_session(&mut self, id: uuid::Uuid) {
        if self.local_session == Some(id) {
            self.local_session = None;
        }
    }

    fn record(&mut self, recording: bool) -> Option<RegistrationChange> {
        if self.recording == recording {
            return None;
        }
        self.recording = recording;
        if recording {
            Some(RegistrationChange::Suspend)
        } else if std::mem::take(&mut self.pending_config) {
            Some(RegistrationChange::Configure)
        } else {
            Some(RegistrationChange::Resume)
        }
    }

    fn reload(&mut self) -> Option<RegistrationChange> {
        self.pending_config = self.recording;
        (!self.recording).then_some(RegistrationChange::Configure)
    }

    fn host_hidden(&mut self) -> Option<RegistrationChange> {
        self.pinned = false;
        self.record(false)
    }

    fn following(&self, settings: &Settings) -> bool {
        self.pinned && settings.pin_follow_selection && !self.selection_paused && !self.recording
    }

    fn trigger_config(&self, settings: &Settings) -> trigger::TriggerConfig {
        let mut config = app::build_trigger_config(settings);
        config.paused = self.selection_paused;
        config.selection_badge &= !self.badge_blocked;
        config.follow_selection = self.following(settings);
        config
    }

    fn accepts(&self, event: &TriggerEvent, settings: &Settings) -> bool {
        if self.selection_paused || self.recording {
            return false;
        }
        match event {
            TriggerEvent::FollowSelection { .. } | TriggerEvent::FollowSelectionCapture { .. } => {
                self.following(settings)
            }
            TriggerEvent::HoverSelection(_) => {
                settings.hotkeys.selection_badge && !self.badge_blocked && !self.following(settings)
            }
            _ => true,
        }
    }
}

fn hotkey_command(action: HotkeyAction, host_running: bool) -> ResidentToUi {
    match action {
        HotkeyAction::Panel if host_running => ResidentToUi::TogglePanel,
        HotkeyAction::Panel => ResidentToUi::OpenPanel,
        HotkeyAction::Selection => ResidentToUi::CaptureSelection(Some(BadgeSelection::new(
            platform::foreground_window(),
            None,
        ))),
        HotkeyAction::Replace => {
            ResidentToUi::ReplaceSelection(BadgeSelection::new(platform::foreground_window(), None))
        }
        HotkeyAction::Ocr => ResidentToUi::StartSnip,
        HotkeyAction::Minimal => ResidentToUi::ToggleMinimal,
    }
}

fn hotkey_report(reported: &mut Option<Vec<String>>, errors: &[String]) -> Option<ResidentToUi> {
    if reported.as_deref() == Some(errors) {
        return None;
    }
    *reported = Some(errors.to_vec());
    Some(ResidentToUi::HotkeyErrors(errors.to_vec()))
}

struct UiHost {
    child: Child,
    connection: Option<Arc<PipeConnection>>,
    ready: bool,
    reported_errors: Option<Vec<String>>,
    expected_exit: bool,
    started_at: Instant,
    accept_thread: Option<(ipc::PipeServer, JoinHandle<()>)>,
    pending: VecDeque<ResidentToUi>,
}

pub fn run(
    settings: Settings,
    open_settings: bool,
    hidden: bool,
    startup: crate::updater::Startup,
) -> Result<(), String> {
    crate::diagnostics::set_file_logging(settings.diagnostics_logging);
    let job = Job::new()?;
    let wakeups = platform::WakeupEvents::new()?;
    let wake = platform::ResidentWake::new()?;
    let (sender, event_rx) = unbounded();
    let event_tx = EventSender {
        sender,
        wake: wake.clone(),
    };
    let mut hotkeys = app::build_hotkeys(&settings).ok_or("无法初始化全局快捷键。")?;
    let mut autostart_error = platform::check_autostart(settings.login_mode).err();
    let mut tray_dark = platform::system_dark_snapshot();
    let mut tray_icon = build_tray(&hotkeys.errors, tray_dark);
    let mut input = ResidentInput::default();
    audio::set_local_only(input.local_session.is_some());
    let update_tx = event_tx.clone();
    let mut updates = session::Session::new(&settings.update, move |event| {
        update_tx.send(Event::Update(Box::new(event)));
    });
    let mut update_state = UpdateState::Idle;
    let tray_state = Arc::new(Mutex::new(build_tray_state(
        &settings, &hotkeys, None, input,
    )));
    let tray_popup = platform::create_tray_popup_host();
    let tray_ready = tray_icon.is_some() && tray_popup != 0;
    if !tray_ready {
        hotkeys.errors.push(app::TRAY_UNAVAILABLE.into());
    }
    install_tray_events(event_tx.clone(), tray_state.clone(), tray_popup);

    let trigger_config = input.trigger_config(&settings);
    let (trigger_handle, trigger_rx, mut keyboard) =
        trigger::spawn_resident(trigger_config, wake.clone());
    let hotkey_rx = GlobalHotKeyEvent::receiver();
    let hover_tx = event_tx.clone();
    platform::set_badge_hover_handler(move || {
        hover_tx.send(Event::BadgeHover);
    });
    let click_tx = event_tx.clone();
    platform::set_badge_click_handler(move |click| {
        click_tx.send(Event::BadgeClick(click));
    });
    let mut badge: Option<BadgeState> = None;
    let (audio_wake, audio_rx) = Wake::channel();
    let mut audio_rx = std::pin::pin!(audio_rx);
    let waker = Waker::from(wake.clone());
    let mut audio_context = Context::from_waker(&waker);

    let mut settings = settings;
    let mut ui_host = None;
    let mut last_snip: Option<app::LastSnipRegion> = None;

    let integrations = app::check_startup_integrations(&settings, Some(&hotkeys), tray_ready);
    let mut startup = Some((startup, integrations));
    if let Some(command) = initial_ui_command(hidden, open_settings) {
        start_ui_host(&mut ui_host, &job, &event_tx, command, false)?;
    } else if let Some((startup, integrations)) = startup.take() {
        startup.ready(integrations)?;
    }

    loop {
        if !platform::pump_thread_messages() {
            break;
        }
        keyboard.drain();
        while let Poll::Ready(Some(())) = audio_rx.as_mut().poll_next(&mut audio_context) {
            if let Some(error) = audio::take_error() {
                platform::show_error(&error);
            }
        }
        if let Some(active) = &badge
            && (active.should_dismiss(
                Instant::now(),
                screen::cursor_position(),
                platform::badge_menu_active() || platform::badge_hover_active(),
            ) || !active.selection.is_current())
        {
            dismiss_badge(&mut badge, &trigger_handle);
        }
        let previous_input = input;
        let previous_follow = settings.pin_follow_selection;
        let mut registration = None;
        let mut reloaded = false;
        let mut tray_sync = false;
        let mut update_request = None;
        let mut changed = false;
        let mut progress_only = false;
        let mut manual = false;
        crossbeam_channel::select_biased! {
            recv(event_rx) -> event => match event {
                Ok(Event::Update(event)) => {
                    let event = *event;
                    let installing = matches!(event, session::Event::Installed { .. });
                    manual = updates.manual();
                    progress_only = matches!(event, session::Event::Progress { .. });
                    changed |= updates.accept(&mut update_state, event);
                    if matches!(update_state, UpdateState::Restarting) {
                        break;
                    }
                    if installing {
                        hotkeys.resume();
                        trigger_handle.set_suspended(input.recording);
                        if let UpdateState::Failed { message, .. } = &update_state
                            && !ui_host.as_ref().is_some_and(|host| host.ready && !host.expected_exit)
                        {
                            platform::show_error(message);
                        }
                    }
                }
                Ok(Event::Wakeup(_) | Event::Tray(_) | Event::BadgeClick(_) | Event::BadgeHover | Event::UiMessage(_))
                    if update_state.blocks_work() => continue,
                Ok(Event::Wakeup(WakeupAction::Restart)) => {
                    event_tx.send(Event::Tray(TrayAction::Command(TrayMenuAction::Quit)));
                }
                Ok(Event::Wakeup(WakeupAction::Settings)) => enqueue_ui_command(&mut ui_host, &job, &event_tx, ResidentToUi::OpenSettings)?,
                Ok(Event::Wakeup(WakeupAction::Bubble)) => enqueue_ui_command(&mut ui_host, &job, &event_tx, ResidentToUi::OpenPanel)?,
                Ok(Event::Tray(TrayAction::TogglePanel)) => {
                    let command = hotkey_command(HotkeyAction::Panel, ui_host.is_some());
                    enqueue_ui_command(&mut ui_host, &job, &event_tx, command)?;
                }
                Ok(Event::Tray(TrayAction::Command(action))) => match action {
                    TrayMenuAction::Open => enqueue_ui_command(&mut ui_host, &job, &event_tx, ResidentToUi::OpenPanel)?,
                    TrayMenuAction::Selection => enqueue_ui_command(&mut ui_host, &job, &event_tx, ResidentToUi::CaptureSelection(None))?,
                    TrayMenuAction::Ocr => enqueue_ui_command(&mut ui_host, &job, &event_tx, ResidentToUi::StartSnip)?,
                    TrayMenuAction::TranslateClipboard => enqueue_ui_command(&mut ui_host, &job, &event_tx, ResidentToUi::TranslateClipboard)?,
                    TrayMenuAction::Settings => enqueue_ui_command(&mut ui_host, &job, &event_tx, ResidentToUi::OpenSettings)?,
                    TrayMenuAction::CheckUpdate => {
                        if input.local_session.is_none() {
                            enqueue_ui_command(&mut ui_host, &job, &event_tx, ResidentToUi::OpenSettingsAbout)?;
                        }
                    }
                    TrayMenuAction::ToggleMinimal => enqueue_ui_command(&mut ui_host, &job, &event_tx, ResidentToUi::ToggleMinimal)?,
                    TrayMenuAction::ToggleLocalOnly => {
                        input.local_session = input.local_session.is_none().then(uuid::Uuid::new_v4);
                        audio::set_local_only(input.local_session.is_some());
                    }
                    TrayMenuAction::TogglePauseSelection => {
                        input.selection_paused = !input.selection_paused;
                        send_ui(&ui_host, ResidentToUi::SelectionPaused(input.selection_paused))?;
                    }
                    TrayMenuAction::TogglePinFollow if ui_host.is_some() => {
                        enqueue_ui_command(&mut ui_host, &job, &event_tx, ResidentToUi::TogglePinFollow)?;
                    }
                    TrayMenuAction::TogglePinFollow => {
                        let mut next = settings.clone();
                        next.pin_follow_selection = !next.pin_follow_selection;
                        match config::save(&next) {
                            Ok(()) => settings = next,
                            Err(error) => platform::show_error(&error),
                        }
                    }
                    TrayMenuAction::Quit => {
                        if selection::has_backup() && let Err(error) =
                            platform::resolve_badge_clipboard(tray_popup, "退出前请处理剪贴板备份。")
                        {
                            platform::show_error(&error);
                            continue;
                        }
                        if ui_host.as_ref().is_some_and(|host| !host.expected_exit) {
                            enqueue_ui_command(&mut ui_host, &job, &event_tx, ResidentToUi::Shutdown)?;
                        } else if let Some(request) = session::install_on_exit(&settings.update, &update_state, input.local_session.is_some()) {
                            update_request = Some(request);
                        } else if !matches!(update_state, UpdateState::Downloading { .. }) || platform::confirm_cancel_download() {
                            break;
                        }
                    }
                },
                Ok(Event::BadgeClick(click)) => {
                    let Some(active) = badge.take() else { continue };
                    trigger_handle.set_badge_visible(false);
                    let selected = platform::resolve_badge_click(click);
                    if input.selection_paused || input.recording || input.badge_blocked {
                        continue;
                    }
                    let action = match selected {
                        Ok(Some(action)) => action,
                        Ok(None) => continue,
                        Err(error) => {
                            platform::show_error(&error);
                            continue;
                        }
                    };
                    if let Some(command) = dispatch_badge_action(
                        action, active.selection, tray_popup, &settings, input.local_session.is_some(), &audio_wake,
                    ) {
                        enqueue_ui_command(&mut ui_host, &job, &event_tx, command)?;
                    }
                }
                Ok(Event::BadgeHover) => {
                    if input.local_session.is_none() && badge.is_some() && platform::badge_hover_active() && ui_host.is_none() {
                        let (command, prewarm) = badge_hover_start();
                        start_ui_host(&mut ui_host, &job, &event_tx, command, prewarm)?;
                    }
                }
                Ok(Event::Connected(connection)) => {
                    let connection = Arc::new(connection);
                    connection.send_resident(ResidentToUi::LocalSession(input.local_session))?;
                    if let Some(host) = &mut ui_host { host.connection = Some(connection.clone()); }
                    let reader_tx = event_tx.clone();
                    std::thread::spawn(move || {
                        while let Ok((_, Some(message))) = connection.receive() {
                            if !reader_tx.send(Event::UiMessage(message)) {
                                break;
                            }
                        }
                        reader_tx.send(Event::Disconnected);
                    });
                }
                Ok(Event::UiMessage(message)) => match message {
                    UiToResident::Ready => if let Some(host) = &mut ui_host && !host.ready {
                        host.ready = true;
                        if input.selection_paused {
                            host.pending.push_front(ResidentToUi::SelectionPaused(true));
                        }
                        if let Some(region) = &last_snip {
                            host.pending.push_front(ResidentToUi::RestoreSnip(region.clone()));
                        }
                        host.pending.push_front(ResidentToUi::UpdateState {
                            state: Box::new(update_state.clone()), manual: false,
                        });
                        if let Some(error) = autostart_error.take() {
                            host.pending.push_back(ResidentToUi::AutostartError(error));
                        }
                        flush_pending(host)?;
                        if let Some((startup, integrations)) = startup.take() {
                            startup.ready(integrations)?;
                        }
                    },
                    UiToResident::HideToResident => registration = input.host_hidden(),
                    UiToResident::IdleExit => {
                        if let Some(host) = &mut ui_host { host.expected_exit = true; }
                        registration = input.host_hidden();
                    }
                    UiToResident::QuitAll => break,
                    UiToResident::Update(request) => update_request = Some(request),
                    UiToResident::HotkeySuspend(recording) => registration = input.record(recording),
                    UiToResident::PrepareHotkeys(combos) => {
                        input.record(false);
                        let result = hotkeys.prepare(&combos);
                        send_ui(&ui_host, ResidentToUi::HotkeysPrepared(result))?;
                    }
                    UiToResident::CancelHotkeys => hotkeys.cancel_prepared(),
                    UiToResident::RememberSnip(region) => last_snip = Some(region),
                    UiToResident::SelectionPaused(paused) => input.selection_paused = paused,
                    UiToResident::EndLocalSession(id) => {
                        input.end_local_session(id);
                        audio::set_local_only(input.local_session.is_some());
                    }
                    UiToResident::TraySync { pinned, pin_follow, minimal, dark, local_blocked, badge_blocked } => {
                        input.local_blocked = local_blocked;
                        input.badge_blocked = badge_blocked;
                        input.pinned = pinned && ui_host.as_ref().is_some_and(|host| host.ready && !host.expected_exit);
                        settings.pin_follow_selection = pin_follow;
                        settings.minimal_translation = minimal;
                        tray_sync = true;
                        if tray_dark != dark {
                            tray_dark = dark;
                            if let (Some(icon), Some(image)) = (&tray_icon, load_tray_icon(dark)) { let _ = icon.set_icon(Some(image)); }
                        }
                    }
                    UiToResident::ConfigChanged => match config::load() {
                        Ok(next) => {
                            if settings.hotkeys != next.hotkeys {
                                registration = input.reload();
                            }
                            changed |= updates.reconfigure(&mut update_state, &next.update);
                            crate::diagnostics::set_file_logging(next.diagnostics_logging);
                            settings = next;
                            reloaded = true;
                        }
                        Err(error) => {
                            hotkeys.cancel_prepared();
                            send_ui(&ui_host, ResidentToUi::SettingsError(error))?;
                        }
                    },
                },
                Ok(Event::Disconnected) => {
                    hotkeys.cancel_prepared();
                    input.local_blocked = false;
                    input.badge_blocked = false;
                    registration = input.host_hidden();
                    if let Some(mut host) = ui_host.take() {
                        if !host.expected_exit {
                            let _ = host.child.kill();
                        }
                        if !host.ready { return Err("UI 子进程在握手完成前退出。".into()); }
                        if host.expected_exit {
                            for command in host.pending.drain(..) {
                                enqueue_ui_command(&mut ui_host, &job, &event_tx, command)?;
                            }
                            if ui_host.is_none() && badge.is_none() {
                                platform::trim_working_set();
                            }
                        }
                    }
                }
                Err(_) => return Err("常驻事件通道已关闭。".into()),
            },
            recv(trigger_rx) -> event => {
                let event = event.map_err(|_| "触发器事件通道已关闭。")?;
                if !update_state.blocks_work() && input.accepts(&event, &settings) && !platform::badge_menu_active() {
                    match event {
                        TriggerEvent::HoverSelection(selection) => {
                            if let Some(active) = BadgeState::place(selection, &settings, input.local_session.is_some()) {
                                if let Err(error) = platform::show_native_badge(&active.frame) {
                                    platform::hide_native_badge();
                                    badge = None;
                                    trigger_handle.set_badge_visible(false);
                                    platform::show_error(&error);
                                    continue;
                                }
                                badge = Some(active);
                                trigger_handle.set_badge_visible(true);
                            }
                        }
                        TriggerEvent::DoubleCtrl { source_hwnd } => {
                            dismiss_badge(&mut badge, &trigger_handle);
                            if platform::foreground_window() == source_hwnd {
                                let selection = BadgeSelection::new(source_hwnd, None);
                                enqueue_ui_command(&mut ui_host, &job, &event_tx, ResidentToUi::TranslateBadge(selection))?;
                            }
                        }
                        TriggerEvent::FollowSelection { text, source_hwnd } => {
                            send_ui(&ui_host, ResidentToUi::FollowSelection { text, source_hwnd })?;
                        }
                        TriggerEvent::FollowSelectionCapture { source_hwnd } => {
                            send_ui(&ui_host, ResidentToUi::FollowCapture { source_hwnd })?;
                        }
                        TriggerEvent::DismissBadge => dismiss_badge(&mut badge, &trigger_handle),
                    }
                }
            },
            recv(hotkey_rx) -> event => if let Ok(event) = event && !update_state.blocks_work() && !input.recording && event.state == HotKeyState::Pressed && let Some(action) = hotkeys.action(event.id) {
                if action != HotkeyAction::Ocr && settings.fullscreen_dnd && platform::fullscreen_reason().is_busy() {
                    continue;
                }
                dismiss_badge(&mut badge, &trigger_handle);
                let command = hotkey_command(action, ui_host.as_ref().is_some_and(|host| !host.expected_exit));
                enqueue_ui_command(&mut ui_host, &job, &event_tx, command)?;
            },
            default => {
                let handshake = ui_host.as_ref().filter(|host| !host.ready)
                    .map(|host| host.started_at + HANDSHAKE_TIMEOUT);
                let expires = badge.as_ref().map(|active| active.expires);
                let timeout = wait_timeout(Instant::now(), handshake, expires)?
                    .into_iter().chain(updates.delay(&update_state)).min();
                if let Some(action) = wakeups.wait_for_input(&wake, timeout)? {
                    event_tx.send(Event::Wakeup(action));
                }
            },
        }
        if previous_input.local_session != input.local_session {
            audio::set_local_only(input.local_session.is_some());
            audio::stop(None);
            dismiss_badge(&mut badge, &trigger_handle);
            if previous_input.local_session.is_some()
                && let Some(host) = &mut ui_host
            {
                host.pending.retain(|command| !command.carries_query());
            }
            changed |= updates.pause_network(&mut update_state, input.local_session.is_some());
            send_ui(&ui_host, ResidentToUi::LocalSession(input.local_session))?;
        }
        if let Some(request) = update_request {
            let installing = input.local_session.is_none()
                && matches!(request, session::Request::Install { .. });
            if installing {
                dismiss_badge(&mut badge, &trigger_handle);
                hotkeys.suspend();
                trigger_handle.set_suspended(true);
            }
            match updates.request(&mut update_state, request) {
                Ok(updated) => changed |= updated,
                Err(error) => {
                    if installing {
                        hotkeys.resume();
                        trigger_handle.set_suspended(input.recording);
                    }
                    changed = true;
                    platform::show_error(&error);
                }
            }
        }
        if !changed {
            changed = updates.tick(&mut update_state);
        }
        if changed {
            tray_sync = true;
            if ui_host
                .as_ref()
                .is_some_and(|host| host.ready && !host.expected_exit)
            {
                let message = match &update_state {
                    UpdateState::Downloading { progress, .. } if progress_only => {
                        ResidentToUi::UpdateProgress(progress.clone())
                    }
                    _ => ResidentToUi::UpdateState {
                        state: Box::new(update_state.clone()),
                        manual,
                    },
                };
                if let Err(error) = send_ui(&ui_host, message) {
                    crate::diagnostics::warn(
                        crate::diagnostics::Category::Updater,
                        "update_status_send_failed",
                        serde_json::json!({"error":error}),
                    );
                }
            }
        }
        if let Some(change) = registration {
            match change {
                RegistrationChange::Suspend => hotkeys.suspend(),
                RegistrationChange::Resume => hotkeys.resume(),
                RegistrationChange::Configure => hotkeys.configure(&settings, true),
            }
            if let Some(icon) = &tray_icon {
                let _ = icon.set_tooltip(Some(tray_tooltip(&hotkeys.errors)));
            }
        }
        if input.recording != previous_input.recording {
            trigger_handle.set_suspended(input.recording);
        }
        if reloaded || previous_input != input || previous_follow != settings.pin_follow_selection {
            if reloaded
                || input.recording
                || input.selection_paused
                || input.badge_blocked
                || input.following(&settings)
            {
                dismiss_badge(&mut badge, &trigger_handle);
            }
            trigger_handle.update_config(input.trigger_config(&settings));
            tray_sync = true;
        }
        if tray_sync && let Ok(mut shared) = tray_state.lock() {
            *shared = build_tray_state(
                &settings,
                &hotkeys,
                app::tray_update_label(&update_state),
                input,
            );
        }
        if let Some(host) = &mut ui_host
            && host.ready
            && !host.expected_exit
            && let Some(report) = hotkey_report(&mut host.reported_errors, &hotkeys.errors)
        {
            send_ui(&ui_host, report)?;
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

fn badge_ui_command(action: BadgeAction, selection: &BadgeSelection) -> Option<ResidentToUi> {
    match action {
        BadgeAction::Translate => Some(ResidentToUi::TranslateBadge(selection.clone())),
        BadgeAction::Polish => Some(ResidentToUi::PolishBadge(selection.clone())),
        BadgeAction::Replace => Some(ResidentToUi::ReplaceBadge(selection.clone())),
        BadgeAction::Customize => Some(ResidentToUi::CustomizeBadge),
        BadgeAction::Speak | BadgeAction::Lookup | BadgeAction::Copy => None,
    }
}

pub(crate) fn dispatch_badge_action(
    action: BadgeAction,
    selection: BadgeSelection,
    owner: isize,
    settings: &Settings,
    local_only: bool,
    wake: &Wake,
) -> Option<ResidentToUi> {
    if !settings.hotkeys.selection_badge
        || !selection.is_current()
        || !trigger::window_allowed(&app::build_trigger_config(settings), selection.source_hwnd)
    {
        return None;
    }
    if local_only
        && matches!(
            action,
            BadgeAction::Lookup | BadgeAction::Replace | BadgeAction::Polish
        )
    {
        return Some(ResidentToUi::TranslateBadge(selection));
    }
    if let Some(command) = badge_ui_command(action, &selection) {
        return Some(command);
    }
    let online = settings.online_pronunciation;
    let privacy_epoch = audio::local_session_epoch();
    let wake = wake.clone();
    std::thread::spawn(move || {
        if let Err(error) =
            local_badge_action(action, selection, owner, online, privacy_epoch, wake)
        {
            platform::show_error(&error);
        }
    });
    None
}

fn lookup_message(text: &str) -> String {
    let word = dictionary::clean_lookup_word(text);
    let result = if dictionary::is_short_cjk_word_query(word) {
        dictionary::lookup_cjk_pos(word)
    } else if dictionary::is_english_word_query(word) {
        dictionary::lookup(word).map(Some)
    } else {
        return "请选择一个单词或短语。".into();
    };
    match result {
        Ok(Some(entry)) => format!("{}\n{}", entry.headword, entry.display_text()),
        Err(error) if !error.is_skip() => error.user_message(),
        _ => format!("离线词典中未找到「{word}」。"),
    }
}

fn badge_capture_text(
    action: BadgeAction,
    result: Result<selection::CaptureResult, selection::CaptureError>,
    resolve: impl FnOnce(&str) -> Result<platform::BadgeClipboardResolution, String>,
) -> Result<Option<String>, String> {
    match result {
        Ok(captured) => {
            if let Some(warning) = captured.warning {
                resolve(&warning)?;
                if action == BadgeAction::Copy {
                    return Ok(None);
                }
            }
            Ok(Some(captured.text))
        }
        Err(selection::CaptureError::Cancelled) => Ok(None),
        Err(selection::CaptureError::Failed(error)) => Err(error),
        Err(selection::CaptureError::RecoveryRequired(error)) => {
            resolve(&error)?;
            Ok(None)
        }
    }
}

fn local_badge_action(
    action: BadgeAction,
    selection: BadgeSelection,
    owner: isize,
    online: bool,
    privacy_epoch: u64,
    wake: Wake,
) -> Result<(), String> {
    if !selection.is_current() {
        return Ok(());
    }
    let captured = selection::replacement::capture_badge(
        &selection,
        owner,
        &selection::CaptureCancellation::default(),
    )
    .map(selection::CaptureResult::from);
    let Some(text) = badge_capture_text(action, captured, |warning| {
        platform::resolve_badge_clipboard(owner, warning)
    })?
    else {
        return Ok(());
    };
    if !selection.is_current() {
        return Ok(());
    }
    match action {
        BadgeAction::Copy => {
            selection::write_clipboard_text(owner, &text)?;
        }
        BadgeAction::Lookup => platform::show_dictionary_entry(&lookup_message(&text)),
        BadgeAction::Speak => {
            audio::toggle_speak_for_session(
                "badge",
                text,
                audio::VoiceAccent::Auto,
                online,
                wake,
                Some(privacy_epoch),
            );
        }
        BadgeAction::Translate
        | BadgeAction::Polish
        | BadgeAction::Replace
        | BadgeAction::Customize => unreachable!(),
    }
    Ok(())
}

fn enqueue_ui_command(
    ui_host: &mut Option<UiHost>,
    job: &Job,
    event_tx: &EventSender,
    command: ResidentToUi,
) -> Result<(), String> {
    if ui_host.is_none() {
        return start_ui_host(ui_host, job, event_tx, command, false);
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
        && (host.ready || matches!(command, ResidentToUi::LocalSession(_)))
        && !host.expected_exit
        && let Some(connection) = &host.connection
    {
        return connection.send_resident(command);
    }
    Ok(())
}

fn flush_pending(host: &mut UiHost) -> Result<(), String> {
    if !host.ready || host.expected_exit {
        return Ok(());
    }
    let Some(connection) = &host.connection else {
        return Ok(());
    };
    while let Some(mut command) = host.pending.pop_front() {
        if command
            .selection_mut()
            .is_none_or(|selection| selection.is_current())
        {
            connection.send_resident(command)?;
        }
    }
    Ok(())
}

fn host_start_flag(command: &ResidentToUi, prewarm: bool) -> Option<&'static str> {
    match command {
        ResidentToUi::OpenPanel => None,
        ResidentToUi::OpenSettings | ResidentToUi::OpenSettingsAbout => Some("--settings"),
        ResidentToUi::DismissBadge if prewarm => Some("--hidden-prewarm"),
        _ => Some("--hidden"),
    }
}

fn start_ui_host(
    ui_host: &mut Option<UiHost>,
    job: &Job,
    event_tx: &EventSender,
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
        .args(host_start_flag(&command, prewarm))
        .spawn()
        .map_err(|error| format!("无法启动 UI 子进程：{error}"))?;
    if let Err(error) = job.assign(child.id()) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    let accept_tx = event_tx.clone();
    let listener = server.clone();
    let accept_thread = std::thread::spawn(move || match listener.accept() {
        Ok(connection) => {
            accept_tx.send(Event::Connected(connection));
        }
        Err(_) => {
            accept_tx.send(Event::Disconnected);
        }
    });
    *ui_host = Some(UiHost {
        child,
        connection: None,
        ready: false,
        reported_errors: None,
        expected_exit: false,
        started_at: Instant::now(),
        accept_thread: Some((server, accept_thread)),
        pending: match command {
            ResidentToUi::OpenPanel | ResidentToUi::OpenSettings => VecDeque::new(),
            command => VecDeque::from([command]),
        },
    });
    Ok(())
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
    hotkeys: &Hotkeys,
    update_label: Option<String>,
    input: ResidentInput,
) -> TrayMenuState {
    let effective = |action| {
        if input.recording {
            return String::new();
        }
        hotkeys.effective.get(&action).cloned().unwrap_or_default()
    };
    TrayMenuState {
        panel_hotkey: effective(HotkeyAction::Panel),
        selection_hotkey: effective(HotkeyAction::Selection),
        ocr_hotkey: effective(HotkeyAction::Ocr),
        minimal_hotkey: effective(HotkeyAction::Minimal),
        update_label,
        warning: hotkeys.errors.first().cloned(),
        minimal_default: settings.minimal_translation,
        local_only: input.local_session.is_some(),
        local_blocked: input.local_blocked,
        selection_paused: input.selection_paused,
        pin_follow_selection: settings.pin_follow_selection,
    }
}

fn install_tray_events(tray_tx: EventSender, state: Arc<Mutex<TrayMenuState>>, popup_hwnd: isize) {
    use std::sync::atomic::{AtomicBool, Ordering};
    let menu_open = Arc::new(AtomicBool::new(false));
    tray_icon::TrayIconEvent::set_event_handler(Some(move |event| match event {
        tray_icon::TrayIconEvent::Click {
            button: tray_icon::MouseButton::Left,
            button_state: tray_icon::MouseButtonState::Up,
            ..
        } => {
            tray_tx.send(Event::Tray(TrayAction::TogglePanel));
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
                tray_tx.send(Event::Tray(TrayAction::Command(action)));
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

fn tray_tooltip(errors: &[String]) -> String {
    if let Some(error) = errors.first() {
        format!("Glosyn v{} — 桌面翻译\n{error}", env!("CARGO_PKG_VERSION"))
    } else {
        format!("Glosyn v{} — 桌面翻译", env!("CARGO_PKG_VERSION"))
    }
}

fn build_tray(errors: &[String], dark: bool) -> Option<TrayIcon> {
    TrayIconBuilder::new()
        .with_tooltip(tray_tooltip(errors))
        .with_icon(load_tray_icon(dark)?)
        .with_menu_on_left_click(false)
        .build()
        .ok()
}

struct Job(OwnedHandle);

impl Drop for UiHost {
    fn drop(&mut self) {
        if let Some((server, thread)) = self.accept_thread.take() {
            if self.connection.is_none() {
                server.cancel_accept();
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_session_rejects_a_previous_panels_delayed_close() {
        let first = uuid::Uuid::new_v4();
        let next = uuid::Uuid::new_v4();
        let mut input = ResidentInput {
            local_session: Some(next),
            ..Default::default()
        };
        input.end_local_session(first);
        assert_eq!(input.local_session, Some(next));
        input.end_local_session(next);
        assert!(input.local_session.is_none());
    }

    #[test]
    fn recording_releases_once_and_recovers_on_resume_or_host_loss() {
        let mut input = ResidentInput {
            selection_paused: true,
            ..Default::default()
        };
        assert_eq!(input.record(true), Some(RegistrationChange::Suspend));
        assert_eq!(input.record(true), None);
        assert_eq!(input.record(false), Some(RegistrationChange::Resume));
        assert!(!input.recording);
        assert!(input.selection_paused);
        assert_eq!(input.record(false), None);
        input.selection_paused = false;
        assert_eq!(input.record(true), Some(RegistrationChange::Suspend));
        assert_eq!(input.host_hidden(), Some(RegistrationChange::Resume));
        assert_eq!(input.host_hidden(), None);
        assert!(!input.recording);
        assert!(!input.selection_paused);
    }

    #[test]
    fn reload_does_not_reregister_while_recording() {
        let mut input = ResidentInput::default();
        assert_eq!(input.reload(), Some(RegistrationChange::Configure));
        input.record(true);
        assert_eq!(input.reload(), None);
        assert_eq!(input.reload(), None);
        assert_eq!(input.host_hidden(), Some(RegistrationChange::Configure));
        assert_eq!(input.record(false), None);
        input.record(true);
        assert_eq!(input.record(false), Some(RegistrationChange::Resume));
    }

    #[test]
    fn resident_reports_initial_errors_changes_and_clear_only_once_per_host() {
        let mut reported = None;
        let empty = ResidentToUi::HotkeyErrors(Vec::new());
        let errors = vec!["快捷键被占用".to_owned()];
        assert_eq!(hotkey_report(&mut reported, &[]), Some(empty.clone()));
        assert_eq!(hotkey_report(&mut reported, &[]), None);
        assert_eq!(
            hotkey_report(&mut reported, &errors),
            Some(ResidentToUi::HotkeyErrors(errors.clone()))
        );
        assert_eq!(hotkey_report(&mut reported, &errors), None);
        assert_eq!(hotkey_report(&mut reported, &[]), Some(empty));
        assert_eq!(hotkey_report(&mut reported, &[]), None);
        assert!(hotkey_report(&mut None, &errors).is_some());
    }

    #[test]
    fn panel_toggle_opens_only_on_cold_start_and_minimal_keeps_its_own_action() {
        assert_eq!(
            hotkey_command(HotkeyAction::Panel, false),
            ResidentToUi::OpenPanel
        );
        assert_eq!(
            hotkey_command(HotkeyAction::Panel, true),
            ResidentToUi::TogglePanel
        );
        for running in [true, false] {
            assert_eq!(
                hotkey_command(HotkeyAction::Minimal, running),
                ResidentToUi::ToggleMinimal
            );
        }
    }

    #[test]
    fn toolbar_only_triggers_for_an_idle_unpaused_host() {
        let mut settings = Settings::default();
        let selection = TriggerEvent::HoverSelection(BadgeSelection::default());
        let mut input = ResidentInput::default();
        assert!(!input.accepts(&selection, &settings));
        settings.hotkeys.selection_badge = true;
        assert!(input.accepts(&selection, &settings));
        input.badge_blocked = true;
        assert!(!input.accepts(&selection, &settings));
        assert!(!input.trigger_config(&settings).selection_badge);
        input.pinned = true;
        settings.pin_follow_selection = true;
        assert!(input.trigger_config(&settings).follow_selection);
        input.badge_blocked = false;
        assert!(!input.accepts(&selection, &settings));
        input.pinned = false;
        input.selection_paused = true;
        assert!(!input.accepts(&selection, &settings));
        input.selection_paused = false;
        assert!(input.accepts(&selection, &settings));
        assert!(settings.pin_follow_selection);
    }

    #[test]
    fn follow_requires_a_pinned_host_and_drops_late_capture_after_hide() {
        let mut settings = Settings {
            pin_follow_selection: true,
            ..Default::default()
        };
        let mut input = ResidentInput::default();
        let follow = TriggerEvent::FollowSelection {
            text: "选区".into(),
            source_hwnd: 42,
        };
        let capture = TriggerEvent::FollowSelectionCapture { source_hwnd: 42 };
        assert!(!input.trigger_config(&settings).follow_selection);
        assert!(!input.accepts(&capture, &settings));
        input.pinned = true;
        assert!(input.trigger_config(&settings).follow_selection);
        assert!(input.accepts(&follow, &settings));
        assert!(input.accepts(&capture, &settings));
        settings.pin_follow_selection = false;
        assert!(!input.trigger_config(&settings).follow_selection);
        assert!(!input.accepts(&follow, &settings));
        settings.pin_follow_selection = true;
        input.selection_paused = true;
        assert!(!input.trigger_config(&settings).follow_selection);
        input.selection_paused = false;
        input.record(true);
        assert!(!input.accepts(&capture, &settings));
        input.record(false);
        assert!(input.accepts(&capture, &settings));
        input.host_hidden();
        assert!(!input.trigger_config(&settings).follow_selection);
        assert!(!input.accepts(&follow, &settings));
        assert!(!input.accepts(&capture, &settings));
    }

    #[test]
    fn idle_wait_has_no_tick_and_uses_the_earliest_live_deadline() {
        let now = Instant::now();
        let handshake = Some(now + HANDSHAKE_TIMEOUT);
        let badge = Some(now + app::BADGE_LIFETIME);
        assert_eq!(wait_timeout(now, None, None).unwrap(), None);
        assert_eq!(
            wait_timeout(now, handshake, None).unwrap(),
            Some(Duration::from_secs(5))
        );
        assert_eq!(
            wait_timeout(now, handshake, badge).unwrap(),
            Some(Duration::from_millis(90))
        );
        let soon = Duration::from_millis(7);
        assert_eq!(
            wait_timeout(now, Some(now + soon), badge).unwrap(),
            Some(soon)
        );
        assert_eq!(
            wait_timeout(now, handshake, Some(now + soon)).unwrap(),
            Some(soon)
        );
        assert_eq!(
            wait_timeout(now, None, Some(now - soon)).unwrap(),
            Some(BADGE_CHECK_INTERVAL)
        );
        assert!(wait_timeout(now + HANDSHAKE_TIMEOUT, handshake, None).is_err());
    }

    #[test]
    fn badge_expires_without_cursor_and_respects_scaled_drift_except_in_menu() {
        let now = Instant::now();
        let badge = BadgeState {
            selection: BadgeSelection {
                source_hwnd: 42,
                source_pid: 71,
                local_foreground_epoch: Some(3),
                text: Some("原选区".into()),
                ..Default::default()
            },
            expires: now + app::BADGE_LIFETIME,
            anchor: (1000, 1000),
            frame: platform::NativeBadgeFrame::micro_for_test(1010, 1012, 30),
            scale: 2.5,
        };
        let end = now + Duration::from_millis(3600);
        assert!(!badge.should_dismiss(end - Duration::from_millis(1), None, false));
        assert!(badge.should_dismiss(end, None, false));
        assert!(!badge.should_dismiss(end, Some((1016, 1017)), false));
        assert!(!badge.should_dismiss(now, Some((725, 1000)), false));
        assert!(!badge.should_dismiss(now, Some((1315, 1042)), false));
        assert!(badge.should_dismiss(now, Some((1316, 1042)), false));
        assert!(badge.should_dismiss(now, Some((1240, 1242)), false));
        assert!(!badge.should_dismiss(end, Some((1500, 1500)), true));
        assert!(!badge.should_dismiss(end, Some((1016, 1017)), true));
    }

    #[test]
    fn ipc_and_audio_signal_the_waiter_without_polling_or_a_bridge_thread() {
        let wake = platform::ResidentWake::new().unwrap();
        let (sender, receiver) = unbounded();
        let events = EventSender {
            sender,
            wake: wake.clone(),
        };
        assert!(events.send(Event::UiMessage(UiToResident::Ready)));
        assert!(events.send(Event::Disconnected));
        assert!(wake.take_notification());
        assert!(!wake.take_notification());
        assert!(matches!(
            receiver.try_recv(),
            Ok(Event::UiMessage(UiToResident::Ready))
        ));
        assert!(matches!(receiver.try_recv(), Ok(Event::Disconnected)));

        let (audio, receiver) = Wake::channel();
        let mut receiver = std::pin::pin!(receiver);
        let waker = Waker::from(wake.clone());
        let mut context = Context::from_waker(&waker);
        for _ in 0..2 {
            assert!(receiver.as_mut().poll_next(&mut context).is_pending());
            audio.send();
            assert!(wake.take_notification());
            assert!(matches!(
                receiver.as_mut().poll_next(&mut context),
                Poll::Ready(Some(()))
            ));
        }
    }

    #[test]
    fn badge_commands_keep_the_original_window_and_selection_across_ipc() {
        let mut selection = BadgeSelection {
            source_hwnd: 42,
            source_pid: 71,
            local_foreground_epoch: Some(3),
            text: Some("原选区".into()),
            cursor: Some((-12, 34)),
            drag_start: None,
            focused_hwnd: Some(45),
            snapshot: None,
        };
        for text in [Some("原选区".to_owned()), None] {
            selection.text = text;
            let mut expected = selection.clone();
            expected.local_foreground_epoch = None;
            for (action, received) in [
                (
                    BadgeAction::Translate,
                    ResidentToUi::TranslateBadge(expected.clone()),
                ),
                (
                    BadgeAction::Polish,
                    ResidentToUi::PolishBadge(expected.clone()),
                ),
                (
                    BadgeAction::Replace,
                    ResidentToUi::ReplaceBadge(expected.clone()),
                ),
            ] {
                let command = badge_ui_command(action, &selection).unwrap();
                let payload = serde_json::to_vec(&command).unwrap();
                assert_eq!(
                    serde_json::from_slice::<ResidentToUi>(&payload).unwrap(),
                    received
                );
            }
        }
        for action in [BadgeAction::Copy, BadgeAction::Speak, BadgeAction::Lookup] {
            assert_eq!(badge_ui_command(action, &selection), None);
        }
    }

    #[test]
    fn badge_copy_never_writes_after_clipboard_resolution() {
        use platform::BadgeClipboardResolution::{KeptCurrent, Restored};

        for resolution in [KeptCurrent, Restored] {
            let captured = selection::CaptureResult {
                text: "选区".into(),
                warning: Some("剪贴板冲突".into()),
            };
            let pending_write = badge_capture_text(BadgeAction::Copy, Ok(captured), |warning| {
                assert_eq!(warning, "剪贴板冲突");
                Ok(resolution)
            })
            .unwrap();
            assert_eq!(pending_write, None, "{resolution:?} must stop Copy");
        }
        let copy = badge_capture_text(BadgeAction::Copy, Ok("正常选区".into()), |_| {
            panic!("no conflict")
        });
        assert_eq!(copy.unwrap().as_deref(), Some("正常选区"));
        let failure = badge_capture_text(
            BadgeAction::Copy,
            Err(selection::CaptureError::RecoveryRequired("冲突".into())),
            |_| Err("恢复失败".into()),
        );
        assert_eq!(failure.unwrap_err(), "恢复失败");
    }

    #[test]
    fn badge_hover_starts_hidden_prewarm_host_with_dismiss_badge() {
        assert_eq!(
            badge_hover_start(),
            (ResidentToUi::DismissBadge, true),
            "hover must dismiss the badge and run the hidden prewarm host"
        );
    }

    #[test]
    fn hidden_capture_does_not_start_a_network_prewarm() {
        for command in [
            ResidentToUi::StartSnip,
            ResidentToUi::TranslateClipboard,
            ResidentToUi::CaptureSelection(None),
            ResidentToUi::ReplaceSelection(BadgeSelection::new(0, None)),
        ] {
            assert_eq!(host_start_flag(&command, false), Some("--hidden"));
        }
        let (command, prewarm) = badge_hover_start();
        assert_eq!(host_start_flag(&command, prewarm), Some("--hidden-prewarm"));
        assert_eq!(host_start_flag(&ResidentToUi::OpenPanel, false), None);
        assert_eq!(
            host_start_flag(&ResidentToUi::OpenSettings, false),
            Some("--settings")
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
