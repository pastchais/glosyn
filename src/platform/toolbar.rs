use crate::config::BadgeAction;
use crate::screen::MonitorInfo;
use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::core::w;

pub(super) struct Surface(pub HDC);

impl Drop for Surface {
    fn drop(&mut self) {
        let _ = unsafe { DeleteDC(self.0) };
    }
}

pub(super) struct Selected(HDC, HGDIOBJ, HGDIOBJ);

impl Selected {
    pub(super) fn new(dc: HDC, object: HGDIOBJ) -> Result<Self, String> {
        if object.is_invalid() {
            return Err("无法创建绘图资源。".into());
        }
        let previous = unsafe { SelectObject(dc, object) };
        if previous.is_invalid() {
            let _ = unsafe { DeleteObject(object) };
            return Err("无法选入绘图资源。".into());
        }
        Ok(Self(dc, previous, object))
    }
}

impl Drop for Selected {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.0, self.1);
            let _ = DeleteObject(self.2);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadgeClick {
    Run(BadgeAction),
    Menu,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeBadgeFrame {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub dark: bool,
    pub micro_icon: bool,
    pub menu: Vec<BadgeAction>,
    quick: Vec<BadgeAction>,
    button_width: i32,
}

impl NativeBadgeFrame {
    #[cfg(test)]
    pub(crate) fn micro_for_test(left: i32, top: i32, size: i32) -> Self {
        let toolbar = crate::config::SelectionToolbar {
            micro_icon: true,
            ..Default::default()
        };
        let (quick, menu) = toolbar.actions(true, true, 0);
        Self {
            left,
            top,
            width: size,
            height: size,
            dark: false,
            micro_icon: true,
            menu,
            quick,
            button_width: size,
        }
    }

    pub fn layout(
        monitor: &MonitorInfo,
        cursor: (i32, i32),
        start: (i32, i32),
        settings: &crate::config::Settings,
        writable: bool,
        local_only: bool,
    ) -> Self {
        let scale = monitor.scale.max(0.5) * crate::config::clamp_ui_scale(settings.ui_scale);
        let pixels = |logical: f32| (logical * scale).round() as i32;
        let toolbar = &settings.selection_toolbar;
        let micro_icon = toolbar.micro_icon;
        let height = pixels(if micro_icon {
            crate::app::BADGE_SIZE
        } else {
            40.0
        });
        let button_width = pixels(72.0);
        let more_width = pixels(42.0);
        let available = monitor.work_width as i32;
        let capacity = ((available - more_width).max(0) / button_width) as usize;
        let polish = !local_only
            && settings
                .services
                .active()
                .any(crate::translate::Service::supports_polish);
        let (quick, menu) = toolbar.actions(writable && !local_only, polish, capacity);
        let width = if micro_icon {
            height
        } else {
            button_width * quick.len() as i32 + more_width
        };
        let max_left = monitor.work_x + (available - width).max(0);
        let max_top = monitor.work_y + (monitor.work_height as i32 - height).max(0);
        let gap = pixels(16.0);
        let mut left = (cursor.0 + pixels(10.0)).clamp(monitor.work_x, max_left);
        let above = cursor.1.min(start.1) - height - gap;
        let below = cursor.1.max(start.1) + gap;
        let top = if above >= monitor.work_y && (cursor.1 < start.1 || below > max_top) {
            above
        } else if below <= max_top {
            below
        } else {
            let right = cursor.0 + gap;
            left = if right <= max_left {
                right
            } else {
                cursor.0 - width - gap
            }
            .clamp(monitor.work_x, max_left);
            cursor.1 - height / 2
        }
        .clamp(monitor.work_y, max_top);
        Self {
            left,
            top,
            width,
            height,
            dark: settings.dark_mode.unwrap_or_else(super::is_dark_mode),
            micro_icon,
            menu,
            quick,
            button_width,
        }
    }

    pub fn rect(&self) -> (i32, i32, i32, i32) {
        (
            self.left,
            self.top,
            self.left + self.width,
            self.top + self.height,
        )
    }

    pub fn hit(&self, horizontal: i32, vertical: i32) -> Option<BadgeClick> {
        if !(0..self.width).contains(&horizontal) || !(0..self.height).contains(&vertical) {
            return None;
        }
        if self.micro_icon {
            return Some(BadgeClick::Run(BadgeAction::Translate));
        }
        let index = (horizontal / self.button_width) as usize;
        Some(
            self.quick
                .get(index)
                .copied()
                .map_or(BadgeClick::Menu, BadgeClick::Run),
        )
    }

    fn inside_highlight(&self, horizontal: i32, vertical: i32) -> bool {
        let start = horizontal / self.button_width * self.button_width;
        let end = (start + self.button_width).min(self.width);
        let edge = (horizontal - start).min(end - horizontal - 1);
        let row = vertical.min(self.height - vertical - 1);
        let radius = self.height / 6;
        let corner = radius + self.height / 10;
        (corner - edge).max(0).pow(2) + (corner - row).max(0).pow(2) <= radius.pow(2)
    }

    pub fn paint(
        &self,
        dc: HDC,
        pixels: &mut [u8],
        hover: Option<BadgeClick>,
    ) -> Result<(), String> {
        let (paper, border, tint, ink, muted, accent) = if self.dark {
            (0x312f2a, 0x46433e, 0x3f4142, 0xf0e9dc, 0xbeb6a8, 0xabc5e8)
        } else {
            (0xffffff, 0xeae9e9, 0xeaf0fd, 0x18181b, 0x57534e, 0x1d4ed8)
        };
        let size = self.height;
        let radius = size / 4;
        let divider = self.button_width * self.quick.len() as i32;
        for (index, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let horizontal = index as i32 % self.width;
            let vertical = index as i32 / self.width;
            let edge = horizontal.min(self.width - horizontal - 1);
            let row = vertical.min(size - vertical - 1);
            let distance = (radius - edge).max(0).pow(2) + (radius - row).max(0).pow(2);
            if distance > radius.pow(2) {
                pixel.fill(0);
                continue;
            }
            let color: u32 =
                if distance > (radius - 1).pow(2) || (horizontal == divider && row > size / 4) {
                    border
                } else if hover.is_some()
                    && self.hit(horizontal, vertical) == hover
                    && self.inside_highlight(horizontal, vertical)
                {
                    tint
                } else {
                    paper
                };
            pixel.copy_from_slice(&(color | 0xff000000).to_le_bytes());
        }
        let color = |rgb: u32| COLORREF(rgb.swap_bytes() >> 8);
        if unsafe { SetBkMode(dc, TRANSPARENT) } == 0 {
            return Err("无法绘制划词工具栏背景。".into());
        }
        for icons in [true, false] {
            let font = unsafe {
                CreateFontW(
                    -(size * 14 / 40),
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
                    if icons {
                        w!("Segoe MDL2 Assets")
                    } else {
                        w!("Microsoft YaHei UI")
                    },
                )
            };
            let _font = Selected::new(dc, HGDIOBJ(font.0))?;
            for index in 0..=self.quick.len() {
                let action = self.quick.get(index).copied();
                let left = index as i32 * self.button_width;
                let mut bounds = RECT {
                    left,
                    top: 0,
                    right: left + self.button_width,
                    bottom: size,
                };
                let mut units = if icons {
                    bounds.right = if action.is_some() {
                        left + size * 4 / 5
                    } else {
                        self.width
                    };
                    vec![match action {
                        Some(BadgeAction::Translate) => 0xe8c1,
                        Some(BadgeAction::Polish) => 0xe70f,
                        Some(BadgeAction::Replace) => 0xe8ab,
                        Some(BadgeAction::Speak) => 0xe8d6,
                        Some(BadgeAction::Lookup) => 0xe721,
                        Some(BadgeAction::Copy) => 0xe8c8,
                        Some(BadgeAction::Customize) | None => 0xe712,
                    }]
                } else if let Some(action) = action {
                    bounds.left += size * 3 / 5;
                    bounds.right -= size / 8;
                    action.short_label().encode_utf16().collect()
                } else {
                    break;
                };
                let hovered = hover == Some(action.map_or(BadgeClick::Menu, BadgeClick::Run));
                let foreground = if hovered || (icons && index == 0) {
                    accent
                } else if icons {
                    muted
                } else {
                    ink
                };
                let flags = DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX;
                unsafe {
                    if SetTextColor(dc, color(foreground)).0 == CLR_INVALID
                        || DrawTextW(dc, &mut units, &mut bounds, flags) == 0
                    {
                        return Err("无法绘制划词工具栏文字。".into());
                    }
                }
            }
        }
        if !unsafe { GdiFlush() }.as_bool() {
            return Err("无法完成划词工具栏绘制。".into());
        }
        let inset = radius as usize;
        for row in pixels
            .chunks_exact_mut(self.width as usize * 4)
            .skip(inset)
            .take((size - 2 * radius) as usize)
        {
            for pixel in row.as_chunks_mut::<4>().0 {
                pixel[3] = 255;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{BadgeAction::*, Settings};

    fn monitor(scale: f32) -> MonitorInfo {
        MonitorInfo {
            x: -1920,
            y: -200,
            width: 1920,
            height: 1080,
            work_x: -1920,
            work_y: -200,
            work_width: 1920,
            work_height: 1040,
            scale,
            is_primary: false,
        }
    }

    #[test]
    fn toolbar_flips_inside_work_area_and_hits_the_rendered_order() {
        let mut settings = Settings {
            dark_mode: Some(false),
            ..Default::default()
        };
        settings.selection_toolbar.items.swap(0, 1);
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let monitor = monitor(scale);
            for cursor in [(-1920, -200), (-1, -200), (-1920, 839), (-1, 839)] {
                let frame =
                    NativeBadgeFrame::layout(&monitor, cursor, cursor, &settings, true, false);
                let (left, top, right, bottom) = frame.rect();
                assert!(left >= -1920 && right <= 0 && top >= -200 && bottom <= 840);
                assert!(top > cursor.1 || bottom < cursor.1);
                assert_eq!(frame.quick, [Polish, Translate, Replace]);
                assert_eq!(frame.menu, [Speak, Lookup, Copy, Customize]);
                for (index, action) in frame.quick.iter().enumerate() {
                    let mid = frame.button_width * index as i32 + frame.button_width / 2;
                    assert_eq!(
                        frame.hit(mid, frame.height / 2),
                        Some(BadgeClick::Run(*action))
                    );
                }
                assert_eq!(frame.hit(frame.width - 1, 12), Some(BadgeClick::Menu));
                assert_eq!(frame.hit(frame.width, 12), None);
                assert_eq!(frame.hit(5, -1), None);
            }
        }
    }

    #[test]
    fn toolbar_avoids_both_drag_endpoints_when_flipping_across_lines() {
        let settings = Settings {
            dark_mode: Some(true),
            ..Default::default()
        };
        for scale in [1.25, 1.5] {
            let monitor = monitor(scale);
            for (start, end) in [
                ((-500, 520), (-650, 130)),
                ((-700, 140), (-650, 730)),
                ((-1900, 680), (-1910, -192)),
                ((-10, -195), (-12, 838)),
            ] {
                let frame = NativeBadgeFrame::layout(&monitor, end, start, &settings, true, false);
                let (left, top, right, bottom) = frame.rect();
                assert!(left >= -1920 && right <= 0 && top >= -200 && bottom <= 840);
                for point in [start, end] {
                    assert!(
                        point.0 < left || point.0 >= right || point.1 < top || point.1 >= bottom
                    );
                }
                if start.1 == 520 {
                    assert!(bottom < end.1);
                }
            }
        }
    }

    #[test]
    fn toolbar_filters_unavailable_actions_in_both_surfaces() {
        let mut settings = Settings {
            dark_mode: Some(true),
            ..Default::default()
        };
        for micro in [true, false] {
            settings.selection_toolbar.micro_icon = micro;
            for (writable, local_only) in [(false, false), (true, true)] {
                let frame = NativeBadgeFrame::layout(
                    &monitor(1.5),
                    (-600, 200),
                    (-600, 200),
                    &settings,
                    writable,
                    local_only,
                );
                assert_eq!(frame.micro_icon, micro);
                assert!(!frame.quick.contains(&Replace) && !frame.menu.contains(&Replace));
                assert_eq!(
                    frame.quick.contains(&Polish) || frame.menu.contains(&Polish),
                    !local_only
                );
                assert_eq!(frame.hit(12, 12), Some(BadgeClick::Run(Translate)));
            }
        }
        settings.selection_toolbar.micro_icon = false;
        let mut narrow = monitor(1.25);
        narrow.work_width = 160;
        let frame =
            NativeBadgeFrame::layout(&narrow, (-1850, 0), (-1850, 0), &settings, true, false);
        assert_eq!(frame.quick, [Translate]);
        assert_eq!(
            frame.menu,
            [Polish, Replace, Speak, Lookup, Copy, Customize]
        );
    }

    #[test]
    fn native_toolbar_is_nonactivating_and_dispatches_a_single_matching_click() {
        use windows::Win32::Foundation::{HWND, LPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            GWL_EXSTYLE, GetWindowLongW, SendMessageW, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
            WS_EX_NOACTIVATE,
        };
        let Some(_private) = crate::selection::isolated_clipboard() else {
            return;
        };
        let (sender, receiver) = std::sync::mpsc::channel();
        crate::platform::set_badge_click_handler(move |click| sender.send(click).unwrap());
        let foreground = crate::platform::foreground_window();
        for dark in [false, true] {
            let settings = Settings {
                dark_mode: Some(dark),
                ..Default::default()
            };
            let frame = NativeBadgeFrame::layout(
                &monitor(1.25),
                (-400, 150),
                (-400, 150),
                &settings,
                true,
                false,
            );
            crate::platform::show_native_badge(&frame).unwrap();
            let raw = crate::platform::main_window();
            let owner = HWND(raw as *mut _);
            let style = unsafe { GetWindowLongW(owner, GWL_EXSTYLE) };
            assert_ne!(style as u32 & WS_EX_NOACTIVATE.0, 0);
            assert_eq!(crate::platform::window_rect(raw), Some(frame.rect()));
            let send = |message, position: i32| unsafe {
                SendMessageW(
                    owner,
                    message,
                    None,
                    Some(LPARAM(((15 << 16) + position) as isize)),
                )
            };
            let polish = frame.button_width + 12;
            send(WM_MOUSEMOVE, polish);
            send(WM_LBUTTONDOWN, 10);
            send(WM_LBUTTONUP, polish);
            assert!(receiver.try_recv().is_err());
            for _ in 0..2 {
                send(WM_LBUTTONDOWN, polish);
                send(WM_LBUTTONUP, polish);
            }
            assert_eq!(receiver.try_recv().unwrap(), BadgeClick::Run(Polish));
            assert!(receiver.try_recv().is_err());
            assert_eq!(crate::platform::foreground_window(), foreground);
            crate::platform::hide_native_badge();
        }
        crate::platform::clear_badge_click_handler();
    }
}
