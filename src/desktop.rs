use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use futures_util::FutureExt;
use gpui_kit::component::WindowExt;
use gpui_kit::*;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::{activate_action, draw_hidden_panel, press_hidden_key, run_hidden_panel};

use crate::{
    app::{GlosynApp, Mode, position_bubble},
    config::{BackdropStyle, Settings},
    platform, screen,
    ui::Panel,
};

#[cfg(not(test))]
const DEFAULT_WARM_WINDOW_GRACE: Duration = Duration::from_secs(60);
#[cfg(test)]
static TEST_WARM_WINDOW_GRACE_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(60_000);
const STREAMING_RESIZE_INTERVAL: Duration = Duration::from_millis(16);

#[derive(Default)]
struct FitResizeState {
    last: Option<(isize, Instant)>,
    pending: Option<(isize, u64, i32, i32)>,
    scheduled: bool,
}

static FIT_RESIZE_STATE: OnceLock<Mutex<FitResizeState>> = OnceLock::new();

#[cfg(test)]
fn warm_window_grace() -> Duration {
    Duration::from_millis(TEST_WARM_WINDOW_GRACE_MS.load(std::sync::atomic::Ordering::Relaxed))
}

#[cfg(not(test))]
fn warm_window_grace() -> Duration {
    DEFAULT_WARM_WINDOW_GRACE
}

fn warm_window_expired(hidden_since: Instant, now: Instant, grace: Duration) -> bool {
    now.saturating_duration_since(hidden_since) >= grace
}

fn host_idle_deadline(
    since: &mut Option<Instant>,
    hidden_host: bool,
    has_pending_work: bool,
    now: Instant,
    grace: Duration,
) -> Option<Instant> {
    if !hidden_host || has_pending_work {
        *since = None;
        return None;
    }
    Some(*since.get_or_insert(now) + grace)
}

#[cfg(test)]
pub(crate) fn set_warm_window_grace_for_tests(grace: Duration) {
    TEST_WARM_WINDOW_GRACE_MS.store(
        grace.as_millis().min(u64::MAX as u128) as u64,
        std::sync::atomic::Ordering::Relaxed,
    );
}

/// A single pending notification is enough: the foreground task drains all producers.
#[derive(Clone)]
pub struct Wake(async_channel::Sender<()>);

impl Wake {
    pub fn channel() -> (Self, async_channel::Receiver<()>) {
        let (tx, rx) = async_channel::bounded(1);
        (Self(tx), rx)
    }

    pub fn send(&self) {
        let _ = self.0.try_send(());
    }
}

fn application() -> Application {
    gpui_kit::application()
        .with_assets(crate::ui::style::Assets)
        .with_quit_mode(QuitMode::Explicit)
        .with_windowing(WindowingRequest::Headless)
}

fn panel_backdrop(mode: Mode, requested: BackdropStyle) -> BackdropStyle {
    if mode == Mode::Snip
        || !platform::supports_system_backdrop()
        || !platform::system_transparency_enabled()
    {
        return BackdropStyle::Solid;
    }
    requested
}

fn apply_panel_frame(window: &Window, mode: Mode, dark: bool, backdrop: BackdropStyle) {
    let background = match backdrop {
        BackdropStyle::Solid => WindowBackgroundAppearance::Opaque,
        BackdropStyle::Mica => WindowBackgroundAppearance::MicaBackdrop,
        BackdropStyle::Acrylic => WindowBackgroundAppearance::Blurred,
    };
    window.set_background_appearance(background);
    platform::apply_dwm_panel_frame(platform::main_window(), mode != Mode::Snip, dark, backdrop);
}

pub fn run(settings: Settings, settings_existed: bool, startup: crate::updater::Startup) {
    application().run(move |cx| {
        gpui_kit::init(cx);
        let (wake, rx) = Wake::channel();
        let model = cx.new(|_| GlosynApp::new(wake, settings, settings_existed));
        let integrations = model.read(cx).startup_integrations();
        drive_with_ready(model, rx, cx, move || startup.ready(integrations));
    });
}

pub fn run_ui_host(
    settings: Settings,
    settings_existed: bool,
    pipe_name: &str,
    hidden: bool,
) -> Result<(), String> {
    let connection = Arc::new(crate::ipc::connect(pipe_name)?);
    let local_session = connection.initial_local_session()?;
    let driver = (!hidden).then(platform::warm_graphics_driver);
    application().run(move |cx| {
        gpui_kit::init(cx);
        let (wake, rx) = Wake::channel();
        let model = cx.new(|_| {
            GlosynApp::new_ui_host(
                wake,
                settings,
                settings_existed,
                connection.clone(),
                hidden,
                local_session,
            )
        });
        drive_with_ready(model, rx, cx, move || {
            drop(driver);
            connection.send_ui(crate::ipc::UiToResident::Ready)
        });
    });
    Ok(())
}

#[cfg(test)]
fn drive(model: Entity<GlosynApp>, rx: async_channel::Receiver<()>, cx: &App) {
    drive_with_ready(model, rx, cx, || Ok(()));
}

fn drive_with_ready(
    model: Entity<GlosynApp>,
    rx: async_channel::Receiver<()>,
    cx: &App,
    ready: impl FnOnce() -> Result<(), String> + 'static,
) {
    model.read(cx).install_badge_click_handler();
    let requested_panel = model.read(cx).mode != Mode::Hidden;
    let mut ready = Some(move || {
        if requested_panel && platform::main_window() == 0 {
            return Err("未创建请求的首个窗口，无法确认启动。".into());
        }
        ready()
    });
    let is_ui_host = model.read(cx).is_ui_host();
    let initial_hidden = is_ui_host && !requested_panel;
    cx.spawn(async move |cx| {
            let mut active: Option<(Mode, AnyWindowHandle)> = None;
            let mut revision = None;
            let mut theme = None;
            let mut hidden_since = initial_hidden.then(Instant::now);
            let mut idle_since = hidden_since;
            let mut overlay_image: Option<Arc<RenderImage>> = None;
            let mut idle_exit = false;
            loop {
                let panel_blocker = active.and_then(|(_, handle)| {
                    handle.update(cx, |_, window, cx| {
                        if window.has_active_dialog(cx) {
                            return Some("请先完成或取消当前对话框。");
                        }
                        let root = window.root::<gpui_kit::base::Root>().flatten()?;
                        let panel = root.read(cx).view().clone().downcast::<Panel>().ok()?;
                        if panel.read(cx).editing_term() {
                            return Some("请先保存或取消当前术语。");
                        }
                        panel.read(cx).has_bilingual_work(cx).then_some("双语调整只保留在当前视图，请先复制需要的内容并关闭双语对照。")
                    }).ok().flatten()
                });
                let (mode, serial, quit, deadline, appearance) = model.update(cx, |m, c| {
                    m.panel_blocker = panel_blocker;
                    #[cfg(test)]
                    let dirty = m.drain_events_with_dirty();
                    #[cfg(not(test))]
                    let dirty = m.drain_events();
                    let appearance = (
                        m.dark,
                        m.active_ui_scale(),
                        panel_backdrop(m.mode, m.settings.backdrop_style),
                    );
                    let changed_since_last_iteration =
                        revision.is_some_and(|previous| previous != m.window_revision)
                            || theme != Some(appearance);
                    let leaving_snip = m.mode != Mode::Snip
                        && active.is_some_and(|(previous, _)| previous == Mode::Snip);
                    if leaving_snip || !matches!(m.mode, Mode::Hidden | Mode::Badge)
                        && (dirty.ui
                            || dirty.geometry
                            || dirty.theme
                            || changed_since_last_iteration)
                    {
                        c.notify();
                    }
                    (
                        m.mode,
                        m.window_revision,
                        m.quitting,
                        m.next_deadline(),
                        appearance,
                    )
                });
                let (has_pins, pending, preview) = model.read_with(cx, |m, _| {
                    (!m.snip.pins.is_empty(), m.unfinished_work().is_some() || m.update_state.blocks_work(), m.snip_overlay_image().cloned())
                });
                if (preview != overlay_image || quit) && let Some(old) = overlay_image.take() {
                    cx.update(|cx| cx.drop_image(old, None));
                }
                overlay_image = preview;
                let now = Instant::now();
                let idle_deadline = host_idle_deadline(
                    &mut idle_since, is_ui_host && mode == Mode::Hidden, pending, now, warm_window_grace()
                );
                if !quit && idle_deadline.is_some_and(|due| now >= due) {
                    idle_exit = true;
                    model.update(cx, |m, _| m.quitting = true);
                    continue;
                }
                if quit {
                    if !model.update(cx, |m, _| m.finish_history_on_exit()) { continue; }
                    cx.update(|cx| crate::ui::pin_image::close_all(&model, cx));
                    if let Some((_, handle)) = active.take() {
                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                        platform::set_main_window(0);
                    }
                    model.update(cx, |m, _| m.notify_ui_host_exit(idle_exit));
                    cx.update(|cx| cx.quit());
                    break;
                }
                if matches!(
                    mode,
                    Mode::Hidden
                        | Mode::Badge
                        | Mode::Settings
                        | Mode::Bubble
                        | Mode::Minimal
                        | Mode::WhatsNew
                ) && hidden_since.is_some_and(|since| {
                    warm_window_expired(since, Instant::now(), warm_window_grace())
                })
                {
                    if let Some((_, handle)) = active.take() {
                        let _ = handle.update(cx, |_, win, _| win.remove_window());
                    }
                    platform::set_main_window(0);
                    hidden_since = None;
                    if !has_pins && cx.update(|cx| cx.graphical_environment().is_some()) {
                        let switch = cx.update(|cx| cx.request_windowing(WindowingRequest::Headless));
                        if let Err(error) = switch.await {
                            platform::show_error(&format!("无法释放图形设备：{error}"));
                        }
                        platform::trim_working_set();
                    }
                }
                if mode != Mode::Badge {
                    platform::hide_native_badge();
                }
                if active.is_some_and(|(old, _)| old != mode)
                    && let Some((old, handle)) = active.take() {
                    let regular = |mode| {
                        matches!(
                            mode,
                            Mode::Settings | Mode::Bubble | Mode::Minimal | Mode::WhatsNew
                        )
                    };
                    if mode == Mode::Badge && old == Mode::Hidden && hidden_since.is_some() {
                        active = Some((Mode::Hidden, handle));
                    } else if mode == Mode::Hidden && regular(old) {
                        platform::hide_window(platform::main_window());
                        active = Some((Mode::Hidden, handle));
                        hidden_since = Some(Instant::now());
                        revision = None;
                    } else {
                        let can_reuse = regular(mode) && (regular(old) || old == Mode::Hidden);
                        if can_reuse && handle.update(cx, |_, w, cx| {
                            if let Ok(handle) = w.window_handle()
                                && let RawWindowHandle::Win32(win) = handle.as_raw()
                            {
                                platform::set_main_window(win.hwnd.get());
                            }
                            if w.is_window_active() { model.update(cx, |m, _| m.activation_changed(true)); }
                            w.replace_root(cx, |w, cx| {
                                let panel = cx.new(|cx| Panel::new(model.clone(), w, cx));
                                gpui_kit::base::Root::new(panel, w, cx)
                            });
                        }).is_ok() {
                            active = Some((mode, handle));
                            hidden_since = None;
                        } else {
                            let _ = handle.update(cx, |_, win, _| win.remove_window());
                            platform::set_main_window(0);
                            hidden_since = None;
                        }
                    }
                }
                if mode == Mode::Badge {
                    let warm_hidden = active
                        .as_ref()
                        .is_some_and(|(active_mode, _)| *active_mode == Mode::Hidden && hidden_since.is_some());
                    if !warm_hidden {
                        if let Some((_, handle)) = active.take() {
                            let _ = handle.update(cx, |_, win, _| win.remove_window());
                            platform::set_main_window(0);
                        }
                        hidden_since = None;
                    }
                    if !has_pins && !warm_hidden && cx.update(|cx| cx.graphical_environment().is_some()) {
                        let switch = cx.update(|cx| cx.request_windowing(WindowingRequest::Headless));
                        if let Err(error) = switch.await {
                            platform::show_error(&format!("无法释放图形设备：{error}"));
                        }
                        platform::trim_working_set();
                    }
                    let frame = model.read_with(cx, |m, _| m.badge.as_ref().map(|badge| badge.frame.clone()));
                    if let Some(frame) = frame && let Err(error) = platform::show_native_badge(&frame) {
                        platform::show_error(&error);
                        model.update(cx, |m, _| m.request_hide());
                    }
                } else if mode == Mode::Hidden {
                    model.update(cx, |m, _| {
                        if std::mem::take(&mut m.restore_focus) { platform::focus_window(m.previous_foreground); }
                    });
                    let expired = hidden_since
                        .is_some_and(|since| warm_window_expired(since, Instant::now(), warm_window_grace()));
                    if expired {
                        if let Some((_, handle)) = active.take() {
                            let _ = handle.update(cx, |_, win, _| win.remove_window());
                        }
                        platform::set_main_window(0);
                        hidden_since = None;
                    }
                    if !has_pins && active.is_none() && cx.update(|cx| cx.graphical_environment().is_some()) {
                        let switch = cx.update(|cx| cx.request_windowing(WindowingRequest::Headless));
                        if let Err(error) = switch.await { platform::show_error(&format!("无法释放图形设备：{error}")); }
                        platform::trim_working_set();
                    }
                    model.update(cx, |m, _| m.capture_after_hide());
                } else {
                    if active.is_none() && cx.update(|cx| cx.graphical_environment().is_none()) {
                        let switch = cx.update(|cx| cx.request_windowing(WindowingRequest::Windowed(GraphicalEnvironment::detect())));
                        if let Err(error) = switch.await {
                            platform::show_error(&format!("无法初始化图形设备：{error}"));
                            model.update(cx, |m, _| m.request_hide());
                            continue;
                        }
                    }
                    if theme != Some(appearance) {
                        let (dark, scale, backdrop_style) = appearance;
                        cx.update(|cx| crate::ui::style::install(dark, scale, backdrop_style, cx));
                        if let Some((_, handle)) = active {
                            let _ = handle.update(cx, |_, window, _| {
                                apply_panel_frame(window, mode, dark, backdrop_style);
                                window.refresh();
                            });
                        }
                        theme = Some(appearance);
                    }
                    if active.is_none() {
                        match cx.update(|cx| open_panel(&model, cx)) {
                            Ok(window) => active = Some((mode, window)),
                            Err(error) => {
                                platform::show_error(&format!("无法打开窗口：{error}"));
                                model.update(cx, |m, _| m.request_hide());
                                continue;
                            }
                        }
                    } else if revision != Some(serial) {
                        cx.update(|cx| place_window(&model, cx));
                    }
                }
                if let Some(ready) = ready.take() && let Err(error) = ready() {
                    crate::diagnostics::warn(
                        crate::diagnostics::Category::System,
                        "startup_handshake_failed",
                        serde_json::json!({ "reason": error }),
                    );
                    cx.update(|cx| cx.quit());
                    break;
                }
                revision = Some(serial);
                let warm_deadline = hidden_since.map(|since| since + warm_window_grace());
                let due = deadline.into_iter().chain(warm_deadline).chain(idle_deadline).min();
                if let Some(due) = due {
                    let timer = cx.background_executor().timer(due.saturating_duration_since(Instant::now()));
                    futures_util::select_biased! { signal = rx.recv().fuse() => if signal.is_err() { break }, _ = timer.fuse() => {} }
                } else if rx.recv().await.is_err() { break; }
            }
        }).detach();
}

fn dimensions(m: &GlosynApp) -> (f32, f32) {
    if let Some(image) = m.snip_overlay_image() {
        let (left, top) = m.snip_origin();
        if let Some(monitor) = screen::monitor_at_point(left, top) {
            let size = image.size(0);
            let width = size.width.0 as f32 / monitor.scale;
            let height = size.height.0 as f32 / monitor.scale;
            let work_width = monitor.logical_work_width();
            let work_height = monitor.logical_work_height();
            let factor = (work_width / width)
                .min((work_height - 40.) / height)
                .min(1.);
            return (
                (width * factor).max(336.).min(work_width),
                height * factor + 40.,
            );
        }
    }
    let scale = m.active_ui_scale();
    match m.mode {
        Mode::Settings => {
            let work = screen::monitor_at_cursor();
            let w = work.as_ref().map_or(800., |s| s.logical_work_width() - 24.);
            let h = work
                .as_ref()
                .map_or(640., |s| s.logical_work_height() - 24.);
            ((780. * scale).min(w), (620. * scale).min(h))
        }
        Mode::WhatsNew => {
            let work = screen::monitor_at_cursor();
            let w = work.as_ref().map_or(540., |s| s.logical_work_width() - 24.);
            let h = work
                .as_ref()
                .map_or(500., |s| s.logical_work_height() - 24.);
            ((540. * scale).min(w), (500. * scale).min(h))
        }
        Mode::Snip => m
            .snip
            .screenshot
            .as_ref()
            .map(|s| (s.monitor.logical_width(), s.monitor.logical_height()))
            .unwrap_or((1., 1.)),
        Mode::Badge => m.badge.as_ref().map_or((1., 1.), |badge| {
            (
                badge.frame.width as f32 / badge.scale,
                badge.frame.height as f32 / badge.scale,
            )
        }),
        Mode::Minimal => (
            m.minimal_width(),
            m.minimal_height.clamp(92., m.max_minimal_height()),
        ),
        Mode::Bubble => (
            m.bubble_width(),
            m.bubble_height.clamp(108., m.max_bubble_height()),
        ),
        Mode::Hidden => unreachable!(),
    }
}

fn apply_fit_height(hwnd: isize, measured_width: i32, height: i32) {
    let Some((left, top, right, bottom)) = platform::window_rect(hwnd) else {
        return;
    };
    let width = right - left;
    // A drag or a new viewport can overtake this deferred measurement.
    if (width - measured_width).abs() > 1 || (bottom - top - height).abs() <= 2 {
        return;
    }
    let Some(mon) = screen::monitor_at_point((left + right) / 2, (top + bottom) / 2) else {
        return;
    };
    let top = top.clamp(
        mon.work_y,
        (mon.work_y + mon.work_height as i32 - height).max(mon.work_y),
    );
    platform::place_window(hwnd, left, top, width, height);
}

pub(crate) fn fit_translation_height(
    model: &Entity<GlosynApp>,
    revision: u64,
    height: f32,
    window: &mut Window,
    cx: &mut App,
) {
    if model.read(cx).bubble_resizing || model.read(cx).snip_overlay_image().is_some() {
        return;
    }
    let hwnd = platform::main_window();
    let Ok(handle) = window.window_handle() else {
        return;
    };
    if !matches!(handle.as_raw(), RawWindowHandle::Win32(win) if win.hwnd.get() == hwnd) {
        return;
    }
    let scale = window.scale_factor();
    let measured_width = (f32::from(window.viewport_size().width) * scale).round() as i32;
    let height = (height * scale).round() as i32;
    let Some((_, top, _, bottom)) = platform::window_rect(hwnd) else {
        return;
    };
    if (bottom - top - height).abs() <= 2 {
        return;
    }
    let streaming = model
        .read(cx)
        .bubble
        .cards
        .iter()
        .any(|card| card.streaming);
    let fit_state = FIT_RESIZE_STATE.get_or_init(|| Mutex::new(FitResizeState::default()));
    if let Ok(mut state) = fit_state.lock() {
        let now = Instant::now();
        if streaming
            && let Some((previous_hwnd, at)) = state.last
            && previous_hwnd == hwnd
            && now.saturating_duration_since(at) < STREAMING_RESIZE_INTERVAL
        {
            let wait = STREAMING_RESIZE_INTERVAL.saturating_sub(now.saturating_duration_since(at));
            state.pending = Some((hwnd, revision, measured_width, height));
            if !state.scheduled {
                state.scheduled = true;
                let model = model.clone();
                cx.spawn(async move |cx| {
                    cx.background_executor().timer(wait).await;
                    let next = FIT_RESIZE_STATE
                        .get_or_init(|| Mutex::new(FitResizeState::default()))
                        .lock()
                        .ok()
                        .and_then(|mut s| {
                            s.scheduled = false;
                            let item = s.pending.take()?;
                            s.last = Some((item.0, Instant::now()));
                            Some(item)
                        });
                    let Some((hwnd, revision, measured_width, height)) = next else {
                        return;
                    };
                    if platform::main_window() != hwnd
                        || model.read_with(cx, |m, _| {
                            m.window_revision != revision || m.bubble_resizing
                        })
                    {
                        return;
                    }
                    apply_fit_height(hwnd, measured_width, height);
                })
                .detach();
            }
            return;
        }
        state.pending = None;
        state.last = Some((hwnd, now));
    }
    update_native_window(model, revision, hwnd, cx, move || {
        apply_fit_height(hwnd, measured_width, height);
    });
}

// SetWindowPos synchronously dispatches WM_SIZE. GPUI needs the window borrow
// back before that callback can update the layout and the swap chain together.
fn update_native_window(
    model: &Entity<GlosynApp>,
    revision: u64,
    hwnd: isize,
    cx: &App,
    update: impl FnOnce() + 'static,
) {
    let model = model.clone();
    cx.spawn(async move |cx| {
        if platform::main_window() != hwnd
            || model.read_with(cx, |m, _| m.window_revision != revision)
        {
            return;
        }
        update();
    })
    .detach();
}

fn place_window(model: &Entity<GlosynApp>, cx: &App) {
    let m = model.read(cx);
    let (w, h) = dimensions(m);
    let pos = match m.mode {
        Mode::Bubble | Mode::Minimal if m.snip_overlay_image().is_some() => Some(m.snip_origin()),
        Mode::Snip => m
            .snip
            .screenshot
            .as_ref()
            .map(|s| (s.monitor.x, s.monitor.y)),
        Mode::Settings | Mode::WhatsNew => screen::monitor_at_cursor().map(|s| {
            (
                s.work_x + ((s.work_width as f32 - w * s.scale) / 2.) as i32,
                s.work_y + ((s.work_height as f32 - h * s.scale) / 2.) as i32,
            )
        }),
        Mode::Badge => m.window_position,
        _ => m.window_position.or_else(|| position_bubble(w, h)),
    };
    if let Some((mut x, mut y)) = pos {
        let Some(probe) = screen::monitor_at_point(x, y) else {
            return;
        };
        let mut width = (w * probe.scale).round() as i32;
        let mut height = (h * probe.scale).round() as i32;
        let mon = if let Some(image) = m.snip_overlay_image() {
            x -= (width - image.size(0).width.0).max(0) / 2;
            probe
        } else {
            screen::monitor_at_point(x + width / 2, y + height / 2).unwrap_or(probe)
        };
        width = (w * mon.scale).round() as i32;
        height = (h * mon.scale).round() as i32;
        if matches!(
            m.mode,
            Mode::Bubble | Mode::Minimal | Mode::Settings | Mode::WhatsNew
        ) {
            x = x.clamp(
                mon.work_x,
                (mon.work_x + mon.work_width as i32 - width).max(mon.work_x),
            );
            y = y.clamp(
                mon.work_y,
                (mon.work_y + mon.work_height as i32 - height).max(mon.work_y),
            );
        }
        let hwnd = platform::main_window();
        let mode = m.mode;
        let activate = mode != Mode::Badge && m.snip_overlay_image().is_none();
        let dark = m.dark;
        let backdrop = panel_backdrop(mode, m.settings.backdrop_style);
        update_native_window(model, m.window_revision, hwnd, cx, move || {
            platform::show_panel(hwnd, mode, x, y, width, height);
            platform::apply_dwm_panel_frame(hwnd, mode != Mode::Snip, dark, backdrop);
            // Moving onto a monitor with a different DPI can make GPUI apply the
            // scale a second time inside WM_DPICHANGED. Lock the physical bounds.
            if let Some((left, top, right, bottom)) = platform::window_rect(hwnd)
                && ((right - left - width).abs() > 1
                    || (bottom - top - height).abs() > 1
                    || left != x
                    || top != y)
            {
                platform::place_window(hwnd, x, y, width, height);
            }
            if activate {
                platform::focus_window(hwnd);
            }
        });
    }
}

pub(crate) fn resize_bubble_window(
    model: &Entity<GlosynApp>,
    revision: u64,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    cx: &App,
) {
    let hwnd = platform::main_window();
    update_native_window(model, revision, hwnd, cx, move || {
        platform::place_window(hwnd, x, y, width, height);
    });
}

pub(crate) fn open_panel(
    model: &Entity<GlosynApp>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    let m = model.read(cx);
    let (w, h) = dimensions(m);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::centered(None, size(px(w), px(h)), cx)),
        titlebar: None,
        kind: WindowKind::PopUp,
        focus: false,
        show: false,
        is_resizable: false,
        ..Default::default()
    };
    let state = model.clone();
    let (handle, _) = gpui_kit::open_window(options, cx, move |window, cx| {
        window.set_window_title("Glosyn");
        if let Ok(handle) = window.window_handle()
            && let RawWindowHandle::Win32(win) = handle.as_raw()
        {
            platform::set_main_window(win.hwnd.get());
        }
        let m = state.read(cx);
        apply_panel_frame(
            window,
            m.mode,
            m.dark,
            panel_backdrop(m.mode, m.settings.backdrop_style),
        );
        let close_model = state.clone();
        window.on_window_should_close(cx, move |_, cx| {
            close_model.update(cx, |m, _| {
                m.close_panel();
                m.request_ui_refresh();
            });
            false
        });
        cx.new(|cx| Panel::new(state, window, cx))
    })
    .map_err(|e| e.to_string())?;
    place_window(model, cx);
    Ok(handle)
}

#[cfg(test)]
mod pin_tests {
    use super::{Duration, Instant, host_idle_deadline};

    #[test]
    fn last_pin_restarts_a_full_hidden_host_grace_period() {
        let grace = Duration::from_secs(60);
        let start = Instant::now();
        let mut since = Some(start);
        let later = start + grace * 3;
        assert_eq!(
            host_idle_deadline(&mut since, true, true, later, grace),
            None
        );
        assert_eq!(since, None);
        let closed = later + grace;
        assert_eq!(
            host_idle_deadline(&mut since, true, false, closed, grace),
            Some(closed + grace)
        );
        assert_eq!(
            host_idle_deadline(&mut since, true, false, closed + grace, grace),
            Some(closed + grace)
        );
        assert_eq!(
            host_idle_deadline(&mut since, false, false, closed + grace, grace),
            None
        );
        assert_eq!(since, None);
    }
}
