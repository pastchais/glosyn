use super::*;
use gpui_kit::ObjectFit;

pub(super) fn display_image(image: &image::RgbaImage) -> Arc<RenderImage> {
    let mut bgra = image.clone();
    for pixel in bgra.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Arc::new(RenderImage::new([image::Frame::new(bgra)]))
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

impl Panel {
    pub(super) fn snip(&self, window: &Window, cx: &Context<Self>) -> Div {
        let m = self.model.read(cx);
        let viewport = window.viewport_size();
        let (width, height) = (f32::from(viewport.width), f32::from(viewport.height));
        let pointer = m.snip.current.unwrap_or_else(|| {
            let p = window.mouse_position();
            point(p.x.into(), p.y.into())
        });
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
        let repeat = if m.last_snip_region.is_some() {
            "  ·  R 重译上次区域"
        } else {
            ""
        };
        let mut hint = format!(
            "{}{repeat}",
            if m.snip.text_only {
                "仅提取文字  ·  拖动框选  ·  Tab 切换模式  ·  右键或 Esc 取消"
            } else {
                "拖动框选翻译  ·  Ctrl + 框选仅取字  ·  Tab 切换模式  ·  右键或 Esc 取消"
            }
        );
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
            caption = format!(
                "{} × {} px",
                (w * scale).round() as u32,
                (h * scale).round() as u32
            );
            hint = format!(
                "{}{repeat}",
                if w <= 6. || h <= 6. {
                    "继续拖动扩大选区  ·  Tab 切换模式  ·  右键重选  ·  Esc 取消"
                } else if m.snip.text_only {
                    "松开仅提取文字  ·  Tab 切换模式  ·  右键重选  ·  Esc 取消"
                } else {
                    "松开翻译  ·  按住 Ctrl 仅取字  ·  Tab 切换模式  ·  右键重选  ·  Esc 取消"
                }
            );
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
                        .left(px(a.x.min(b.x).clamp(0., (width - 110.).max(0.))))
                        .top(hud_top)
                        .px_2()
                        .child(caption.clone())
                });
        } else {
            surface = surface.child(div().absolute().inset_0().bg(rgba(0x080a0e76)));
        }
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
        let ocr_label = m.ocr_language_display();
        let top_badge = if m.snip.text_only {
            format!("仅本机提字（不联网）  ·  OCR: {ocr_label}（L 切换）")
        } else {
            format!("OCR: {ocr_label}（L 切换）")
        };
        surface = surface.child(
            div()
                .absolute()
                .top(px(16.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(hud().px_3().py_1().child(top_badge)),
        );
        if let Some(photo) = &self.screenshot {
            surface = surface.child(magnifier(
                photo,
                pointer,
                width,
                height,
                caption,
                accent,
                m.snip.text_only,
            ));
        }
        surface = surface.child(
            div()
                .absolute()
                .bottom(px(24.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(hud().px_3().py_1().child(hint)),
        );
        surface
            .on_modifiers_changed(cx.listener(|this, e: &ModifiersChangedEvent, _, cx| {
                if e.modifiers.control && this.model.read(cx).snip.start.is_some() {
                    this.model.update(cx, |m, _| m.snip.text_only = true);
                    cx.notify();
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    this.model.update(cx, |m, _| {
                        if m.snip.start.take().is_none() {
                            m.cancel_snip();
                        }
                    });
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                    this.model.update(cx, |m, _| {
                        let p = point(f32::from(e.position.x), f32::from(e.position.y));
                        // Releasing Ctrl before the mouse must never send a local capture online.
                        m.snip.text_only |= e.modifiers.control;
                        m.snip.start = Some(p);
                        m.snip.current = Some(p);
                    });
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                this.model.update(cx, |m, _| {
                    if m.snip.start.is_some() {
                        m.snip.text_only |= e.modifiers.control;
                    }
                    m.snip.current = Some(point(e.position.x.into(), e.position.y.into()));
                });
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, e: &MouseUpEvent, w, cx| {
                    this.model.update(cx, |m, _| {
                        let Some(a) = m.snip.start.take() else {
                            return;
                        };
                        m.snip.current = None;
                        let Some(shot) = &m.snip.screenshot else {
                            return;
                        };
                        let b = point(f32::from(e.position.x), f32::from(e.position.y));
                        if (b.x - a.x).abs() <= 6. || (b.y - a.y).abs() <= 6. {
                            return;
                        }
                        let vp = w.viewport_size();
                        if let Some((x, y, width, height)) = crop_bounds(
                            a,
                            b,
                            (vp.width.into(), vp.height.into()),
                            shot.image.dimensions(),
                        ) {
                            let crop = image::imageops::crop_imm(&shot.image, x, y, width, height)
                                .to_image();
                            let mon = shot.monitor.clone();
                            let anchor = point(
                                mon.logical_x() + a.x.min(b.x) + 8.,
                                mon.logical_y() + a.y.max(b.y) + 8.,
                            );
                            m.snip.text_only |= e.modifiers.control;
                            m.remember_last_snip(&mon, (x, y, width, height), anchor);
                            m.start_ocr_from_snip(crop, anchor, &mon);
                        }
                    });
                    cx.notify();
                }),
            )
    }
}

fn hud() -> Div {
    div()
        .bg(rgba(0x0f1116ee))
        .border_1()
        .border_color(rgba(0xffffff2a))
        .rounded(px(7.))
        .text_color(rgb(0xf2f3f6))
        .text_xs()
}

fn magnifier(
    photo: &Arc<RenderImage>,
    pointer: Point<f32>,
    width: f32,
    height: f32,
    caption: String,
    accent: Rgba,
    text_only: bool,
) -> Div {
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
    let offset = |cursor: f32, lens: f32, screen: f32| {
        (cursor * zoom - lens / 2.).clamp(0., (screen * zoom - lens).max(0.))
    };
    let cross_x = (pointer.x * zoom - offset(pointer.x, w, width)).clamp(0., w);
    let cross_y = (pointer.y * zoom - offset(pointer.y, h, height)).clamp(0., h);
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
            img(photo.clone())
                .absolute()
                .left(px(-offset(pointer.x, w, width)))
                .top(px(-offset(pointer.y, h, height)))
                .w(px(width * zoom))
                .h(px(height * zoom))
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
        )
}

#[cfg(test)]
mod tests {
    use super::{crop_bounds, point};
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
