use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    mem::size_of,
    ptr::{null, null_mut},
    sync::atomic::{AtomicU8, Ordering},
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::{
        Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
        Gdi::*,
    },
    UI::{HiDpi::*, WindowsAndMessaging::*},
};

static DPI_AWARENESS: AtomicU8 = AtomicU8::new(0);

pub fn init_dpi() {
    unsafe {
        if SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) != 0 {
            DPI_AWARENESS.store(2, Ordering::Relaxed);
        } else if GetLastError() == ERROR_ACCESS_DENIED {
            DPI_AWARENESS.store(3, Ordering::Relaxed);
        } else if SetProcessDpiAwareness(PROCESS_PER_MONITOR_DPI_AWARE) == 0 {
            DPI_AWARENESS.store(1, Ordering::Relaxed);
        }
    }
}

pub fn dpi_awareness() -> &'static str {
    match DPI_AWARENESS.load(Ordering::Relaxed) {
        2 => "per_monitor_v2",
        3 => "manifest_or_existing",
        1 => "per_monitor_v1",
        _ => "unaware_or_failed",
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Region {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}
impl std::str::FromStr for Region {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        let n: Vec<i32> = s
            .split(',')
            .map(str::parse)
            .collect::<std::result::Result<_, _>>()
            .context("region must be x,y,width,height in physical pixels")?;
        ensure!(
            n.len() == 4 && n[2] > 0 && n[3] > 0,
            "region must be x,y,width,height with positive dimensions"
        );
        Ok(Self {
            x: n[0],
            y: n[1],
            width: n[2] as u32,
            height: n[3] as u32,
        })
    }
}
pub fn desktop() -> Region {
    unsafe {
        Region {
            x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            width: GetSystemMetrics(SM_CXVIRTUALSCREEN) as u32,
            height: GetSystemMetrics(SM_CYVIRTUALSCREEN) as u32,
        }
    }
}
unsafe fn window_rect(hwnd: HWND) -> Option<RECT> {
    let mut bounds: RECT = unsafe { std::mem::zeroed() };
    let dwm_ok = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            (&mut bounds as *mut RECT).cast(),
            size_of::<RECT>() as u32,
        ) >= 0
    };
    if dwm_ok || unsafe { GetWindowRect(hwnd, &mut bounds) } != 0 {
        Some(bounds)
    } else {
        None
    }
}

/// Resolve a visible window once to a fixed desktop rectangle, not a window surface.
pub fn resolve_window(region: &mut Option<Region>, handle: Option<u64>) -> Result<()> {
    let Some(handle) = handle else {
        return Ok(());
    };
    ensure!(region.is_none(), "choose region or window_handle, not both");
    let hwnd = usize::try_from(handle).context("invalid window handle")? as HWND;
    unsafe {
        ensure!(
            !hwnd.is_null()
                && IsWindow(hwnd) != 0
                && IsWindowVisible(hwnd) != 0
                && IsIconic(hwnd) == 0,
            "window is invalid, hidden or minimized"
        );
        let bounds = window_rect(hwnd).context("cannot read window rectangle")?;
        let w = i64::from(bounds.right) - i64::from(bounds.left);
        let h = i64::from(bounds.bottom) - i64::from(bounds.top);
        ensure!(
            w > 0 && h > 0 && w <= 8192 && h <= 8192,
            "invalid window rectangle"
        );
        let selected = Region {
            x: bounds.left,
            y: bounds.top,
            width: w as u32,
            height: h as u32,
        };
        validate(selected)?;
        *region = Some(selected);
    }
    Ok(())
}
pub fn validate(r: Region) -> Result<()> {
    let d = desktop();
    ensure!(
        r.width > 0
            && r.height > 0
            && r.width <= 8192
            && r.height <= 8192
            && u64::from(r.width) * u64::from(r.height) <= 16_777_216,
        "capture must be between 1 and 16 megapixels, at most 8192 per side"
    );
    ensure!(
        r.x >= d.x
            && r.y >= d.y
            && i64::from(r.x) + i64::from(r.width) <= i64::from(d.x) + i64::from(d.width)
            && i64::from(r.y) + i64::from(r.height) <= i64::from(d.y) + i64::from(d.height),
        "capture region lies outside virtual desktop {d:?}"
    );
    Ok(())
}

pub struct Grabber {
    screen: HDC,
    memory: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    pub region: Region,
    cursor: bool,
    cursor_cache: Cell<(isize, i32, i32)>,
}
impl Grabber {
    pub fn new(region: Region, cursor: bool) -> Result<Self> {
        unsafe {
            validate(region)?;
            let screen = GetDC(null_mut());
            ensure!(!screen.is_null(), "GetDC failed: {}", GetLastError());
            let memory = CreateCompatibleDC(screen);
            if memory.is_null() {
                ReleaseDC(null_mut(), screen);
                bail!("CreateCompatibleDC failed")
            }
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = region.width as i32;
            info.bmiHeader.biHeight = -(region.height as i32);
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            info.bmiHeader.biCompression = BI_RGB;
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(screen, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bitmap.is_null() {
                DeleteDC(memory);
                ReleaseDC(null_mut(), screen);
                bail!("CreateDIBSection failed")
            }
            if bits.is_null() {
                DeleteObject(bitmap);
                DeleteDC(memory);
                ReleaseDC(null_mut(), screen);
                bail!("CreateDIBSection returned null pixels");
            }
            let old = SelectObject(memory, bitmap);
            if old.is_null() || old as isize == -1 {
                DeleteObject(bitmap);
                DeleteDC(memory);
                ReleaseDC(null_mut(), screen);
                bail!("SelectObject failed");
            }
            Ok(Self {
                screen,
                memory,
                bitmap,
                old,
                bits: bits.cast(),
                region,
                cursor,
                cursor_cache: Cell::new((0, 0, 0)),
            })
        }
    }
    pub fn rgb(&self) -> Result<Vec<u8>> {
        let mut rgb = Vec::new();
        self.rgb_into(&mut rgb)?;
        Ok(rgb)
    }
    pub fn rgb_into(&self, rgb: &mut Vec<u8>) -> Result<()> {
        unsafe {
            let r = self.region;
            ensure!(
                BitBlt(
                    self.memory,
                    0,
                    0,
                    r.width as i32,
                    r.height as i32,
                    self.screen,
                    r.x,
                    r.y,
                    SRCCOPY | CAPTUREBLT
                ) != 0,
                "BitBlt failed: {}",
                GetLastError()
            );
            if self.cursor {
                let mut ci: CURSORINFO = std::mem::zeroed();
                ci.cbSize = size_of::<CURSORINFO>() as u32;
                if GetCursorInfo(&mut ci) != 0 && ci.flags == CURSOR_SHOWING {
                    let handle = ci.hCursor as isize;
                    let cached = self.cursor_cache.get();
                    let hotspot = if handle == cached.0 {
                        Some((cached.1, cached.2))
                    } else {
                        let mut ii: ICONINFO = std::mem::zeroed();
                        if GetIconInfo(ci.hCursor, &mut ii) != 0 {
                            if !ii.hbmMask.is_null() {
                                DeleteObject(ii.hbmMask);
                            }
                            if !ii.hbmColor.is_null() {
                                DeleteObject(ii.hbmColor);
                            }
                            let spot = (ii.xHotspot as i32, ii.yHotspot as i32);
                            self.cursor_cache.set((handle, spot.0, spot.1));
                            Some(spot)
                        } else {
                            None
                        }
                    };
                    if let Some((hx, hy)) = hotspot {
                        DrawIconEx(
                            self.memory,
                            ci.ptScreenPos.x - r.x - hx,
                            ci.ptScreenPos.y - r.y - hy,
                            ci.hCursor,
                            0,
                            0,
                            0,
                            null_mut(),
                            DI_NORMAL,
                        );
                    }
                }
            }
            ensure!(GdiFlush() != 0, "GdiFlush failed before pixel read");
            let src =
                std::slice::from_raw_parts(self.bits, r.width as usize * r.height as usize * 4);
            rgb.resize(src.len() / 4 * 3, 0);
            for (dst, p) in rgb
                .as_chunks_mut::<3>()
                .0
                .iter_mut()
                .zip(src.as_chunks::<4>().0)
            {
                dst[0] = p[2];
                dst[1] = p[1];
                dst[2] = p[0];
            }
            Ok(())
        }
    }
}
impl Drop for Grabber {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.memory, self.old);
            DeleteObject(self.bitmap);
            DeleteDC(self.memory);
            ReleaseDC(null_mut(), self.screen);
        }
    }
}

#[derive(Serialize)]
pub struct MonitorInfo {
    pub name: String,
    pub region: Region,
    pub primary: bool,
    pub dpi: u32,
    pub scale: f64,
}
pub fn monitors() -> Vec<MonitorInfo> {
    unsafe extern "system" fn cb(m: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> i32 {
        unsafe {
            let mut info: MONITORINFOEXW = std::mem::zeroed();
            info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
            if GetMonitorInfoW(m, (&mut info as *mut MONITORINFOEXW).cast()) != 0 {
                let r = info.monitorInfo.rcMonitor;
                let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
                let dpi = if GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) == 0
                    && dpi_x > 0
                {
                    dpi_x
                } else {
                    96
                };
                let out = &mut *(data as *mut Vec<MonitorInfo>);
                out.push(MonitorInfo {
                    name: String::from_utf16_lossy(&info.szDevice)
                        .trim_end_matches('\0')
                        .into(),
                    region: Region {
                        x: r.left,
                        y: r.top,
                        width: (r.right - r.left) as u32,
                        height: (r.bottom - r.top) as u32,
                    },
                    primary: info.monitorInfo.dwFlags & 1 != 0,
                    dpi,
                    scale: f64::from(dpi) / 96.0,
                });
            }
            1
        }
    }
    let mut out = Vec::new();
    unsafe {
        EnumDisplayMonitors(null_mut(), null(), Some(cb), &mut out as *mut _ as isize);
    }
    out
}
#[derive(Serialize)]
pub struct WindowInfo {
    pub handle: u64,
    pub title: String,
    pub region: Region,
}
pub fn windows() -> Vec<WindowInfo> {
    unsafe extern "system" fn cb(w: HWND, data: LPARAM) -> i32 {
        unsafe {
            if IsWindowVisible(w) == 0 || IsIconic(w) != 0 {
                return 1;
            }
            let mut title = [0u16; 1024];
            let n = GetWindowTextW(w, title.as_mut_ptr(), 1024);
            if n > 0
                && let Some(r) = window_rect(w)
                && r.right > r.left
                && r.bottom > r.top
            {
                (&mut *(data as *mut Vec<WindowInfo>)).push(WindowInfo {
                    handle: w as u64,
                    title: String::from_utf16_lossy(&title[..n as usize]),
                    region: Region {
                        x: r.left,
                        y: r.top,
                        width: (r.right - r.left) as u32,
                        height: (r.bottom - r.top) as u32,
                    },
                });
            }
            1
        }
    }
    let mut out = Vec::new();
    unsafe {
        EnumWindows(Some(cb), &mut out as *mut _ as isize);
    }
    out
}

pub enum RecordingSource {
    Desktop(Grabber),
    Window(crate::window_capture::WindowSource),
}
impl RecordingSource {
    pub fn new(region: Region, cursor: bool, window_surface: Option<u64>) -> Result<Self> {
        match window_surface {
            Some(handle) => Ok(Self::Window(crate::window_capture::WindowSource::new(
                handle, region, cursor,
            )?)),
            None => Ok(Self::Desktop(Grabber::new(region, cursor)?)),
        }
    }
    pub fn name(&self) -> &'static str {
        match self {
            Self::Desktop(_) => "gdi_desktop",
            Self::Window(_) => "wgc_window",
        }
    }
    pub fn rgb_into(&self, rgb: &mut Vec<u8>) -> Result<bool> {
        match self {
            Self::Desktop(source) => source.rgb_into(rgb).map(|()| false),
            Self::Window(source) => source.rgb_into(rgb),
        }
    }
}
