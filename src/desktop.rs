use std::time::Instant;

use futures_util::FutureExt;
use gpui_kit::*;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

#[cfg(test)]
mod tests;

use crate::{
    app::{GlosynApp, Mode, position_bubble},
    config::Settings,
    platform, screen,
    ui::Panel,
};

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

pub fn run(settings: Settings, settings_existed: bool) {
    application().run(move |cx| {
        gpui_kit::init(cx);
        let (wake, rx) = Wake::channel();
        let model = cx.new(|_| GlosynApp::new(wake, settings, settings_existed));
        crate::updater::cleanup_old_binary();
        drive(model, rx, cx);
    });
}

fn drive(model: Entity<GlosynApp>, rx: async_channel::Receiver<()>, cx: &App) {
    cx.spawn(async move |cx| {
            let mut active: Option<(Mode, AnyWindowHandle)> = None;
            let mut revision = None;
            let mut theme = None;
            loop {
                let (mode, serial, quit, deadline, appearance) = model.update(cx, |m, c| {
                    m.drain_events();
                    c.notify();
                    (m.mode, m.window_revision, m.quitting, m.next_deadline(), (m.dark, m.active_ui_scale()))
                });
                if quit {
                    if !model.update(cx, |m, _| m.finish_history_on_exit()) { continue; }
                    cx.update(|cx| cx.quit());
                    break;
                }
                if active.is_some_and(|(old, _)| old != mode)
                    && let Some((old, handle)) = active.take() {
                    let regular = |mode| {
                        matches!(
                            mode,
                            Mode::Settings | Mode::Bubble | Mode::Minimal | Mode::WhatsNew
                        )
                    };
                    let can_reuse = regular(mode) && regular(old);
                    if can_reuse && handle.update(cx, |_, w, cx| {
                        if w.is_window_active() { model.update(cx, |m, _| m.activation_changed(true)); }
                        w.replace_root(cx, |w, cx| {
                            let panel = cx.new(|cx| Panel::new(model.clone(), w, cx));
                            gpui_kit::base::Root::new(panel, w, cx)
                        });
                    }).is_ok() {
                        active = Some((mode, handle));
                    } else {
                        let _ = handle.update(cx, |_, win, _| win.remove_window());
                        platform::set_main_window(0);
                    }
                }
                if mode == Mode::Hidden {
                    model.update(cx, |m, _| {
                        if std::mem::take(&mut m.restore_focus) { platform::focus_window(m.previous_foreground); }
                    });
                    if cx.update(|cx| cx.graphical_environment().is_some()) {
                        let switch = cx.update(|cx| cx.request_windowing(WindowingRequest::Headless));
                        if let Err(error) = switch.await { platform::show_error(&format!("无法释放图形设备：{error}")); }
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
                        let (dark, scale) = appearance;
                        cx.update(|cx| crate::ui::style::install(dark, scale, cx));
                        if active.is_some() {
                            platform::apply_dwm_panel_frame(platform::main_window(), mode != Mode::Snip, dark);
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
                revision = Some(serial);
                if let Some(due) = deadline {
                    let timer = cx.background_executor().timer(due.saturating_duration_since(Instant::now()));
                    futures_util::select_biased! { signal = rx.recv().fuse() => if signal.is_err() { break }, _ = timer.fuse() => {} }
                } else if rx.recv().await.is_err() { break; }
            }
        }).detach();
}

fn dimensions(m: &GlosynApp) -> (f32, f32) {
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
        Mode::Badge => (m.badge_size(), m.badge_size()),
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

pub(crate) fn fit_translation_height(
    model: &Entity<GlosynApp>,
    revision: u64,
    height: f32,
    window: &mut Window,
    cx: &mut App,
) {
    if model.read(cx).bubble_resizing {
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
    update_native_window(model, revision, hwnd, cx, move || {
        let Some((left, top, right, bottom)) = platform::window_rect(hwnd) else {
            return;
        };
        let width = right - left;
        // A drag or a new viewport can overtake this deferred measurement.
        if (width - measured_width).abs() > 1 || (bottom - top - height).abs() <= 1 {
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
        Mode::Badge => Some((m.badge.badge_phys_rect.0, m.badge.badge_phys_rect.1)),
        _ => m.window_position.or_else(|| position_bubble(w, h)),
    };
    if let Some((mut x, mut y)) = pos {
        let Some(probe) = screen::monitor_at_point(x, y) else {
            return;
        };
        let mut width = (w * probe.scale).round() as i32;
        let mut height = (h * probe.scale).round() as i32;
        let mon = screen::monitor_at_point(x + width / 2, y + height / 2).unwrap_or(probe);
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
        update_native_window(model, m.window_revision, hwnd, cx, move || {
            platform::show_panel(hwnd, mode, x, y, width, height);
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
            if mode != Mode::Badge {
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
        let hwnd = platform::main_window();
        let m = state.read(cx);
        platform::apply_dwm_panel_frame(hwnd, m.mode != Mode::Snip, m.dark);
        let close_model = state.clone();
        window.on_window_should_close(cx, move |_, cx| {
            close_model.update(cx, |m, _| {
                m.close_panel();
                m.wake.send();
            });
            false
        });
        cx.new(|cx| Panel::new(state, window, cx))
    })
    .map_err(|e| e.to_string())?;
    place_window(model, cx);
    Ok(handle)
}
