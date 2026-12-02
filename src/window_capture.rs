use crate::capture::Region;
use anyhow::{Context as _, Result, ensure};
use std::{
    cell::{Cell, RefCell},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use windows_capture::{
    capture::{CaptureControl, Context, GraphicsCaptureApiHandler},
    frame::Frame,
    graphics_capture_api::InternalCaptureControl,
    settings::*,
    window::Window,
};
use windows_sys::Win32::{
    Foundation::{HWND, RECT},
    Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
    UI::WindowsAndMessaging::{GetWindowRect, IsIconic, IsWindow, IsWindowVisible},
};

fn window_outer_rect(handle: u64) -> Option<Region> {
    let hwnd = usize::try_from(handle).ok()? as HWND;
    unsafe {
        if hwnd.is_null() || IsWindow(hwnd) == 0 {
            return None;
        }
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect) == 0 {
            return None;
        }
        let width = u32::try_from(i64::from(rect.right) - i64::from(rect.left)).ok()?;
        let height = u32::try_from(i64::from(rect.bottom) - i64::from(rect.top)).ok()?;
        Some(Region {
            x: rect.left,
            y: rect.top,
            width,
            height,
        })
    }
}

fn copy_expected_bgra(
    pixels: &[u8],
    fw: u32,
    fh: u32,
    expected: Region,
    outer: Option<Region>,
    dst: &mut Vec<u8>,
) -> Result<()> {
    if expected.width == 0 || expected.height == 0 {
        dst.clear();
        return Ok(());
    }
    if (fw, fh) == (expected.width, expected.height) {
        let need = expected.width as usize * expected.height as usize * 4;
        ensure!(pixels.len() >= need, "WGC frame buffer truncated");
        dst.clear();
        dst.extend_from_slice(&pixels[..need]);
        return Ok(());
    }
    if let Some(win) = outer
        && (fw, fh) == (win.width, win.height)
        && expected.x >= win.x
        && expected.y >= win.y
        && let (Some(ox), Some(oy)) = (
            u32::try_from(i64::from(expected.x) - i64::from(win.x)).ok(),
            u32::try_from(i64::from(expected.y) - i64::from(win.y)).ok(),
        )
        && ox.saturating_add(expected.width) <= fw
        && oy.saturating_add(expected.height) <= fh
    {
        let src_stride = fw as usize * 4;
        let dst_stride = expected.width as usize * 4;
        let need = (oy as usize + expected.height as usize - 1) * src_stride
            + (ox as usize + expected.width as usize) * 4;
        ensure!(pixels.len() >= need, "WGC cropped frame buffer truncated");
        dst.clear();
        dst.reserve(expected.height as usize * dst_stride);
        for row in oy as usize..oy as usize + expected.height as usize {
            let start = row * src_stride + ox as usize * 4;
            dst.extend_from_slice(&pixels[start..start + dst_stride]);
        }
        return Ok(());
    }
    let win_desc = outer.map_or_else(
        || "none".to_string(),
        |w| format!("{}x{}@{},{}", w.width, w.height, w.x, w.y),
    );
    anyhow::bail!(
        "WGC surface dimensions changed or differ from the initial window bounds (frame={fw}x{fh}, expected={}x{}@{},{}, window={win_desc})",
        expected.width,
        expected.height,
        expected.x,
        expected.y
    );
}

pub fn region(handle: u64) -> Result<Region> {
    let hwnd = usize::try_from(handle)? as HWND;
    unsafe {
        ensure!(
            !hwnd.is_null()
                && IsWindow(hwnd) != 0
                && IsWindowVisible(hwnd) != 0
                && IsIconic(hwnd) == 0,
            "WGC target is invalid, hidden or minimized"
        );
        let mut rect = RECT::default();
        ensure!(
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                (&mut rect as *mut RECT).cast(),
                size_of::<RECT>() as u32
            ) >= 0,
            "cannot query WGC window bounds"
        );
        Ok(Region {
            x: rect.left,
            y: rect.top,
            width: u32::try_from(i64::from(rect.right) - i64::from(rect.left))?,
            height: u32::try_from(i64::from(rect.bottom) - i64::from(rect.top))?,
        })
    }
}

#[derive(Default)]
struct SharedFrame {
    generation: u64,
    bgra: Vec<u8>,
    error: Option<String>,
}
type Latest = Arc<Mutex<SharedFrame>>;
struct Handler {
    latest: Latest,
    expected: Region,
    outer: Option<Region>,
    scratch: Vec<u8>,
}
impl GraphicsCaptureApiHandler for Handler {
    type Flags = (Latest, Region, Option<Region>);
    type Error = anyhow::Error;

    fn new(context: Context<Self::Flags>) -> Result<Self> {
        let (latest, expected, outer) = context.flags;
        Ok(Self {
            latest,
            expected,
            outer,
            scratch: Vec::new(),
        })
    }

    fn on_frame_arrived(&mut self, frame: &mut Frame, _: InternalCaptureControl) -> Result<()> {
        let result: Result<()> = (|| {
            let fw = frame.width();
            let fh = frame.height();
            let data = frame.buffer()?;
            let pixels = data.as_nopadding_buffer(&mut self.scratch);
            let mut lock = self
                .latest
                .lock()
                .map_err(|_| anyhow::anyhow!("WGC frame buffer unavailable"))?;
            copy_expected_bgra(pixels, fw, fh, self.expected, self.outer, &mut lock.bgra)?;
            lock.generation += 1;
            Ok(())
        })();
        if let Err(e) = &result
            && let Ok(mut lock) = self.latest.lock()
        {
            lock.error = Some(format!("{e:#}"));
        }
        result
    }
}

pub struct WindowSource {
    handle: u64,
    expected: Region,
    latest: Latest,
    control: Option<CaptureControl<Handler, anyhow::Error>>,
    last_generation: Cell<u64>,
    scratch_bgra: RefCell<Vec<u8>>,
    cached_rgb: RefCell<Vec<u8>>,
}
impl WindowSource {
    pub fn new(handle: u64, expected: Region, cursor: bool) -> Result<Self> {
        ensure!(
            region(handle)? == expected,
            "WGC window bounds changed before capture"
        );
        let outer = window_outer_rect(handle);
        let latest = Latest::default();
        let settings = Settings::new(
            Window::from_raw_hwnd(usize::try_from(handle)? as HWND),
            if cursor {
                CursorCaptureSettings::WithCursor
            } else {
                CursorCaptureSettings::WithoutCursor
            },
            DrawBorderSettings::Default,
            SecondaryWindowSettings::Default,
            MinimumUpdateIntervalSettings::Default,
            DirtyRegionSettings::Default,
            ColorFormat::Bgra8,
            (latest.clone(), expected, outer),
        );
        let control = Handler::start_free_threaded(settings)
            .map_err(|e| anyhow::anyhow!("WGC window capture initialization failed: {e:?}"))?;
        Ok(Self {
            handle,
            expected,
            latest,
            control: Some(control),
            last_generation: Cell::new(0),
            scratch_bgra: RefCell::new(Vec::new()),
            cached_rgb: RefCell::new(Vec::new()),
        })
    }

    pub fn rgb_into(&self, pixels: &mut Vec<u8>) -> Result<bool> {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            ensure!(
                region(self.handle)? == self.expected,
                "WGC window moved or resized; the original timeline bounds no longer apply"
            );
            if self
                .control
                .as_ref()
                .context("WGC capture unavailable")?
                .is_finished()
            {
                let reason = self.latest.lock().ok().and_then(|s| s.error.clone());
                match reason {
                    Some(err) => anyhow::bail!("WGC session ended: {err}"),
                    None => anyhow::bail!("WGC session ended"),
                }
            }
            let (generation, reused) = {
                let lock = self
                    .latest
                    .lock()
                    .map_err(|_| anyhow::anyhow!("WGC buffer unavailable"))?;
                if lock.generation == 0 {
                    (0, false)
                } else if lock.generation == self.last_generation.get() {
                    (lock.generation, true)
                } else {
                    let mut bgra = self.scratch_bgra.borrow_mut();
                    bgra.clear();
                    bgra.extend_from_slice(&lock.bgra);
                    (lock.generation, false)
                }
            };
            if generation > 0 {
                if !reused {
                    let bgra = self.scratch_bgra.borrow();
                    let mut cached = self.cached_rgb.borrow_mut();
                    cached.resize(bgra.len() / 4 * 3, 0);
                    for (dst, p) in cached
                        .as_chunks_mut::<3>()
                        .0
                        .iter_mut()
                        .zip(bgra.as_chunks::<4>().0)
                    {
                        dst[0] = p[2];
                        dst[1] = p[1];
                        dst[2] = p[0];
                    }
                    self.last_generation.set(generation);
                }
                let cached = self.cached_rgb.borrow();
                pixels.clear();
                pixels.extend_from_slice(&cached);
                return Ok(reused);
            }
            ensure!(
                Instant::now() < deadline,
                "WGC did not provide the first frame within two seconds"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
impl Drop for WindowSource {
    fn drop(&mut self) {
        if let Some(control) = self.control.take() {
            let _ = control.stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_expected_bgra_crops_outer_border_and_reports_mismatch() {
        let expected = Region {
            x: 27,
            y: 20,
            width: 2,
            height: 2,
        };
        let mut dst = Vec::new();
        let exact = vec![1u8; 2 * 2 * 4];
        copy_expected_bgra(&exact, 2, 2, expected, None, &mut dst).unwrap();
        assert_eq!(dst, exact);

        let outer = Region {
            x: 20,
            y: 20,
            width: 16,
            height: 9,
        };
        let mut padded = vec![0u8; 16 * 9 * 4];
        for row in 0..2usize {
            for col in 0..2usize {
                let idx = (row * 16 + (7 + col)) * 4;
                padded[idx..idx + 4].copy_from_slice(&[10, 20, 30, 255]);
            }
        }
        copy_expected_bgra(&padded, 16, 9, expected, Some(outer), &mut dst).unwrap();
        assert_eq!(dst, [10, 20, 30, 255].repeat(4));

        let err = copy_expected_bgra(&padded, 15, 9, expected, Some(outer), &mut dst)
            .unwrap_err()
            .to_string();
        assert!(err.contains("frame=15x9"), "{err}");
        assert!(err.contains("expected=2x2@27,20"), "{err}");
        assert!(err.contains("window=16x9@20,20"), "{err}");
    }
}
