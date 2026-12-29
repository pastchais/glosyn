use super::*;
use gpui_kit::ObjectFit;

pub(super) type MagnifierCache = Option<([u32; 4], Arc<RenderImage>)>;

pub(super) fn display_image(image: &image::RgbaImage) -> Arc<RenderImage> {
    let mut bgra = image.clone();
    for pixel in bgra.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Arc::new(RenderImage::new([image::Frame::new(bgra)]))
}

/// Move a full-screen screenshot directly into a BGRA `RenderImage` without
/// cloning the pixel buffer, halving peak 4K snip memory.
pub(super) fn take_display_image(image: &mut image::RgbaImage) -> Arc<RenderImage> {
    Arc::new(RenderImage::new([image::Frame::new(std::mem::take(image))]))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SnipAction {
    Recognize(bool),
    Pin,
    Copy,
}

pub(super) fn image_shortcut(key: &Keystroke) -> Option<SnipAction> {
    if key.modifiers != Modifiers::default() {
        return None;
    }
    match key.key.as_str() {
        "p" | "P" => Some(SnipAction::Pin),
        "c" | "C" => Some(SnipAction::Copy),
        _ => None,
    }
}

/// Convert both corners independently so reversed drags and fractional DPI cover the same pixels.
fn crop_bounds(
    a: Point<f32>,
    b: Point<f32>,
    viewport: (f32, f32),
    image: (u32, u32),
) -> Option<(u32, u32, u32, u32)> {
    let range = |a: f32, b: f32, logical: f32, physical: u32| {
        let scale = physical as f32 / logical.max(1.);
        let lo = (a.min(b) * scale).floor().clamp(0., physical as f32) as u32;
        let hi = (a.max(b) * scale).ceil().clamp(0., physical as f32) as u32;
        (lo, hi - lo)
    };
    let (x, w) = range(a.x, b.x, viewport.0, image.0);
    let (y, h) = range(a.y, b.y, viewport.1, image.1);
    (w > 2 && h > 2).then_some((x, y, w, h))
}

const MIN_SIDE: f32 = 6.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edge {
    Start,
    Middle,
    End,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Grip(Edge, Edge);

impl Grip {
    fn hit(start: Point<f32>, end: Point<f32>, pointer: Point<f32>) -> Option<Self> {
        fn axis(low: f32, high: f32, coord: f32) -> Option<Edge> {
            const RADIUS: f32 = 6.;
            if coord < low - RADIUS || coord > high + RADIUS {
                return None;
            }
            let margin = RADIUS.min((high - low) / 3.);
            Some(if coord <= low + margin {
                Edge::Start
            } else if coord >= high - margin {
                Edge::End
            } else {
                Edge::Middle
            })
        }
        Some(Self(
            axis(start.x, end.x, pointer.x)?,
            axis(start.y, end.y, pointer.y)?,
        ))
    }

    fn cursor(self, dragging: bool) -> CursorStyle {
        use Edge::*;
        match self {
            Self(Middle, Middle) if dragging => CursorStyle::ClosedHand,
            Self(Middle, Middle) => CursorStyle::OpenHand,
            Self(Middle, _) => CursorStyle::ResizeUpDown,
            Self(_, Middle) => CursorStyle::ResizeLeftRight,
            Self(Start, Start) | Self(End, End) => CursorStyle::ResizeUpLeftDownRight,
            _ => CursorStyle::ResizeUpRightDownLeft,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct SnipDrag {
    grip: Grip,
    origin: Point<f32>,
    start: Point<f32>,
    end: Point<f32>,
}

impl SnipDrag {
    fn bounds(self, pointer: Point<f32>, viewport: (f32, f32)) -> (Point<f32>, Point<f32>) {
        let moving = self.grip == Grip(Edge::Middle, Edge::Middle);
        let adjust = |edge: Edge, low: f32, high: f32, delta: f32, limit: f32| match edge {
            Edge::Middle if moving => {
                let offset = delta.clamp(-low, (limit - high).max(-low));
                (low + offset, high + offset)
            }
            Edge::Middle => (low, high),
            Edge::Start => ((low + delta).clamp(0., (high - MIN_SIDE).max(0.)), high),
            Edge::End => (
                low,
                (high + delta).clamp((low + MIN_SIDE).min(limit), limit),
            ),
        };
        let (left, right) = adjust(
            self.grip.0,
            self.start.x,
            self.end.x,
            pointer.x - self.origin.x,
            viewport.0,
        );
        let (top, bottom) = adjust(
            self.grip.1,
            self.start.y,
            self.end.y,
            pointer.y - self.origin.y,
            viewport.1,
        );
        (point(left, top), point(right, bottom))
    }
}

#[derive(Default)]
pub(super) enum SnipEdit {
    #[default]
    Selecting,
    Adjusting,
    Dragging(SnipDrag),
}

impl SnipEdit {
    pub(super) fn is_adjusting(&self) -> bool {
        !matches!(self, Self::Selecting)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Release {
    Clear,
    Adjust,
    Submit,
}

fn release_action(start: Point<f32>, end: Point<f32>, shift: bool, adjusting: bool) -> Release {
    if adjusting {
        Release::Adjust
    } else if (start.x - end.x).abs() <= MIN_SIDE || (start.y - end.y).abs() <= MIN_SIDE {
        Release::Clear
    } else if shift {
        Release::Adjust
    } else {
        Release::Submit
    }
}

fn release_hint(release: Release, text_only: bool, local_only: bool) -> &'static str {
    match release {
        Release::Clear => "继续框选",
        Release::Adjust => "松开微调",
        Release::Submit if text_only => "松开仅提字",
        Release::Submit if local_only => "松开查词",
        Release::Submit => "松开翻译",
    }
}

fn viewport_size(window: &Window) -> (f32, f32) {
    let viewport = window.viewport_size();
    (viewport.width.into(), viewport.height.into())
}

fn pointer_position(position: Point<Pixels>, viewport: (f32, f32)) -> Point<f32> {
    point(
        f32::from(position.x).clamp(0., viewport.0),
        f32::from(position.y).clamp(0., viewport.1),
    )
}

impl Panel {
    pub(super) fn reset_snip(&mut self, cx: &mut Context<Self>) {
        self.snip_edit = SnipEdit::Selecting;
        self.model.update(cx, |model, _| {
            model.snip.start = None;
            model.snip.current = None;
        });
        cx.notify();
    }

    pub(super) fn snip_view_switch(&self, overlay: bool) -> Div {
        h_flex()
            .gap_1()
            .flex_shrink_0()
            .child(
                command("snip-text", "文本")
                    .ghost()
                    .px_1()
                    .selected(!overlay)
                    .toggled(!overlay)
                    .tooltip("文本译文卡  Esc")
                    .when(overlay, |button| {
                        button.on_click(action(&self.model, GlosynApp::return_to_snip_text))
                    }),
            )
            .child(
                command("snip-overlay", "叠字")
                    .ghost()
                    .px_1()
                    .selected(overlay)
                    .toggled(overlay)
                    .tooltip("在截图原位显示译文  Alt+O")
                    .when(!overlay, |button| {
                        button.on_click(action(&self.model, GlosynApp::show_snip_overlay))
                    }),
            )
    }

    pub(super) fn snip_toolbar(&self, overlay: bool) -> Div {
        h_flex()
            .h(px(40.))
            .px_2()
            .gap_1()
            .flex_shrink_0()
            .child(self.snip_view_switch(overlay))
            .child(drag_gap())
    }

    pub(super) fn snip_overlay(&self, photo: &Arc<RenderImage>, window: &Window, cx: &App) -> Div {
        let model = self.model.read(cx);
        let compact = window.viewport_size().width < px(330. * model.active_ui_scale());
        let toolbar = self
            .snip_toolbar(true)
            .child(
                self.copy_feedback_button(
                    "snip-copy-text",
                    "复制译文文本",
                    command("snip-copy-text", "复制译文")
                        .icon(Icon::empty().path("icons/copy.svg"))
                        .when(compact, |button| button.px(px(4.))),
                    GlosynApp::copy_snip_translation,
                    cx,
                ),
            )
            .child(
                self.copy_feedback_button(
                    "snip-copy-overlay",
                    "复制叠字图片",
                    command(
                        "snip-copy-overlay",
                        if compact {
                            "复制图片"
                        } else {
                            "复制叠字图"
                        },
                    )
                    .icon(Icon::empty().path("icons/image.svg"))
                    .when(compact, |button| button.px(px(4.)).tooltip("复制叠字图片")),
                    GlosynApp::copy_snip_overlay,
                    cx,
                ),
            );
        v_flex()
            .relative()
            .size_full()
            .bg(cx.theme().popover)
            .child(
                div().flex_1().min_h_0().w_full().overflow_hidden().child(
                    img(photo.clone())
                        .size_full()
                        .object_fit(ObjectFit::ScaleDown),
                ),
            )
            .child(toolbar)
            .when_some(
                model.copy_notice.as_ref().or(model.notice.as_ref()),
                |view, message| {
                    view.child(
                        div()
                            .absolute()
                            .bottom(px(44.))
                            .left(px(8.))
                            .right(px(8.))
                            .child(style::paper(cx).px_2().py_1().child(notice(message, cx))),
                    )
                },
            )
    }

    pub(super) fn confirm_snip(&mut self, window: &Window, control: bool, cx: &mut Context<Self>) {
        self.submit_snip(SnipAction::Recognize(control), window, cx);
    }

    pub(super) fn submit_snip(
        &mut self,
        action: SnipAction,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(error) = self.apply_snip_action(action, window, cx) {
            self.model.update(cx, |model, _| {
                model.notify(error, true);
                model.request_ui_refresh();
            });
        } else {
            self.snip_edit = SnipEdit::Selecting;
        }
        cx.notify();
    }

    fn apply_snip_action(
        &self,
        action: SnipAction,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let model = self.model.read(cx);
        let snip = &model.snip;
        if model.mode != Mode::Snip {
            return Ok(());
        }
        let (Some(start), Some(end), Some(shot)) = (snip.start, snip.current, &snip.screenshot)
        else {
            return Err("请先框选截图区域。".into());
        };
        let (source, dims) = if let Some(photo) = &self.screenshot {
            let size = photo.size(0);
            (
                photo.as_bytes(0).ok_or("截图已释放，请重新框选。")?,
                (size.width.0 as u32, size.height.0 as u32),
            )
        } else {
            (shot.image.as_raw().as_slice(), shot.image.dimensions())
        };
        let monitor = shot.monitor.clone();
        let region =
            crop_bounds(start, end, viewport_size(window), dims).ok_or("选区过小，请重新框选。")?;
        let (left, top, width, height) = region;
        let pixels = crate::ocr::crop_bgra(dims.0, dims.1, source, left, top, width, height)?;
        let image = screen::BgraImage::from_raw(width, height, pixels).ok_or("截图像素不完整。")?;
        let frame = crate::ocr::bgra_frame(image);
        let origin = (monitor.x + left as i32, monitor.y + top as i32);
        match action {
            SnipAction::Recognize(control) => {
                let anchor = point(
                    monitor.logical_x() + start.x.min(end.x) + 8.,
                    monitor.logical_y() + start.y.max(end.y) + 8.,
                );
                self.model.update(cx, |model, _| {
                    model.snip.text_only |= control;
                    model.remember_last_snip(&monitor, region, anchor);
                    model.start_ocr_frame(frame, origin, anchor, &monitor);
                });
                return Ok(());
            }
            SnipAction::Pin => pin_image::open(&self.model, frame, origin, monitor.scale, cx)?,
            SnipAction::Copy => {
                model.snip_copy_allowed()?;
                platform::copy_snip_image(platform::main_window(), &frame, monitor.scale)?;
            }
        }
        self.model.update(cx, |model, _| model.cancel_snip());
        Ok(())
    }

    fn begin_snip_drag(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let origin = pointer_position(event.position, viewport_size(window));
        if self.snip_edit.is_adjusting() {
            let snip = &self.model.read(cx).snip;
            let Some((start, end)) = snip.start.zip(snip.current) else {
                return;
            };
            let Some(grip) = Grip::hit(start, end, origin) else {
                return;
            };
            if event.click_count >= 2 {
                self.confirm_snip(window, event.modifiers.control, cx);
                return;
            }
            self.snip_edit = SnipEdit::Dragging(SnipDrag {
                grip,
                origin,
                start,
                end,
            });
        }
        self.model.update(cx, |model, _| {
            model.snip.text_only |= event.modifiers.control;
            if !self.snip_edit.is_adjusting() {
                model.snip.start = Some(origin);
                model.snip.current = Some(origin);
            }
        });
        cx.notify();
    }

    fn update_snip_drag(
        &mut self,
        position: Point<Pixels>,
        control: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let viewport = viewport_size(window);
        let pointer = pointer_position(position, viewport);
        if !matches!(self.snip_edit, SnipEdit::Adjusting) {
            self.model.update(cx, |model, _| {
                if model.snip.start.is_some() {
                    model.snip.text_only |= control;
                }
                if let SnipEdit::Dragging(drag) = self.snip_edit {
                    let (start, end) = drag.bounds(pointer, viewport);
                    model.snip.start = Some(start);
                    model.snip.current = Some(end);
                } else {
                    model.snip.current = Some(pointer);
                }
            });
        }
        cx.notify();
    }

    fn release_snip(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.read(cx).snip.start.is_none() || matches!(self.snip_edit, SnipEdit::Adjusting)
        {
            return;
        }
        self.update_snip_drag(event.position, event.modifiers.control, window, cx);
        let snip = &self.model.read(cx).snip;
        let Some((start, end)) = snip.start.zip(snip.current) else {
            return;
        };
        match release_action(
            start,
            end,
            event.modifiers.shift,
            self.snip_edit.is_adjusting(),
        ) {
            Release::Clear => self.reset_snip(cx),
            Release::Submit => self.confirm_snip(window, event.modifiers.control, cx),
            Release::Adjust => {
                self.snip_edit = SnipEdit::Adjusting;
                self.model.update(cx, |model, _| {
                    model.snip.start = Some(point(start.x.min(end.x), start.y.min(end.y)));
                    model.snip.current = Some(point(start.x.max(end.x), start.y.max(end.y)));
                });
            }
        }
    }

    pub(super) fn snip(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let m = self.model.read(cx);
        let (width, height) = viewport_size(window);
        let pointer = pointer_position(window.mouse_position(), (width, height));
        let adjusting = self.snip_edit.is_adjusting();
        let dragging = matches!(self.snip_edit, SnipEdit::Dragging(_));
        let scale = m.snip.screenshot.as_ref().map_or(1., |s| s.monitor.scale);
        let accent = if m.snip.text_only {
            rgb(0x34d399)
        } else {
            rgb(0x4c9aff)
        };
        let mut caption = format!(
            "{}, {} px",
            (pointer.x * scale).round() as i32,
            (pointer.y * scale).round() as i32
        );
        let hint = if m.snip.text_only {
            "框选仅提字 · Shift 微调"
        } else if m.local_only() {
            "框选查词 · Ctrl 仅提字 · Shift 微调"
        } else {
            "框选翻译 · Ctrl 仅提字 · Shift 微调"
        };
        let mut surface = div()
            .relative()
            .size_full()
            .overflow_hidden()
            .cursor(CursorStyle::Crosshair);
        if let Some(photo) = &self.screenshot {
            surface = surface.child(
                img(photo.clone())
                    .absolute()
                    .inset_0()
                    .size_full()
                    .object_fit(ObjectFit::Fill),
            );
        }
        if let (Some(a), Some(b)) = (m.snip.start, m.snip.current) {
            let left = px(a.x.min(b.x));
            let right = px(a.x.max(b.x));
            let top = px(a.y.min(b.y));
            let bottom = px(a.y.max(b.y));
            let shade = || div().absolute().bg(rgba(0x080a0e98));
            let w = (a.x - b.x).abs();
            let h = (a.y - b.y).abs();
            let photo_dims = self.screenshot.as_deref().map(|img| {
                let s = img.size(0);
                (s.width.0.max(0) as u32, s.height.0.max(0) as u32)
            });
            let dimensions = photo_dims
                .filter(|&(w, h)| w > 0 && h > 0)
                .or_else(|| {
                    m.snip
                        .screenshot
                        .as_ref()
                        .map(|shot| shot.image.dimensions())
                })
                .and_then(|dims| crop_bounds(a, b, (width, height), dims));
            let (pixel_width, pixel_height) = dimensions
                .map(|(_, _, width, height)| (width, height))
                .unwrap_or_else(|| ((w * scale).round() as u32, (h * scale).round() as u32));
            caption = format!("{pixel_width} × {pixel_height} px");
            let badge = if adjusting {
                caption.clone()
            } else {
                let release = release_action(a, b, window.modifiers().shift, false);
                let hint = release_hint(release, m.snip.text_only, m.local_only());
                format!("{hint} · {caption}")
            };
            surface = surface
                .child(shade().top_0().left_0().right_0().h(top))
                .child(shade().left_0().right_0().top(bottom).bottom_0())
                .child(shade().left_0().top(top).w(left).h(bottom - top))
                .child(shade().left(right).right_0().top(top).h(bottom - top))
                .child(
                    div()
                        .absolute()
                        .left(left)
                        .top(top)
                        .w(right - left)
                        .h(bottom - top)
                        .border_2()
                        .border_color(accent),
                )
                .child({
                    let raw_top = top - px(25.);
                    // Keep the size badge clear of the centered OCR language pill at the top.
                    let hud_top = if raw_top < px(48.) {
                        top + px(6.)
                    } else {
                        raw_top
                    };
                    hud()
                        .absolute()
                        .left(px(a.x.min(b.x).clamp(0., (width - 195.).max(0.))))
                        .top(hud_top)
                        .px_2()
                        .child(badge)
                });
            if adjusting {
                let grip = match self.snip_edit {
                    SnipEdit::Dragging(drag) => Some(drag.grip),
                    _ => Grip::hit(a, b, pointer),
                };
                if let Some(grip) = grip {
                    surface = surface.cursor(grip.cursor(dragging));
                }
                let center_x = (a.x + b.x) / 2.;
                let center_y = (a.y + b.y) / 2.;
                for (handle_x, handle_y) in [
                    (a.x, a.y),
                    (center_x, a.y),
                    (b.x, a.y),
                    (a.x, center_y),
                    (b.x, center_y),
                    (a.x, b.y),
                    (center_x, b.y),
                    (b.x, b.y),
                ] {
                    surface = surface.child(
                        div()
                            .absolute()
                            .left(px(handle_x - 4.))
                            .top(px(handle_y - 4.))
                            .size(px(8.))
                            .rounded(px(2.))
                            .bg(rgb(0xffffff))
                            .border_1()
                            .border_color(accent),
                    );
                }
                if !dragging {
                    let bar_w = 432.0_f32;
                    let bar_h = 34.0_f32;
                    let sel_right = a.x.max(b.x);
                    let sel_top = a.y.min(b.y);
                    let sel_bottom = a.y.max(b.y);
                    let bar_left = (sel_right - bar_w).clamp(12., (width - bar_w - 12.).max(12.));
                    let bar_top = if sel_bottom + bar_h + 62. <= height {
                        sel_bottom + 8.
                    } else {
                        (sel_top - bar_h - 8.).max(52.)
                    };
                    let pill = |id: &'static str, label: &'static str, primary: bool| {
                        div()
                            .id(id)
                            .px(px(9.))
                            .py(px(4.))
                            .rounded(px(6.))
                            .cursor_pointer()
                            .text_xs()
                            .when(primary, |d| d.bg(accent).text_color(rgb(0x0b1220)))
                            .when(!primary, |d| {
                                d.bg(rgba(0xffffff14))
                                    .text_color(rgb(0xf4f4f5))
                                    .hover(|s| s.bg(rgba(0xffffff24)))
                            })
                            .child(label)
                    };
                    surface =
                        surface.child(
                            hud()
                                .id("snip-adjust-toolbar")
                                .absolute()
                                .left(px(bar_left))
                                .top(px(bar_top))
                                .flex()
                                .flex_wrap()
                                .max_w(px((width - 24.).max(1.)))
                                .items_center()
                                .gap(px(6.))
                                .px(px(6.))
                                .py(px(4.))
                                .cursor_default()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .child(
                                    pill(
                                        "snip-act-translate",
                                        if m.snip.text_only {
                                            "提字 Enter"
                                        } else if m.local_only() {
                                            "查词 Enter"
                                        } else {
                                            "翻译 Enter"
                                        },
                                        true,
                                    )
                                    .on_click(cx.listener(
                                        |panel, _, window, cx| {
                                            cx.stop_propagation();
                                            panel.confirm_snip(window, false, cx);
                                        },
                                    )),
                                )
                                .when(!m.snip.text_only, |bar| {
                                    bar.child(pill("snip-act-ocr", "仅提字", false).on_click(
                                        cx.listener(|panel, _, window, cx| {
                                            cx.stop_propagation();
                                            panel.confirm_snip(window, true, cx);
                                        }),
                                    ))
                                })
                                .child(pill("snip-act-pin", "贴图 P", false).on_click(cx.listener(
                                    |panel, _, window, cx| {
                                        cx.stop_propagation();
                                        panel.submit_snip(SnipAction::Pin, window, cx);
                                    },
                                )))
                                .child(pill("snip-act-copy", "复制图片 C", false).on_click(
                                    cx.listener(|panel, _, window, cx| {
                                        cx.stop_propagation();
                                        panel.submit_snip(SnipAction::Copy, window, cx);
                                    }),
                                ))
                                .child(pill("snip-act-reset", "重选 Esc", false).on_click(
                                    cx.listener(|panel, _, _, cx| {
                                        cx.stop_propagation();
                                        panel.reset_snip(cx);
                                    }),
                                ))
                                .child(pill("snip-act-cancel", "取消", false).on_click(
                                    cx.listener(|panel, _, _, cx| {
                                        cx.stop_propagation();
                                        panel.model.update(cx, |model, _| {
                                            model.cancel_snip();
                                            model.wake.send();
                                        });
                                    }),
                                )),
                        );
                }
            }
        } else {
            surface = surface.child(div().absolute().inset_0().bg(rgba(0x080a0e76)));
        }
        if !adjusting || dragging {
            surface = surface
                .child(
                    div()
                        .absolute()
                        .left(px(pointer.x))
                        .top_0()
                        .bottom_0()
                        .w(px(1.))
                        .bg(accent.opacity(0.3)),
                )
                .child(
                    div()
                        .absolute()
                        .top(px(pointer.y))
                        .left_0()
                        .right_0()
                        .h(px(1.))
                        .bg(accent.opacity(0.3)),
                );
        }
        let ocr_label = m.ocr_language_display();
        let top_badge = hud()
            .px_3()
            .py_1()
            .flex()
            .items_center()
            .gap_2()
            .when_some(
                m.notice.as_ref().filter(|notice| notice.error),
                |badge, error| badge.child(error.text.clone()),
            )
            .when(m.local_only(), |badge| badge.child("仅本机"))
            .when(m.snip.text_only, |badge| badge.child("仅提字"))
            .child(style::kbd("L", cx))
            .child(ocr_label)
            .when(m.snip.start.is_none(), |badge| {
                badge.when_some(m.repeat_snip_label(), |badge, label| {
                    badge.child(style::kbd("R", cx)).child(label)
                })
            });
        surface = surface.child(
            div()
                .absolute()
                .top(px(16.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(top_badge),
        );
        let text_only = m.snip.text_only;
        if (!adjusting || dragging)
            && let Some(photo) = self.screenshot.clone()
            && let Some(magnifier) = magnifier(
                &photo,
                &mut self.magnifier,
                window,
                pointer,
                width,
                height,
                caption,
                accent,
                text_only,
            )
        {
            surface = surface.child(magnifier);
        }
        if !m.settings.ocr_hint_dismissed && m.snip.start.is_none() {
            surface = surface.child(
                div()
                    .absolute()
                    .bottom(px(24.))
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(
                        hud()
                            .px_3()
                            .py_1()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(hint)
                            .when(!m.local_only(), |bar| {
                                bar.child(
                                    div()
                                        .id("dismiss-snip-hint")
                                        .cursor_pointer()
                                        .text_color(accent)
                                        .child("不再提示")
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation()
                                        })
                                        .on_mouse_up(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation()
                                        })
                                        .on_click(action(&self.model, |app| {
                                            app.apply_instant_setting(|settings| {
                                                settings.ocr_hint_dismissed = true
                                            });
                                        })),
                                )
                            }),
                    ),
            );
        }
        surface
            .on_modifiers_changed(cx.listener(|panel, event: &ModifiersChangedEvent, _, cx| {
                if event.modifiers.control && !panel.model.read(cx).snip.text_only {
                    panel
                        .model
                        .update(cx, |model, _| model.snip.text_only = true);
                }
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|panel, _, _, cx| {
                    if panel.model.read(cx).snip.start.is_some() {
                        panel.reset_snip(cx);
                    } else {
                        panel.model.update(cx, |model, _| {
                            model.cancel_snip();
                            model.wake.send();
                        });
                    }
                }),
            )
            .on_mouse_down(MouseButton::Left, cx.listener(Self::begin_snip_drag))
            .on_mouse_move(cx.listener(|panel, event: &MouseMoveEvent, window, cx| {
                panel.update_snip_drag(event.position, event.modifiers.control, window, cx);
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::release_snip))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::release_snip))
    }
}

fn hud() -> Div {
    div()
        .bg(rgba(0x0f1116ee))
        .border_1()
        .border_color(rgba(0xffffff2a))
        .rounded(px(6.))
        .text_color(rgb(0xf2f3f6))
        .text_xs()
}

#[allow(clippy::too_many_arguments)]
fn magnifier(
    photo: &Arc<RenderImage>,
    cache: &mut MagnifierCache,
    window: &mut Window,
    pointer: Point<f32>,
    width: f32,
    height: f32,
    caption: String,
    accent: Rgba,
    text_only: bool,
) -> Option<Div> {
    let (w, h, zoom) = (124., 82., 3.5);
    let x = if pointer.x + 22. + w + 12. <= width {
        pointer.x + 22.
    } else {
        (pointer.x - 22. - w).max(0.)
    };
    let y = if pointer.y + 22. + h + 20. + 56. <= height {
        pointer.y + 22.
    } else {
        (pointer.y - 22. - h - 20.).max(0.)
    };
    let image_size = photo.size(0);
    let image_width = image_size.width.0.max(0) as u32;
    let image_height = image_size.height.0.max(0) as u32;
    if image_width == 0 || image_height == 0 || width <= 0. || height <= 0. {
        return None;
    }
    let scale_x = image_width as f32 / width;
    let scale_y = image_height as f32 / height;
    let crop_width = ((w / zoom) * scale_x).round().max(1.) as u32;
    let crop_height = ((h / zoom) * scale_y).round().max(1.) as u32;
    let crop_width = crop_width.min(image_width);
    let crop_height = crop_height.min(image_height);
    let center_x = (pointer.x * scale_x).round() as i32;
    let center_y = (pointer.y * scale_y).round() as i32;
    let crop_left = (center_x - crop_width as i32 / 2)
        .clamp(0, image_width.saturating_sub(crop_width) as i32) as u32;
    let crop_top = (center_y - crop_height as i32 / 2)
        .clamp(0, image_height.saturating_sub(crop_height) as i32) as u32;
    let crop_key = [crop_left, crop_top, crop_width, crop_height];
    let photo = if let Some((cached_key, cached_img)) = cache.as_ref()
        && *cached_key == crop_key
    {
        cached_img.clone()
    } else {
        let source = photo.as_bytes(0)?;
        let row_bytes = crop_width as usize * 4;
        let mut pixels = Vec::with_capacity(row_bytes * crop_height as usize);
        for row in crop_top..crop_top + crop_height {
            let start = (row as usize * image_width as usize + crop_left as usize) * 4;
            pixels.extend_from_slice(source.get(start..start + row_bytes)?);
        }
        let crop = image::RgbaImage::from_raw(crop_width, crop_height, pixels)?;
        let next = Arc::new(RenderImage::new([image::Frame::new(crop)]));
        if let Some((_, previous)) = cache.replace((crop_key, next.clone())) {
            let _ = window.drop_image(previous);
        }
        next
    };
    let cross_x = ((center_x - crop_left as i32) as f32 / crop_width as f32 * w).clamp(0., w);
    let cross_y = ((center_y - crop_top as i32) as f32 / crop_height as f32 * h).clamp(0., h);
    let cross_color = if text_only {
        accent.opacity(0.75)
    } else {
        rgba(0x4c9affbe)
    };
    let cross = || div().absolute().bg(cross_color);
    let lens = div()
        .relative()
        .w(px(w))
        .h(px(h))
        .overflow_hidden()
        .child(
            img(photo)
                .absolute()
                .left_0()
                .top_0()
                .w_full()
                .h_full()
                .object_fit(ObjectFit::Fill),
        )
        .child(cross().top(px(cross_y)).left_0().w_full().h(px(1.)))
        .child(cross().left(px(cross_x)).top_0().h_full().w(px(1.)))
        .child(
            div()
                .absolute()
                .left(px(cross_x - 2.5))
                .top(px(cross_y - 2.5))
                .size(px(5.))
                .border_1()
                .border_color(cross_color),
        );
    Some(
        hud()
            .absolute()
            .overflow_hidden()
            .left(px(x))
            .top(px(y))
            .child(lens)
            .child(
                div()
                    .h(px(20.))
                    .px_2()
                    .font_family("Consolas")
                    .child(caption),
            ),
    )
}

#[cfg(test)]
mod tests {
    use super::{Edge::*, Grip, Release, SnipDrag, crop_bounds, point, release_action};

    #[test]
    fn snip_hint_tracks_release_and_keeps_local_ocr_after_ctrl() {
        use super::release_hint;
        let release = |shift| release_action(point(0., 0.), point(100., 50.), shift, false);
        assert_eq!(release_hint(release(false), false, false), "松开翻译");
        assert_eq!(release_hint(release(true), true, false), "松开微调");
        assert_eq!(release_hint(release(false), true, false), "松开仅提字");
        assert_eq!(release_hint(release(false), false, true), "松开查词");
        assert_eq!(release_hint(Release::Clear, true, true), "继续框选");
    }

    #[test]
    fn pin_and_copy_are_plain_shortcuts_without_stealing_modified_keys() {
        use super::{Keystroke, SnipAction, image_shortcut};
        let action = |key| image_shortcut(&Keystroke::parse(key).unwrap());
        assert_eq!(action("p"), Some(SnipAction::Pin));
        assert_eq!(action("c"), Some(SnipAction::Copy));
        for other in ["ctrl-c", "alt-p", "r", "l", "escape", "tab", "enter"] {
            assert_eq!(action(other), None, "{other}");
        }
    }

    #[test]
    fn release_keeps_fast_path_and_holds_adjustments_until_confirmed() {
        let start = point(70., 45.);
        let end = point(20., 12.);
        assert_eq!(release_action(start, end, false, false), Release::Submit);
        assert_eq!(release_action(start, end, true, false), Release::Adjust);
        assert_eq!(release_action(start, end, false, true), Release::Adjust);
        assert_eq!(
            release_action(start, point(64., 12.), true, false),
            Release::Clear
        );
    }

    #[test]
    fn handles_cover_all_edges_and_leave_a_movable_interior() {
        let start = point(10., 20.);
        let end = point(90., 80.);
        for (horizontal, coord_x) in [(Start, 8.), (Middle, 50.), (End, 93.)] {
            for (vertical, coord_y) in [(Start, 23.), (Middle, 50.), (End, 82.)] {
                let origin = point(coord_x, coord_y);
                let grip = Grip(horizontal, vertical);
                assert_eq!(Grip::hit(start, end, origin), Some(grip));
                let drag = SnipDrag {
                    grip,
                    origin,
                    start,
                    end,
                };
                let (low, high) = drag.bounds(point(coord_x + 1., coord_y - 2.), (100., 100.));
                let moving = horizontal == Middle && vertical == Middle;
                assert_eq!(
                    low.x,
                    if moving || horizontal == Start {
                        11.
                    } else {
                        10.
                    }
                );
                assert_eq!(
                    high.x,
                    if moving || horizontal == End {
                        91.
                    } else {
                        90.
                    }
                );
                assert_eq!(
                    low.y,
                    if moving || vertical == Start {
                        18.
                    } else {
                        20.
                    }
                );
                assert_eq!(high.y, if moving || vertical == End { 78. } else { 80. });
            }
        }
        assert_eq!(
            Grip::hit(start, end, point(11., 33.)),
            Some(Grip(Start, Middle))
        );
        assert_eq!(Grip::hit(start, end, point(3., 33.)), None);
        assert_eq!(
            Grip::hit(start, point(18., 28.), point(14., 24.)),
            Some(Grip(Middle, Middle))
        );
    }

    #[test]
    fn adjustment_clamps_to_viewport_and_preserves_opposite_edges() {
        let pan = SnipDrag {
            grip: Grip(Middle, Middle),
            origin: point(40., 45.),
            start: point(10., 20.),
            end: point(70., 75.),
        };
        assert_eq!(
            pan.bounds(point(-90., 180.), (100., 100.)),
            (point(0., 45.), point(60., 100.))
        );
        let resize = SnipDrag {
            grip: Grip(Start, End),
            origin: point(10., 75.),
            ..pan
        };
        assert_eq!(
            resize.bounds(point(90., 2.), (100., 100.)),
            (point(64., 20.), point(70., 26.))
        );
        assert_eq!(
            resize.bounds(point(-1., 105.), (100., 100.)),
            (point(0., 20.), point(70., 100.))
        );
    }

    #[test]
    fn reversed_selection_clips_to_physical_pixels_at_fractional_dpi() {
        assert_eq!(
            crop_bounds(point(28.2, 20.), point(-2., 3.5), (80., 80.), (100, 100)),
            Some((0, 4, 36, 21))
        );
        assert_eq!(
            crop_bounds(point(1., 1.), point(1., 2.), (80., 80.), (100, 100)),
            None
        );
    }
}
