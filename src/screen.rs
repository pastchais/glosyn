//! Screen capture (GDI BGRA) and monitor geometry.

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use image::RgbaImage;
use std::mem::MaybeUninit;
use windows::Win32::Foundation::{HINSTANCE, LPARAM, POINT, RECT, S_OK};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleBitmap, CreateCompatibleDC,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, EnumDisplayMonitors, GetDC, GetDIBits, GetDeviceCaps,
    GetMonitorInfoW, LOGPIXELSX, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
use windows::core::BOOL;
use windows::core::HRESULT;
use xcap::Monitor;

/// Four-byte BGRA pixels stored in the existing image buffer type for compatibility.
pub type BgraImage = RgbaImage;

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
    pub image: BgraImage,
    pub monitor: MonitorInfo,
}

type GetDpiForMonitor = unsafe extern "system" fn(
    windows::Win32::Graphics::Gdi::HMONITOR,
    i32,
    *mut u32,
    *mut u32,
) -> HRESULT;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExW(
        library_name: windows::core::PCWSTR,
        file: windows::Win32::Foundation::HANDLE,
        flags: u32,
    ) -> HINSTANCE;
    fn GetProcAddress(
        module: HINSTANCE,
        procedure_name: *const u8,
    ) -> Option<unsafe extern "system" fn()>;
    fn FreeLibrary(module: HINSTANCE) -> BOOL;
}

struct ShcoreModule(HINSTANCE);

impl Drop for ShcoreModule {
    fn drop(&mut self) {
        let _ = unsafe { FreeLibrary(self.0) };
    }
}

fn dpi_query() -> (Option<ShcoreModule>, Option<GetDpiForMonitor>) {
    let library = unsafe {
        LoadLibraryExW(
            windows::core::w!("Shcore.dll"),
            windows::Win32::Foundation::HANDLE::default(),
            0x0000_0800,
        )
    };
    if library.0.is_null() {
        return (None, None);
    }
    let module = ShcoreModule(library);
    let function = unsafe { GetProcAddress(module.0, c"GetDpiForMonitor".as_ptr().cast()) };
    let function = function.map(|function| unsafe {
        std::mem::transmute::<unsafe extern "system" fn(), GetDpiForMonitor>(function)
    });
    (Some(module), function)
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

fn xcap_monitors() -> Option<Vec<MonitorInfo>> {
    let monitors = Monitor::all().ok()?;
    let list = monitors
        .iter()
        .filter_map(|monitor| {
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
        })
        .collect::<Vec<_>>();
    (!list.is_empty()).then_some(list)
}

struct MonitorEnumeration {
    monitors: Vec<MonitorInfo>,
    dpi: Option<GetDpiForMonitor>,
    fallback_dpi: u32,
}

unsafe extern "system" fn collect_monitor(
    handle: windows::Win32::Graphics::Gdi::HMONITOR,
    device: windows::Win32::Graphics::Gdi::HDC,
    _: *mut RECT,
    context: LPARAM,
) -> BOOL {
    let output = unsafe { &mut *(context.0 as *mut MonitorEnumeration) };
    let mut monitor = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(handle, &mut monitor) }.as_bool() {
        return BOOL(1);
    }
    let bounds = monitor.rcMonitor;
    let work = monitor.rcWork;
    let mut x_dpi = output.fallback_dpi;
    let mut y_dpi = output.fallback_dpi;
    if let Some(get_dpi) = output.dpi
        && unsafe { get_dpi(handle, 0, &mut x_dpi, &mut y_dpi) } == S_OK
        && x_dpi > 0
        && y_dpi > 0
    {
        output.monitors.push(MonitorInfo {
            x: bounds.left,
            y: bounds.top,
            width: bounds.right.saturating_sub(bounds.left) as u32,
            height: bounds.bottom.saturating_sub(bounds.top) as u32,
            work_x: work.left,
            work_y: work.top,
            work_width: work.right.saturating_sub(work.left) as u32,
            work_height: work.bottom.saturating_sub(work.top) as u32,
            scale: x_dpi as f32 / 96.0,
            is_primary: monitor.dwFlags & 1 != 0,
        });
        return BOOL(1);
    }
    let dpi = if device.0.is_null() {
        output.fallback_dpi
    } else {
        unsafe { GetDeviceCaps(Some(device), LOGPIXELSX) as u32 }
    };
    output.monitors.push(MonitorInfo {
        x: bounds.left,
        y: bounds.top,
        width: bounds.right.saturating_sub(bounds.left) as u32,
        height: bounds.bottom.saturating_sub(bounds.top) as u32,
        work_x: work.left,
        work_y: work.top,
        work_width: work.right.saturating_sub(work.left) as u32,
        work_height: work.bottom.saturating_sub(work.top) as u32,
        scale: dpi.max(1) as f32 / 96.0,
        is_primary: monitor.dwFlags & 1 != 0,
    });
    BOOL(1)
}

struct ScreenDc(windows::Win32::Graphics::Gdi::HDC);

impl Drop for ScreenDc {
    fn drop(&mut self) {
        unsafe { ReleaseDC(None, self.0) };
    }
}

struct CaptureDc {
    handle: windows::Win32::Graphics::Gdi::HDC,
}

impl Drop for CaptureDc {
    fn drop(&mut self) {
        let _ = unsafe { DeleteDC(self.handle) };
    }
}

struct CaptureBitmap {
    handle: windows::Win32::Graphics::Gdi::HBITMAP,
    dc: windows::Win32::Graphics::Gdi::HDC,
    previous: Option<windows::Win32::Graphics::Gdi::HGDIOBJ>,
}

impl Drop for CaptureBitmap {
    fn drop(&mut self) {
        if let Some(previous) = self.previous {
            unsafe { SelectObject(self.dc, previous) };
        }
        let _ = unsafe { DeleteObject(self.handle.into()) };
    }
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
    let _shcore;
    let (shcore, dpi) = dpi_query();
    _shcore = shcore;
    let device = ScreenDc(unsafe { GetDC(None) });
    if device.0.0.is_null() {
        let list = xcap_monitors()?;
        let mut guard = cache.lock().ok()?;
        *guard = (Instant::now(), list);
        return Some(guard.1.clone());
    }
    let fallback_dpi = unsafe { GetDeviceCaps(Some(device.0), LOGPIXELSX) }.max(1) as u32;
    let mut context = MonitorEnumeration {
        monitors: Vec::new(),
        dpi,
        fallback_dpi,
    };
    let enumerated = unsafe {
        EnumDisplayMonitors(
            Some(device.0),
            None,
            Some(collect_monitor),
            LPARAM(&mut context as *mut MonitorEnumeration as isize),
        )
    }
    .as_bool();
    if !enumerated {
        let list = xcap_monitors()?;
        let mut guard = cache.lock().ok()?;
        *guard = (Instant::now(), list);
        return Some(guard.1.clone());
    }
    let list = context.monitors;
    if list.is_empty() {
        let list = xcap_monitors()?;
        let mut guard = cache.lock().ok()?;
        *guard = (Instant::now(), list);
        return Some(guard.1.clone());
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
    let info = monitor_at_cursor().ok_or_else(|| "无法枚举可用显示器".to_owned())?;
    let image = capture_region(info.x, info.y, info.width, info.height)?;
    Ok(Screenshot {
        image,
        monitor: info,
    })
}

pub fn capture_region(x: i32, y: i32, width: u32, height: u32) -> Result<BgraImage, String> {
    let width_i32 = i32::try_from(width).map_err(|_| "截图宽度超出 Windows 支持范围".to_owned())?;
    let height_i32 =
        i32::try_from(height).map_err(|_| "截图高度超出 Windows 支持范围".to_owned())?;
    let length = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| "截图尺寸过大".to_owned())?;
    if width == 0 || height == 0 {
        return Err("截图区域为空".to_owned());
    }
    let screen = ScreenDc(unsafe { GetDC(None) });
    if screen.0.0.is_null() {
        return Err("无法获取桌面绘图设备".to_owned());
    }
    let dc = CaptureDc {
        handle: unsafe { CreateCompatibleDC(Some(screen.0)) },
    };
    if dc.handle.0.is_null() {
        return Err("无法创建截图设备上下文".to_owned());
    }
    let mut bitmap_info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width_i32,
            biHeight: -height_i32,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let bitmap = unsafe { CreateCompatibleBitmap(screen.0, width_i32, height_i32) };
    if bitmap.0.is_null() {
        return Err("无法创建桌面兼容位图".to_owned());
    }
    let mut bitmap = CaptureBitmap {
        handle: bitmap,
        dc: dc.handle,
        previous: None,
    };
    let previous = unsafe { SelectObject(dc.handle, bitmap.handle.into()) };
    if previous.0.is_null() || previous.0 as isize == -1 {
        return Err("无法选择截图位图".to_owned());
    }
    bitmap.previous = Some(previous);
    if unsafe {
        windows::Win32::Graphics::Gdi::BitBlt(
            dc.handle,
            0,
            0,
            width_i32,
            height_i32,
            Some(screen.0),
            x,
            y,
            SRCCOPY,
        )
    }
    .is_err()
    {
        return Err("桌面区域复制失败".to_owned());
    }
    if unsafe { SelectObject(dc.handle, previous) }.0 != bitmap.handle.0 {
        return Err("无法解除截图位图绑定".to_owned());
    }
    bitmap.previous = None;
    let mut bytes = Vec::<u8>::new();
    bytes
        .try_reserve_exact(length)
        .map_err(|error| format!("无法分配截图缓冲：{error}"))?;
    let pixels = &mut bytes.spare_capacity_mut()[..length];
    let copied = unsafe {
        GetDIBits(
            screen.0,
            bitmap.handle,
            0,
            height,
            Some(pixels.as_mut_ptr().cast()),
            &mut bitmap_info,
            DIB_RGB_COLORS,
        )
    };
    if copied != height_i32 {
        return Err(format!("截图读取不完整：已读取 {copied} / {height} 行"));
    }
    set_alpha_opaque(pixels);
    unsafe { bytes.set_len(length) };
    RgbaImage::from_raw(width, height, bytes).ok_or_else(|| "无法构建 BGRA 截图".to_owned())
}

fn set_alpha_opaque(bytes: &mut [MaybeUninit<u8>]) {
    for pixel in bytes.as_chunks_mut::<4>().0 {
        pixel[3].write(0xff);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_capture_sizes_before_acquiring_the_screen() {
        for (width, height) in [(0, 1), (1, 0), (u32::MAX, 1), (1, u32::MAX)] {
            assert!(capture_region(0, 0, width, height).is_err());
        }
    }

    #[test]
    fn captured_bgra_pixels_receive_opaque_alpha() {
        let mut pixels = [
            MaybeUninit::new(0x10),
            MaybeUninit::new(0x20),
            MaybeUninit::new(0x30),
            MaybeUninit::new(0),
            MaybeUninit::new(0x40),
            MaybeUninit::new(0x50),
            MaybeUninit::new(0x60),
            MaybeUninit::new(0),
        ];
        set_alpha_opaque(&mut pixels);
        let values = pixels.map(|value| unsafe { value.assume_init() });
        assert_eq!(values, [0x10, 0x20, 0x30, 0xff, 0x40, 0x50, 0x60, 0xff]);
    }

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
