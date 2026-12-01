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
    UI::WindowsAndMessaging::{IsIconic, IsWindow, IsWindowVisible},
};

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
    scratch: Vec<u8>,
}
impl GraphicsCaptureApiHandler for Handler {
    type Flags = (Latest, Region);
    type Error = anyhow::Error;

    fn new(context: Context<Self::Flags>) -> Result<Self> {
        let (latest, expected) = context.flags;
        Ok(Self {
            latest,
            expected,
            scratch: Vec::new(),
        })
    }

    fn on_frame_arrived(&mut self, frame: &mut Frame, _: InternalCaptureControl) -> Result<()> {
        let result: Result<()> = (|| {
            ensure!(
                (frame.width(), frame.height()) == (self.expected.width, self.expected.height),
                "WGC surface dimensions changed or differ from the initial window bounds"
            );
            let data = frame.buffer()?;
            let pixels = data.as_nopadding_buffer(&mut self.scratch);
            let mut lock = self
                .latest
                .lock()
                .map_err(|_| anyhow::anyhow!("WGC frame buffer unavailable"))?;
            lock.generation += 1;
            lock.bgra.clear();
            lock.bgra.extend_from_slice(pixels);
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
            (latest.clone(), expected),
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
