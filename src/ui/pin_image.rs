use super::*;
use crate::platform::PinAction;
use gpui_kit::ObjectFit;
use raw_window_handle::RawWindowHandle;

const MAX_PINS: usize = 4;
const MAX_BYTES: usize = 128 * 1024 * 1024;

fn check_capacity(count: usize, bytes: usize, additional: usize) -> Result<(), String> {
    if count >= MAX_PINS {
        return Err(format!("最多同时保留 {MAX_PINS} 张贴图，请先关闭一张。"));
    }
    if additional == 0 || additional > MAX_BYTES.saturating_sub(bytes) {
        return Err("贴图总大小不能超过 128 MiB，请缩小选区或关闭其他贴图。".into());
    }
    Ok(())
}

fn pin_key(key: &str) -> Option<PinAction> {
    match key {
        "t" | "T" => Some(PinAction::Translate),
        "c" | "C" => Some(PinAction::Copy),
        "escape" => Some(PinAction::Close),
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct PinView {
    zoom: f32,
    opacity: f32,
    topmost: bool,
}

impl Default for PinView {
    fn default() -> Self {
        Self {
            zoom: 1.,
            opacity: 1.,
            topmost: true,
        }
    }
}

impl PinView {
    fn scroll(&mut self, lines: f32, control: bool) {
        if control {
            self.opacity = (self.opacity + lines * 0.05).clamp(0.15, 1.);
        } else {
            self.zoom = (self.zoom * 1.1_f32.powf(lines)).clamp(0.25, 4.);
        }
    }

    fn size(&self, original: (i32, i32)) -> (i32, i32) {
        let scaled = |value| ((value as f32 * self.zoom).round() as i32).max(1);
        (scaled(original.0), scaled(original.1))
    }
}

fn zoom_origin(
    bounds: (i32, i32, i32, i32),
    cursor: (i32, i32),
    new_size: (i32, i32),
) -> (i32, i32) {
    let offset = |low: i32, high: i32, pointer: i32, size: i32| {
        let ratio = (pointer - low) as f32 / (high - low).max(1) as f32;
        pointer - (size as f32 * ratio.clamp(0., 1.)).round() as i32
    };
    (
        offset(bounds.0, bounds.2, cursor.0, new_size.0),
        offset(bounds.1, bounds.3, cursor.1, new_size.1),
    )
}

enum PinFeedback {
    Details,
    Copied,
    Error(String, Option<PinAction>),
}

struct PinImage {
    model: Entity<GlosynApp>,
    local_only: bool,
    frame: Arc<RenderImage>,
    focus: FocusHandle,
    hwnd: isize,
    scale: f32,
    view: PinView,
    drag: Option<(i32, i32)>,
    feedback: Option<PinFeedback>,
    fade: Option<Task<()>>,
    closed: bool,
}

pub(super) fn open(
    model: &Entity<GlosynApp>,
    frame: Arc<RenderImage>,
    origin: (i32, i32),
    scale: f32,
    cx: &mut App,
) -> Result<(), String> {
    let bytes = frame.as_bytes(0).map_or(0, <[u8]>::len);
    let pins = &model.read(cx).snip.pins;
    check_capacity(pins.len(), pins.iter().map(|pin| pin.1).sum(), bytes)?;
    let dimensions = frame.size(0);
    let (width, height) = (dimensions.width.0, dimensions.height.0);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::centered(
            None,
            size(px(width as f32 / scale), px(height as f32 / scale)),
            cx,
        )),
        titlebar: None,
        kind: WindowKind::PopUp,
        focus: false,
        show: false,
        is_resizable: false,
        is_minimizable: false,
        ..Default::default()
    };
    let mut hwnd = 0;
    let handle = cx
        .open_window(options, |window, cx| {
            if let Ok(handle) = raw_window_handle::HasWindowHandle::window_handle(&*window)
                && let RawWindowHandle::Win32(raw) = handle.as_raw()
            {
                hwnd = raw.hwnd.get();
            }
            window.set_window_title("Glosyn 贴图");
            window.set_background_appearance(WindowBackgroundAppearance::Transparent);
            let owner = window.window_handle();
            cx.new(|cx: &mut Context<PinImage>| {
                let focus = cx.focus_handle();
                focus.focus(window, cx);
                cx.observe_window_activation(window, |pin, window, cx| {
                    if window.is_window_active() {
                        pin.show_details(cx);
                    } else {
                        pin.drag = None;
                    }
                })
                .detach();
                let weak = cx.weak_entity();
                window.on_window_should_close(cx, move |window, cx| {
                    let _ = weak.update(cx, |pin, cx| pin.release(window, cx));
                    true
                });
                cx.on_release(move |pin, cx| {
                    if !pin.closed {
                        cx.drop_image(pin.frame.clone(), None);
                        pin.unregister(owner, cx);
                    }
                })
                .detach();
                PinImage {
                    local_only: model.read(cx).local_only(),
                    model: model.clone(),
                    frame,
                    focus,
                    hwnd,
                    scale,
                    view: PinView::default(),
                    drag: None,
                    feedback: None,
                    fade: None,
                    closed: false,
                }
            })
        })
        .map_err(|error| format!("无法创建贴图：{error}"))?;
    if hwnd == 0 {
        let _ = handle.update(cx, PinImage::close);
        return Err("无法获取贴图窗口。".into());
    }
    model.update(cx, |app, _| {
        app.snip.pins.push((handle.into(), bytes));
        app.wake.send();
    });
    cx.spawn(async move |cx| {
        if handle.update(cx, |pin, _, _| !pin.closed).unwrap_or(false) {
            platform::show_panel(hwnd, Mode::Snip, origin.0, origin.1, width, height);
            platform::place_window(hwnd, origin.0, origin.1, width, height);
        }
    })
    .detach();
    Ok(())
}

pub(crate) fn close_all(model: &Entity<GlosynApp>, cx: &mut App) {
    let pins = model.update(cx, |app, _| std::mem::take(&mut app.snip.pins));
    for (handle, _) in pins {
        if let Some(pin) = handle.downcast::<PinImage>() {
            let _ = pin.update(cx, PinImage::close);
        }
    }
}

impl PinImage {
    fn show_details(&mut self, cx: &mut Context<Self>) {
        if matches!(self.feedback, None | Some(PinFeedback::Details)) {
            self.show_feedback(PinFeedback::Details, cx);
        }
    }

    fn show_feedback(&mut self, feedback: PinFeedback, cx: &mut Context<Self>) {
        self.fade = None;
        if !matches!(feedback, PinFeedback::Error(..)) {
            self.fade = Some(cx.spawn(async move |pin, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(1200))
                    .await;
                let _ = pin.update(cx, |pin, cx| {
                    pin.feedback = None;
                    cx.notify();
                });
            }));
        }
        self.feedback = Some(feedback);
        cx.notify();
    }

    fn unregister(&self, owner: AnyWindowHandle, cx: &mut App) {
        self.model.update(cx, |model, _| {
            model.snip.pins.retain(|(handle, _)| *handle != owner);
            model.wake.send();
        });
    }

    fn release(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !std::mem::replace(&mut self.closed, true) {
            let _ = window.drop_image(self.frame.clone());
            self.unregister(window.window_handle(), cx);
        }
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.release(window, cx);
        window.remove_window();
    }

    fn apply(&mut self, action: PinAction, window: &mut Window, cx: &mut Context<Self>) {
        if self.closed {
            return;
        }
        let result = match action {
            PinAction::Close => return self.close(window, cx),
            PinAction::ToggleTopmost => {
                let next = !self.view.topmost;
                platform::set_pin_topmost(self.hwnd, next).map(|()| self.view.topmost = next)
            }
            PinAction::Copy => self
                .model
                .read(cx)
                .snip_copy_allowed()
                .and_then(|()| platform::copy_snip_image(self.hwnd, &self.frame, self.scale)),
            PinAction::Translate if self.local_only && !self.model.read(cx).local_only() => {
                Err("此贴图来自仅本机截图。请先在托盘开启「本次仅本机」。".into())
            }
            PinAction::Translate => platform::window_rect(self.hwnd)
                .ok_or_else(|| "无法确定贴图位置。".to_owned())
                .and_then(|bounds| {
                    self.model.update(cx, |model, _| {
                        model.recognize_pin(self.frame.clone(), bounds)
                    })
                }),
        };
        match result {
            Err(error) => self.show_feedback(PinFeedback::Error(error, Some(action)), cx),
            Ok(()) if action == PinAction::Copy => self.show_feedback(PinFeedback::Copied, cx),
            Ok(()) => self.show_feedback(PinFeedback::Details, cx),
        }
    }

    fn menu(&mut self, _: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.drag = None;
        let owner = window.window_handle();
        let hwnd = self.hwnd;
        let topmost = self.view.topmost;
        cx.spawn(async move |pin, cx| {
            if pin.upgrade().is_none() {
                return;
            }
            let selected = platform::show_pin_menu(hwnd, topmost);
            if let Some(handle) = owner.downcast::<PinImage>() {
                let _ = handle.update(cx, |pin, window, cx| match selected {
                    Ok(Some(action)) => pin.apply(action, window, cx),
                    Ok(None) => {}
                    Err(error) => {
                        pin.show_feedback(PinFeedback::Error(error, None), cx);
                    }
                });
            }
        })
        .detach();
    }

    fn place(&self, origin: (i32, i32), size: (i32, i32), cx: &Context<Self>) {
        let hwnd = self.hwnd;
        cx.spawn(async move |pin, _| {
            if pin.upgrade().is_some() {
                platform::place_window(hwnd, origin.0, origin.1, size.0, size.1);
                if let Some((left, top, right, bottom)) = platform::window_rect(hwnd)
                    && (right - left, bottom - top) != size
                {
                    platform::place_window(hwnd, origin.0, origin.1, size.0, size.1);
                }
            }
        })
        .detach();
    }

    fn scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let lines = match event.delta {
            ScrollDelta::Lines(delta) => delta.y,
            ScrollDelta::Pixels(delta) => f32::from(delta.y) / 40.,
        };
        let previous = self.view;
        self.view.scroll(lines, event.modifiers.control);
        if self.view.zoom != previous.zoom
            && let Some(bounds) = platform::window_rect(self.hwnd)
            && let Some(cursor) = screen::cursor_position()
        {
            let original = self.frame.size(0);
            let size = self.view.size((original.width.0, original.height.0));
            self.place(zoom_origin(bounds, cursor, size), size, cx);
        }
        self.show_details(cx);
        cx.stop_propagation();
        cx.notify();
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        if event.click_count >= 2 {
            self.close(window, cx);
        } else if let (Some((left, top, _, _)), Some(cursor)) =
            (platform::window_rect(self.hwnd), screen::cursor_position())
        {
            self.drag = Some((cursor.0 - left, cursor.1 - top));
            cx.notify();
        }
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !event.dragging() {
            self.drag = None;
        } else if let (Some(offset), Some(cursor)) = (self.drag, screen::cursor_position()) {
            let original = self.frame.size(0);
            let size = self.view.size((original.width.0, original.height.0));
            self.place((cursor.0 - offset.0, cursor.1 - offset.1), size, cx);
        }
    }
}

impl Render for PinImage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("pin-image")
            .size_full()
            .relative()
            .overflow_hidden()
            .track_focus(&self.focus)
            .on_hover(cx.listener(|pin, hovered, _, cx| {
                if *hovered {
                    pin.show_details(cx);
                }
            }))
            .cursor(CursorStyle::OpenHand)
            .on_key_down(cx.listener(|pin, event: &KeyDownEvent, window, cx| {
                let key = &event.keystroke;
                if !event.is_held
                    && key.modifiers == Modifiers::default()
                    && let Some(action) = pin_key(&key.key)
                {
                    window.prevent_default();
                    cx.stop_propagation();
                    pin.apply(action, window, cx);
                }
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::menu))
            .on_scroll(cx.listener(Self::scroll))
            .child(
                img(self.frame.clone())
                    .size_full()
                    .object_fit(ObjectFit::Fill)
                    .opacity(self.view.opacity),
            )
            .when_some(self.feedback.as_ref(), |surface, feedback| {
                let badge = row()
                    .absolute()
                    .left_0()
                    .top_0()
                    .max_w_full()
                    .p_1()
                    .text_xs()
                    .bg(cx.theme().popover)
                    .text_color(cx.theme().foreground);
                let badge = match feedback {
                    PinFeedback::Details => badge
                        .child(format!("{:.0}%", self.view.zoom * 100.))
                        .child(if self.view.topmost {
                            "已置顶"
                        } else {
                            "未置顶"
                        })
                        .when(self.view.opacity < 1., |badge| {
                            badge.child(format!("不透明度 {:.0}%", self.view.opacity * 100.))
                        }),
                    PinFeedback::Copied => badge.child(copy_check(cx)).child("已复制"),
                    PinFeedback::Error(message, action) => badge
                        .when_some(*action, |badge, action| {
                            badge.child(
                                command(
                                    "retry-pin",
                                    if action == PinAction::Copy {
                                        "重试复制"
                                    } else {
                                        "重试"
                                    },
                                )
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(
                                    move |pin, _, window, cx| pin.apply(action, window, cx),
                                )),
                            )
                        })
                        .child(
                            div()
                                .min_w_0()
                                .text_color(cx.theme().danger)
                                .child(message.clone()),
                        ),
                };
                surface.child(badge)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_BYTES, MAX_PINS, PinAction, PinView, check_capacity, pin_key, zoom_origin};

    #[test]
    fn pin_limit_refuses_extra_windows_or_memory_without_replacing_existing_pins() {
        assert!(check_capacity(MAX_PINS - 1, MAX_BYTES - 4, 4).is_ok());
        assert!(check_capacity(MAX_PINS, 32, 4).is_err());
        assert!(check_capacity(1, MAX_BYTES - 3, 4).is_err());
        assert!(check_capacity(0, 0, 0).is_err());
    }

    #[test]
    fn wheel_is_continuous_and_control_changes_only_opacity() {
        let mut view = PinView::default();
        view.scroll(0.25, false);
        assert!(view.zoom > 1. && view.zoom < 1.1);
        view.scroll(200., false);
        assert_eq!(view.zoom, 4.);
        view.scroll(-200., true);
        assert_eq!((view.zoom, view.opacity), (4., 0.15));
        view.scroll(-200., false);
        view.scroll(200., true);
        assert_eq!((view.zoom, view.opacity), (0.25, 1.));
        assert_eq!(view.size((200, 1)), (50, 1));
        assert_eq!(
            zoom_origin((-500, 10, -100, 210), (-400, 110), (800, 400)),
            (-600, -90)
        );
    }

    #[test]
    fn pin_commands_do_not_map_unknown_keys_to_ocr() {
        assert_eq!(pin_key("T"), Some(PinAction::Translate));
        assert_eq!(pin_key("c"), Some(PinAction::Copy));
        assert_eq!(pin_key("escape"), Some(PinAction::Close));
        assert_eq!(pin_key("enter"), None);
    }
}
