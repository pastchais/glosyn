//! Screen capture (xcap) and monitor geometry.

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use image::RgbaImage;
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
use xcap::Monitor;

#[derive(Clone, Debug)]
pub struct MonitorInfo {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub work_x: i32,
    pub work_y: i32,
    pub work_width: u32,
    pub work_height: u32,
    pub scale: f32,
    pub is_primary: bool,
}

impl MonitorInfo {
    pub fn logical_x(&self) -> f32 {
        self.x as f32 / self.scale.max(0.5)
    }

    pub fn logical_y(&self) -> f32 {
        self.y as f32 / self.scale.max(0.5)
    }

    pub fn logical_width(&self) -> f32 {
        self.width as f32 / self.scale.max(0.5)
    }

    pub fn logical_height(&self) -> f32 {
        self.height as f32 / self.scale.max(0.5)
    }

    pub fn logical_work_x(&self) -> f32 {
        self.work_x as f32 / self.scale.max(0.5)
    }

    pub fn logical_work_y(&self) -> f32 {
        self.work_y as f32 / self.scale.max(0.5)
    }

    pub fn logical_work_width(&self) -> f32 {
        self.work_width as f32 / self.scale.max(0.5)
    }

    pub fn logical_work_height(&self) -> f32 {
        self.work_height as f32 / self.scale.max(0.5)
    }

    pub fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x
            && py >= self.y
            && px < self.x + self.width as i32
            && py < self.y + self.height as i32
    }

    pub fn physical_to_logical(&self, px: i32, py: i32) -> (f32, f32) {
        let scale = self.scale.max(0.5);
        (
            self.logical_x() + (px - self.x) as f32 / scale,
            self.logical_y() + (py - self.y) as f32 / scale,
        )
    }

    pub fn physical_position(&self, pos: gpui_kit::Point<f32>) -> (i32, i32) {
        let scale = self.scale.max(0.5);
        (
            (pos.x * scale).round() as i32,
            (pos.y * scale).round() as i32,
        )
    }
}

#[derive(Clone)]
pub struct Screenshot {
    pub image: RgbaImage,
    pub monitor: MonitorInfo,
}

pub fn cursor_position() -> Option<(i32, i32)> {
    let mut point = POINT::default();
    unsafe { GetCursorPos(&mut point).ok()? };
    Some((point.x, point.y))
}

fn query_work_area(x: i32, y: i32, width: u32, height: u32) -> (i32, i32, u32, u32) {
    let center = POINT {
        x: x + (width as i32) / 2,
        y: y + (height as i32) / 2,
    };
    unsafe {
        let hmon = MonitorFromPoint(center, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            let w = (mi.rcWork.right - mi.rcWork.left).max(1) as u32;
            let h = (mi.rcWork.bottom - mi.rcWork.top).max(1) as u32;
            return (mi.rcWork.left, mi.rcWork.top, w, h);
        }
    }
    (x, y, width, height)
}

fn info(monitor: &Monitor) -> Option<MonitorInfo> {
    let x = monitor.x().ok()?;
    let y = monitor.y().ok()?;
    let width = monitor.width().ok()?;
    let height = monitor.height().ok()?;
    let (work_x, work_y, work_width, work_height) = query_work_area(x, y, width, height);
    Some(MonitorInfo {
        x,
        y,
        width,
        height,
        work_x,
        work_y,
        work_width,
        work_height,
        scale: monitor.scale_factor().ok()?,
        is_primary: monitor.is_primary().unwrap_or(false),
    })
}

fn cached_monitors() -> Option<Vec<MonitorInfo>> {
    static CACHE: OnceLock<Mutex<(Instant, Vec<MonitorInfo>)>> = OnceLock::new();
    let cache =
        CACHE.get_or_init(|| Mutex::new((Instant::now() - Duration::from_secs(10), Vec::new())));
    let started = Instant::now();
    {
        let guard = cache.lock().ok()?;
        if guard.0.elapsed() < Duration::from_millis(500) && !guard.1.is_empty() {
            return Some(guard.1.clone());
        }
    }
    let list: Vec<_> = Monitor::all().ok()?.iter().filter_map(info).collect();
    if list.is_empty() {
        return None;
    }
    let mut guard = cache.lock().ok()?;
    if guard.0 <= started {
        *guard = (started, list);
    }
    Some(guard.1.clone())
}

/// Monitor containing the given physical screen point, falling back to nearest.
pub fn monitor_at_point(px: i32, py: i32) -> Option<MonitorInfo> {
    let monitors = cached_monitors()?;
    monitors
        .iter()
        .find(|m| m.contains(px, py))
        .cloned()
        .or_else(|| nearest_monitor(&monitors, px, py).cloned())
}

fn nearest_monitor(monitors: &[MonitorInfo], px: i32, py: i32) -> Option<&MonitorInfo> {
    monitors.iter().min_by_key(|monitor| {
        let right = monitor.x.saturating_add(monitor.width as i32);
        let bottom = monitor.y.saturating_add(monitor.height as i32);
        let dx = if px < monitor.x {
            i64::from(monitor.x) - i64::from(px)
        } else if px >= right {
            i64::from(px) - i64::from(right - 1)
        } else {
            0
        };
        let dy = if py < monitor.y {
            i64::from(monitor.y) - i64::from(py)
        } else if py >= bottom {
            i64::from(py) - i64::from(bottom - 1)
        } else {
            0
        };
        dx * dx + dy * dy
    })
}

/// Snapshot of all currently detected monitors for diagnostics.
pub fn all_monitors() -> Vec<MonitorInfo> {
    cached_monitors().unwrap_or_default()
}

/// Monitor containing the mouse cursor, falling back to the primary monitor.
pub fn monitor_at_cursor() -> Option<MonitorInfo> {
    let monitors = cached_monitors()?;
    if let Some((cx, cy)) = cursor_position()
        && let Some(found) = monitors.iter().find(|m| m.contains(cx, cy))
    {
        return Some(found.clone());
    }
    monitors
        .iter()
        .find(|m| m.is_primary)
        .cloned()
        .or_else(|| monitors.into_iter().next())
}

/// Capture the whole monitor that currently contains the cursor.
pub fn capture_at_cursor() -> std::result::Result<Screenshot, String> {
    let monitors = Monitor::all().map_err(|err| format!("无法枚举显示器：{err}"))?;
    if monitors.is_empty() {
        return Err("没有找到可用的显示器".to_owned());
    }
    let cursor = cursor_position();
    let mut chosen: Option<&Monitor> = None;
    for monitor in &monitors {
        let (x, y, width, height) = (
            monitor.x().unwrap_or(0),
            monitor.y().unwrap_or(0),
            monitor.width().unwrap_or(0),
            monitor.height().unwrap_or(0),
        );
        if let Some((cx, cy)) = cursor
            && cx >= x
            && cy >= y
            && cx < x + width as i32
            && cy < y + height as i32
        {
            chosen = Some(monitor);
            break;
        }
    }
    let monitor = chosen
        .or_else(|| monitors.iter().find(|m| m.is_primary().unwrap_or(false)))
        .unwrap_or(&monitors[0]);
    let info = info(monitor).ok_or_else(|| "无法读取显示器信息".to_owned())?;
    let image = monitor
        .capture_image()
        .map_err(|err| format!("截图失败：{err}"))?;
    Ok(Screenshot {
        image,
        monitor: info,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_physical_to_logical_with_monitor_origin() {
        let m = MonitorInfo {
            x: 1920,
            y: 0,
            width: 2560,
            height: 1440,
            work_x: 1920,
            work_y: 0,
            work_width: 2560,
            work_height: 1392,
            scale: 2.0,
            is_primary: false,
        };
        assert!(m.contains(2000, 100));
        assert!(!m.contains(1919, 100));
        let (lx, ly) = m.physical_to_logical(2120, 200);
        assert_eq!(lx, 1060.0);
        assert_eq!(ly, 100.0);
        assert_eq!(m.physical_position(gpui_kit::point(lx, ly)), (2120, 200));
        assert_eq!(m.logical_work_height(), 696.0);
    }

    #[test]
    fn outside_points_choose_the_nearest_monitor() {
        let monitor = |x, primary| MonitorInfo {
            x,
            y: 0,
            width: 100,
            height: 100,
            work_x: x,
            work_y: 0,
            work_width: 100,
            work_height: 100,
            scale: 1.0,
            is_primary: primary,
        };
        let monitors = [monitor(0, true), monitor(200, false)];
        assert_eq!(nearest_monitor(&monitors, 155, 50).unwrap().x, 200);
        assert_eq!(nearest_monitor(&monitors, 145, 50).unwrap().x, 0);
    }
}
