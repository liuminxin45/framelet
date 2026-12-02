use anyhow::{Context, Result, ensure};
use gif::{DisposalMethod, Encoder, Frame, Repeat};
use serde::Serialize;
use std::{
    fs::{File, OpenOptions},
    io::BufWriter,
    path::{Path, PathBuf},
    sync::Arc,
};

const EMPTY_COLOR: u32 = 0;

struct ColorMap {
    keys: [u32; 512],
    vals: [u8; 512],
    len: usize,
}
impl Default for ColorMap {
    fn default() -> Self {
        Self {
            keys: [EMPTY_COLOR; 512],
            vals: [0; 512],
            len: 0,
        }
    }
}
impl ColorMap {
    #[inline]
    fn key(p: [u8; 3]) -> u32 {
        0x0100_0000 | (u32::from(p[0]) << 16) | (u32::from(p[1]) << 8) | u32::from(p[2])
    }
    #[inline]
    fn get(&self, p: [u8; 3]) -> Option<u8> {
        let k = Self::key(p);
        let mut slot = (k.wrapping_mul(0x9E37_79B1) >> 23) as usize & 511;
        loop {
            let entry = self.keys[slot];
            if entry == k {
                return Some(self.vals[slot]);
            }
            if entry == EMPTY_COLOR {
                return None;
            }
            slot = (slot + 1) & 511;
        }
    }
    #[inline]
    fn insert(&mut self, p: [u8; 3], val: u8) {
        let k = Self::key(p);
        let mut slot = (k.wrapping_mul(0x9E37_79B1) >> 23) as usize & 511;
        loop {
            let entry = self.keys[slot];
            if entry == EMPTY_COLOR || entry == k {
                if entry == EMPTY_COLOR {
                    self.len += 1;
                }
                self.keys[slot] = k;
                self.vals[slot] = val;
                return;
            }
            slot = (slot + 1) & 511;
        }
    }
    #[inline]
    fn clear(&mut self) {
        if self.len > 0 {
            self.keys.fill(EMPTY_COLOR);
            self.len = 0;
        }
    }
    #[inline]
    fn len(&self) -> usize {
        self.len
    }
}

// Single pending frame: stationary time is merged without retaining a recording in RAM.
pub struct GifWriter {
    enc: Option<Encoder<BufWriter<crate::hash_writer::HashWriter>>>,
    previous: Vec<u8>,
    spare_rgb: Vec<u8>,
    crop: Vec<u8>,
    index_spare: Vec<u8>,
    palette: Vec<u8>,
    palette_map: ColorMap,
    metrics: crate::encode_metrics::Metrics,
    pending: Option<Frame<'static>>,
    width: u16,
    height: u16,
    quality: i32,
    pub frames: u64,
    pub samples: u64,
    pub duration_cs: u64,
    path: PathBuf,
    partial: PathBuf,
    committed: bool,
    limit: u64,
    _lease: crate::file_guard::Lease,
    _work_lease: Option<crate::file_guard::Lease>,
    preserve_partial: bool,
    capture_fps: Option<u32>,
    short_delay_frames: u64,
    merge_identical: bool,
}
impl GifWriter {
    pub fn new(path: &Path, width: u32, height: u32, quality: i32) -> Result<Self> {
        Self::new_in(path, width, height, quality, None)
    }
    pub fn new_in(
        path: &Path,
        width: u32,
        height: u32,
        quality: i32,
        work: Option<&Path>,
    ) -> Result<Self> {
        ensure!(
            width > 0 && height > 0 && width <= 8192 && height <= 8192,
            "invalid GIF dimensions"
        );
        ensure!(
            (1..=30).contains(&quality),
            "quality must be 1 (best) to 30 (fastest)"
        );
        ensure!(!path.exists(), "output already exists: {}", path.display());
        let path = std::path::absolute(path)?;
        let lease = crate::file_guard::Lease::output(&path)?;
        let partial_name = format!(
            "{}.{}-{}.partial",
            path.file_name()
                .context("output requires a filename")?
                .to_string_lossy(),
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        );
        let partial = work.map_or_else(
            || path.with_file_name(&partial_name),
            |p| p.join(&partial_name),
        );
        let work_lease = work
            .map(|_| crate::file_guard::Lease::output(&partial))
            .transpose()?;
        use std::os::windows::fs::OpenOptionsExt;
        let f = OpenOptions::new()
            .write(true)
            .access_mode(
                windows_sys::Win32::Foundation::GENERIC_READ
                    | windows_sys::Win32::Foundation::GENERIC_WRITE
                    | windows_sys::Win32::Storage::FileSystem::DELETE,
            )
            .create_new(true)
            .open(&partial)
            .context("create output (parent directory must exist)")?;
        let initialized = (|| -> Result<_> {
            let mut enc = Encoder::new(
                BufWriter::with_capacity(65536, crate::hash_writer::HashWriter::new(f)?),
                width as u16,
                height as u16,
                &[],
            )?;
            enc.set_repeat(Repeat::Infinite)?;
            Ok(enc)
        })();
        let enc = match initialized {
            Ok(enc) => enc,
            Err(e) => {
                let _ = std::fs::remove_file(&partial);
                return Err(e);
            }
        };
        Ok(Self {
            enc: Some(enc),
            previous: Vec::new(),
            spare_rgb: Vec::new(),
            crop: Vec::new(),
            index_spare: Vec::new(),
            palette: Vec::new(),
            palette_map: Default::default(),
            metrics: Default::default(),
            pending: None,
            width: width as u16,
            height: height as u16,
            quality,
            frames: 0,
            samples: 0,
            duration_cs: 0,
            path,
            partial,
            committed: false,
            limit: 256 * 1024 * 1024,
            _lease: lease,
            _work_lease: work_lease,
            preserve_partial: work.is_some(),
            capture_fps: None,
            short_delay_frames: 0,
            merge_identical: true,
        })
    }
    pub fn take_spare_rgb(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.spare_rgb)
    }
    pub fn estimated_bytes(&self) -> u64 {
        self.enc.as_ref().map_or(0, |enc| {
            enc.get_ref().get_ref().written() + enc.get_ref().buffer().len() as u64
        })
    }
    pub fn capture(&mut self, grab: &crate::capture::RecordingSource) -> Result<Vec<u8>> {
        let began = std::time::Instant::now();
        let mut pixels = std::mem::take(&mut self.spare_rgb);
        let reused = grab.rgb_into(&mut pixels)?;
        self.metrics
            .capture_backend
            .get_or_insert_with(|| grab.name().into());
        self.metrics.reused_window_snapshots += u64::from(reused);
        self.observe_capture(began.elapsed());
        Ok(pixels)
    }
    pub fn observe_capture(&mut self, elapsed: std::time::Duration) {
        self.metrics.source_samples += 1;
        self.metrics.capture_us += crate::encode_metrics::micros(elapsed);
    }
    pub fn observe_transform(&mut self, elapsed: std::time::Duration) {
        self.metrics.transform_us += crate::encode_metrics::micros(elapsed);
    }
    pub fn observe_lateness(&mut self, late: std::time::Duration, period: std::time::Duration) {
        self.metrics.missed_full_periods = self.metrics.missed_full_periods.saturating_add(
            (late.as_nanos() / period.as_nanos().max(1)).min(u64::MAX as u128) as u64,
        );
    }
    fn capture_metrics(&self, duration_ms: u64) -> Option<crate::encode_metrics::Metrics> {
        let mut metrics = self.metrics.clone();
        if duration_ms > 0 && metrics.source_samples > 0 {
            metrics.samples_per_media_second =
                Some(metrics.source_samples as f64 / (duration_ms as f64 / 1000.));
        }
        Some(metrics)
    }
    pub fn prefix_sha256(&mut self) -> Result<String> {
        self.metrics.checkpoint_snapshots += 1;
        self.enc
            .as_ref()
            .context("encoder closed")?
            .get_ref()
            .get_ref()
            .snapshot()
    }
    pub fn set_limit(&mut self, bytes: u64) {
        self.limit = bytes;
    }
    pub fn set_merge_identical(&mut self, merge: bool) {
        self.merge_identical = merge;
        self.metrics.merge_identical = Some(merge);
    }
    pub fn set_capture_fps(&mut self, fps: u32) {
        self.capture_fps = Some(fps);
        self.metrics.target_fps = Some(fps);
    }
    fn playback(&self) -> Option<PlaybackInfo> {
        (self.capture_fps.is_some() || self.short_delay_frames > 0).then_some(PlaybackInfo {
            requested_capture_fps: self.capture_fps,
            gif_delay_unit_ms: 10,
            short_delay_frames: self.short_delay_frames,
            browser_timing_warning: self.short_delay_frames > 0,
        })
    }
    pub fn partial_path(&self) -> &Path {
        &self.partial
    }
    pub fn snapshot_stats(&self, bytes: u64) -> Stats {
        Stats {
            output: self.path.clone(),
            width: self.width,
            height: self.height,
            frames: self.frames,
            samples: self.samples,
            duration_ms: self.duration_cs * 10,
            bytes,
            timeline: None,
            manifest: None,
            warnings: vec![],
            playback: self.playback(),
            capture_metrics: self.capture_metrics(self.duration_cs * 10),
        }
    }
    pub fn checkpoint(&mut self) -> Result<u64> {
        use std::io::Write;
        self.flush()?;
        let out = self
            .enc
            .as_mut()
            .context("GIF encoder is closed")?
            .get_mut();
        out.flush()?;
        out.get_ref().file.sync_all()?;
        let bytes = out.get_ref().file.metadata()?.len();
        ensure!(bytes <= self.limit, ByteBudgetExceeded);
        Ok(bytes)
    }
    fn flush(&mut self) -> Result<()> {
        let began = std::time::Instant::now();
        if let Some(frame) = self.pending.take() {
            if frame.delay <= 1 {
                self.short_delay_frames += 1;
            }
            self.enc
                .as_mut()
                .context("GIF encoder is closed")?
                .write_frame(&frame)?;
            ensure!(self.estimated_bytes() <= self.limit, ByteBudgetExceeded);
            self.frames += 1;
            if let std::borrow::Cow::Owned(buffer) = frame.buffer {
                self.index_spare = buffer;
            }
        }
        self.metrics.lzw_write_us += crate::encode_metrics::micros(began.elapsed());
        Ok(())
    }
    pub fn push(&mut self, rgb: Vec<u8>, delay: u16) -> Result<()> {
        let began = std::time::Instant::now();
        let result = self.push_inner(rgb, delay);
        self.metrics.encode_pipeline_us += crate::encode_metrics::micros(began.elapsed());
        result
    }
    fn push_inner(&mut self, rgb: Vec<u8>, delay: u16) -> Result<()> {
        ensure!(
            rgb.len() == self.width as usize * self.height as usize * 3,
            "pixel buffer length mismatch"
        );
        ensure!(delay > 0, "GIF delay must be positive");
        self.samples += 1;
        self.duration_cs += u64::from(delay);
        let rect = bounds(
            &self.previous,
            &rgb,
            self.width as usize,
            self.height as usize,
        );
        let (x, y, w, h) = match rect {
            None if self.merge_identical
                && self
                    .pending
                    .as_ref()
                    .is_some_and(|f| u32::from(f.delay) + u32::from(delay) <= 65535) =>
            {
                self.pending
                    .as_mut()
                    .context("missing pending GIF frame")?
                    .delay += delay;
                self.metrics.merged_samples += 1;
                self.spare_rgb = rgb;
                return Ok(());
            }
            None if !self.merge_identical && !self.previous.is_empty() => {
                self.flush()?;
                self.pending = Some(Frame {
                    width: 1,
                    height: 1,
                    delay,
                    dispose: DisposalMethod::Keep,
                    transparent: Some(0),
                    palette: Some(vec![0, 0, 0, 0, 0, 0]),
                    buffer: std::borrow::Cow::Owned(vec![0]),
                    ..Frame::default()
                });
                self.spare_rgb = rgb;
                return Ok(());
            }
            None => (0, 0, 1, 1),
            Some(rect) => rect,
        };
        self.flush()?;
        let began = std::time::Instant::now();
        let mut frame = if !self.previous.is_empty()
            && let Some(transparent) = self.quantize_transparent(x, y, w as u16, h as u16, &rgb)
        {
            transparent
        } else {
            let mut crop = std::mem::take(&mut self.crop);
            crop.clear();
            crop.reserve(w * h * 3);
            for row in y..y + h {
                crop.extend_from_slice(
                    &rgb[(row * self.width as usize + x) * 3
                        ..(row * self.width as usize + x + w) * 3],
                );
            }
            let frame = self.quantize(w as u16, h as u16, &crop);
            self.crop = crop;
            frame
        };
        self.metrics.quantize_us += crate::encode_metrics::micros(began.elapsed());
        frame.left = x as u16;
        frame.top = y as u16;
        frame.delay = delay;
        frame.dispose = DisposalMethod::Keep;
        self.pending = Some(frame);
        self.spare_rgb = std::mem::replace(&mut self.previous, rgb);
        Ok(())
    }
    fn quantize_transparent(
        &mut self,
        x: usize,
        y: usize,
        w: u16,
        h: u16,
        rgb: &[u8],
    ) -> Option<Frame<'static>> {
        let total = usize::from(w) * usize::from(h);
        if total < 4 {
            return None;
        }
        let stride = usize::from(self.width);
        let mut unchanged = 0usize;
        for row in y..y + usize::from(h) {
            let start = (row * stride + x) * 3;
            let end = start + usize::from(w) * 3;
            for (cur, prev) in rgb[start..end]
                .as_chunks::<3>()
                .0
                .iter()
                .zip(self.previous[start..end].as_chunks::<3>().0)
            {
                if cur == prev {
                    unchanged += 1;
                }
            }
        }
        if unchanged == 0 || unchanged * 8 < total {
            return None;
        }
        let mut indices = std::mem::take(&mut self.index_spare);
        indices.clear();
        indices.reserve(total);
        let mut palette = Vec::with_capacity(256 * 3);
        palette.extend_from_slice(&[0, 0, 0]);
        let mut map = ColorMap::default();
        for row in y..y + usize::from(h) {
            let start = (row * stride + x) * 3;
            let end = start + usize::from(w) * 3;
            for (cur, prev) in rgb[start..end]
                .as_chunks::<3>()
                .0
                .iter()
                .zip(self.previous[start..end].as_chunks::<3>().0)
            {
                if cur == prev {
                    indices.push(0);
                } else if let Some(index) = map.get(*cur) {
                    indices.push(index);
                } else {
                    if map.len() == 255 {
                        self.index_spare = indices;
                        return None;
                    }
                    let index = (map.len() + 1) as u8;
                    map.insert(*cur, index);
                    palette.extend_from_slice(cur);
                    indices.push(index);
                }
            }
        }
        self.metrics.exact_palette_frames += 1;
        Some(Frame::from_palette_pixels(w, h, indices, palette, Some(0)))
    }
    fn quantize(&mut self, w: u16, h: u16, rgb: &[u8]) -> Frame<'static> {
        let mut indices = std::mem::take(&mut self.index_spare);
        indices.clear();
        indices.reserve(rgb.len() / 3);
        let mut missing = false;
        for pixel in rgb.as_chunks::<3>().0 {
            if let Some(index) = self.palette_map.get(*pixel) {
                indices.push(index);
            } else {
                missing = true;
                break;
            }
        }
        if missing {
            self.palette.clear();
            self.palette_map.clear();
            indices.clear();
            for pixel in rgb.as_chunks::<3>().0 {
                let index = if let Some(index) = self.palette_map.get(*pixel) {
                    index
                } else {
                    if self.palette_map.len() == 256 {
                        self.palette.clear();
                        self.palette_map.clear();
                        self.index_spare = indices;
                        self.metrics.quantized_frames += 1;
                        return Frame::from_rgb_speed(w, h, rgb, self.quality);
                    }
                    let index = self.palette_map.len() as u8;
                    self.palette_map.insert(*pixel, index);
                    self.palette.extend_from_slice(pixel);
                    index
                };
                indices.push(index);
            }
        }
        self.metrics.exact_palette_frames += 1;
        Frame::from_palette_pixels(w, h, indices, self.palette.clone(), None)
    }
    fn finalize_file(&mut self) -> Result<Stats> {
        ensure!(self.samples > 0, "recording contains no frames");
        self.flush()?;
        let enc = self.enc.take().context("GIF encoder already finalized")?;
        let mut writer = enc.into_inner()?;
        use std::io::Write;
        writer.flush()?;
        writer.get_ref().file.sync_all()?;
        let final_bytes = writer.get_ref().file.metadata()?.len();
        ensure!(final_bytes <= self.limit, ByteBudgetExceeded);
        // Handle-based publication never replaces an existing user file.
        crate::storage::publish_file(&writer.get_ref().file, &self.path)?;
        self.committed = true;
        drop(writer);
        Ok(Stats {
            output: self.path.clone(),
            width: self.width,
            height: self.height,
            frames: self.frames,
            samples: self.samples,
            duration_ms: self.duration_cs * 10,
            bytes: final_bytes,
            timeline: None,
            manifest: None,
            warnings: Vec::new(),
            playback: self.playback(),
            capture_metrics: self.capture_metrics(self.duration_cs * 10),
        })
    }
    pub(crate) fn finish_media(self) -> Result<Stats> {
        self.finish()
    }
    pub fn finish(mut self) -> Result<Stats> {
        let finalize = std::time::Instant::now();
        let mut stats = self.finalize_file()?;
        self.metrics.finalize_us = crate::encode_metrics::micros(finalize.elapsed());
        stats.capture_metrics = self.capture_metrics(stats.duration_ms);
        Ok(stats)
    }
}
impl Drop for GifWriter {
    fn drop(&mut self) {
        if !self.committed {
            self.enc.take();
            if !self.preserve_partial || self.samples == 0 {
                let _ = std::fs::remove_file(&self.partial);
            }
        }
    }
}
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct Stats {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capture_metrics: Option<crate::encode_metrics::Metrics>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playback: Option<PlaybackInfo>,
    pub output: PathBuf,
    pub width: u16,
    pub height: u16,
    pub frames: u64,
    pub samples: u64,
    pub duration_ms: u64,
    pub bytes: u64,
    pub timeline: Option<PathBuf>,
    pub manifest: Option<PathBuf>,
    pub warnings: Vec<String>,
}
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct PlaybackInfo {
    pub requested_capture_fps: Option<u32>,
    pub gif_delay_unit_ms: u32,
    pub short_delay_frames: u64,
    /// Chromium stretches <=10ms GIF delays to 100ms. This is informational, not trace loss.
    pub browser_timing_warning: bool,
}
fn bounds(a: &[u8], b: &[u8], w: usize, h: usize) -> Option<(usize, usize, usize, usize)> {
    if a.len() != b.len() {
        return Some((0, 0, w, h));
    }
    let stride = w * 3;
    let Some(miny) = (0..h).find(|&y| {
        let row = y * stride;
        a[row..row + stride] != b[row..row + stride]
    }) else {
        return None;
    };
    let maxy = (miny..h)
        .rfind(|&y| {
            let row = y * stride;
            a[row..row + stride] != b[row..row + stride]
        })
        .unwrap_or(miny);
    let (mut minx, mut maxx) = (w, 0usize);
    for y in miny..=maxy {
        let row = y * stride;
        let a_row = &a[row..row + stride];
        let b_row = &b[row..row + stride];
        if a_row == b_row {
            continue;
        }
        for x in 0..minx {
            let i = x * 3;
            if a_row[i..i + 3] != b_row[i..i + 3] {
                minx = x;
                break;
            }
        }
        for x in (maxx.max(minx)..w).rev() {
            let i = x * 3;
            if a_row[i..i + 3] != b_row[i..i + 3] {
                maxx = x;
                break;
            }
        }
        if minx == 0 && maxx + 1 == w {
            break;
        }
    }
    Some((minx, miny, maxx - minx + 1, maxy - miny + 1))
}

pub fn screenshot(path: &Path, width: u32, height: u32, rgb: &[u8]) -> Result<serde_json::Value> {
    ensure!(
        width > 0 && height > 0 && u64::from(width) * u64::from(height) <= 16_777_216,
        "PNG exceeds 16 MP budget"
    );
    ensure!(
        rgb.len() == width as usize * height as usize * 3,
        "pixel buffer length mismatch"
    );
    let path = std::path::absolute(path)?;
    ensure!(!path.exists(), "output already exists");
    let mut stage = crate::storage::StagedFile::new(&path)?;
    {
        let mut enc = png::Encoder::new(&mut stage.file, width, height);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header()?;
        writer.write_image_data(rgb)?;
        writer.finish()?;
    }
    let warnings = stage.publish(&path)?;
    Ok(
        serde_json::json!({"output":path,"width":width,"height":height,"bytes":std::fs::metadata(&path)?.len(),"warnings":warnings}),
    )
}

#[derive(Serialize)]
pub struct EditResult {
    #[serde(flatten)]
    pub stats: Stats,
    pub work: crate::frames::DecodeStats,
    pub compression_color_bits_per_channel: u8,
}
#[derive(Clone, Copy, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditRange {
    pub start: f64,
    pub end: f64,
}
#[derive(Clone, Copy)]
pub struct EditOptions<'a> {
    pub start: f64,
    pub end: Option<f64>,
    pub speed: f64,
    pub ranges: &'a [EditRange],
    pub crop: Option<crate::capture::Region>,
    pub masks: &'a [crate::capture::Region],
    pub highlight_clicks: bool,
    pub max_bytes: Option<u64>,
    pub merge_identical: bool,
    pub auto_compress: bool,
}

pub fn edit(
    input: &Path,
    output: &Path,
    start: f64,
    end: Option<f64>,
    speed: f64,
) -> Result<EditResult> {
    edit_advanced(
        input,
        output,
        EditOptions {
            start,
            end,
            speed,
            ranges: &[],
            crop: None,
            masks: &[],
            highlight_clicks: false,
            max_bytes: None,
            merge_identical: true,
            auto_compress: false,
        },
    )
}

struct CachedFrame {
    at: u64,
    delay_ms: u64,
    w: u32,
    h: u32,
    rgb: Vec<u8>,
}
struct CachedEditFrames {
    frames: Vec<CachedFrame>,
    bytes: usize,
    overflowed: bool,
    complete: bool,
    last_seen_end: f64,
    work: crate::frames::DecodeStats,
}
const EDIT_CACHE_BUDGET: usize = 64 * 1024 * 1024;
struct EditContext<'a> {
    input: &'a Path,
    output: &'a Path,
    width: u32,
    height: u32,
    source_timeline: Option<&'a crate::timeline::Data>,
    cache: Option<&'a mut CachedEditFrames>,
}

pub fn edit_advanced(input: &Path, output: &Path, options: EditOptions<'_>) -> Result<EditResult> {
    ensure!(
        !options.auto_compress || options.max_bytes.is_some(),
        "auto_compress requires max_bytes"
    );
    let _lease = crate::file_guard::Lease::input(input)?;
    let header = gif::DecodeOptions::new().read_info(File::open(input)?)?;
    let (width, height) = (u32::from(header.width()), u32::from(header.height()));
    let source_timeline = crate::timeline::load(input)?;
    let mut cache = options.auto_compress.then(|| CachedEditFrames {
        frames: Vec::new(),
        bytes: 0,
        overflowed: false,
        complete: false,
        last_seen_end: 0.0,
        work: crate::frames::DecodeStats::default(),
    });
    for bits in [8, 4, 2] {
        let ctx = EditContext {
            input,
            output,
            width,
            height,
            source_timeline: source_timeline.as_ref(),
            cache: cache.as_mut(),
        };
        match edit_attempt(ctx, options, bits) {
            Err(error)
                if options.auto_compress
                    && bits > 2
                    && error.downcast_ref::<ByteBudgetExceeded>().is_some() => {}
            result => return result,
        }
    }
    unreachable!("final compression attempt always returns")
}

#[derive(Debug)]
struct ByteBudgetExceeded;
impl std::fmt::Display for ByteBudgetExceeded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GIF exceeds output byte budget; unfinished output discarded")
    }
}
impl std::error::Error for ByteBudgetExceeded {}

fn edit_attempt(
    ctx: EditContext<'_>,
    options: EditOptions<'_>,
    color_bits: u8,
) -> Result<EditResult> {
    let EditContext {
        input,
        output,
        width,
        height,
        source_timeline,
        mut cache,
    } = ctx;
    let EditOptions {
        start,
        end,
        speed,
        ranges,
        crop,
        masks,
        highlight_clicks,
        max_bytes,
        merge_identical,
        auto_compress: _,
    } = options;
    ensure!(
        speed.is_finite()
            && (0.01..=100.0).contains(&speed)
            && start.is_finite()
            && start >= 0.0
            && end.is_none_or(|e| e.is_finite() && e > start),
        "invalid trim range or speed"
    );
    ensure!(
        !output.exists(),
        "output already exists: {}",
        output.display()
    );
    ensure!(
        ranges.len() <= 64 && masks.len() <= 32,
        "at most 64 ranges and 32 masks"
    );
    ensure!(
        ranges.is_empty() || (start == 0.0 && end.is_none()),
        "ranges cannot be combined with start/end"
    );
    ensure!(
        max_bytes.is_none_or(|n| (1..=268_435_456).contains(&n)),
        "max_bytes must be 1..268435456"
    );
    let explicit_ranges = !ranges.is_empty();
    let ranges: Vec<(f64, f64)> = if ranges.is_empty() {
        vec![(start, end.unwrap_or(f64::INFINITY))]
    } else {
        ranges.iter().map(|r| (r.start, r.end)).collect()
    };
    ensure!(
        ranges.iter().all(|(a, b)| a.is_finite()
            && *a >= 0.0
            && *b > *a
            && (!explicit_ranges || (b * 1_000_000.0).round() > (a * 1_000_000.0).round())
            && (b.is_finite() || (!explicit_ranges && ranges.len() == 1)))
            && ranges.windows(2).all(|w| w[0].1 <= w[1].0),
        "ranges must be ordered, non-overlapping and finite"
    );
    let valid = |r: &crate::capture::Region| {
        r.x >= 0
            && r.y >= 0
            && r.width > 0
            && r.height > 0
            && r.x as u64 + r.width as u64 <= width as u64
            && r.y as u64 + r.height as u64 <= height as u64
    };
    ensure!(
        crop.as_ref().is_none_or(valid) && masks.iter().all(valid),
        "crop and masks must fit the source image"
    );
    ensure!(
        !highlight_clicks || source_timeline.is_some(),
        "click highlighting requires a recorded input timeline"
    );
    if let Some(data) = source_timeline {
        ensure!(
            masks.is_empty() || data.warnings.len() < 63,
            "timeline warning limit prevents safe redaction"
        );
        if let Some(r) = crop {
            ensure!(
                data.region.x.checked_add(r.x).is_some()
                    && data.region.y.checked_add(r.y).is_some(),
                "crop coordinate overflow"
            );
        }
    }
    if crop.is_some()
        && source_timeline
            .as_ref()
            .is_some_and(|d| d.region.width != width || d.region.height != height)
    {
        anyhow::bail!(
            "cropping scaled recordings with a timeline is not supported; source pixel mapping is not exact"
        );
    }
    let mut clicks = Vec::new();
    if highlight_clicks {
        let data = source_timeline.as_ref().context("missing input timeline")?;
        for e in &data.events {
            if e.device != crate::timeline::Device::Mouse || ![513, 516, 519, 523].contains(&e.kind)
            {
                continue;
            }
            let (Some(t), Some([x, y])) = (e.media_us, e.point) else {
                continue;
            };
            let gx = (x as u64 * width as u64 / data.region.width as u64) as i32;
            let gy = (y as u64 * height as u64 / data.region.height as u64) as i32;
            if !ranges
                .iter()
                .any(|(a, b)| (t as f64) / 1e6 >= *a && (t as f64) / 1e6 < *b)
            {
                continue;
            }
            if masks.iter().any(|r| {
                gx >= r.x
                    && gy >= r.y
                    && i64::from(gx) < i64::from(r.x) + i64::from(r.width)
                    && i64::from(gy) < i64::from(r.y) + i64::from(r.height)
            }) {
                continue;
            }
            let (ox, oy) = crop.map_or((0, 0), |r| (r.x, r.y));
            let (ow, oh) = crop.map_or((width, height), |r| (r.width, r.height));
            if gx < ox || gy < oy || gx - ox >= ow as i32 || gy - oy >= oh as i32 {
                continue;
            }
            clicks.push((t, gx - ox, gy - oy));
            ensure!(clicks.len() <= 4096, "click highlight limit is 4096");
        }
        clicks.sort_unstable_by_key(|v| v.0);
    }
    let _pending = if source_timeline.is_some() {
        Some(crate::transaction::begin(output)?)
    } else {
        None
    };
    if source_timeline.is_some() {
        crate::timeline::available(output)?;
    }
    let mut spans = Vec::new();
    let mut writer: Option<GifWriter> = None;
    let mut timing_error = 0.0;
    let mut output_cs = 0u64;
    let replay_cached = cache
        .as_deref()
        .is_some_and(|c| c.complete && !c.overflowed);
    let mut last_seen_end = if replay_cached {
        cache.as_deref().map_or(0.0, |c| c.last_seen_end)
    } else {
        0.0
    };
    let work = {
        let mut process_frame =
            |at: u64, delay_ms: u64, w: u32, h: u32, rgb: &[u8]| -> Result<bool> {
                let time = at as f64 / 1000.0;
                let next = (at + delay_ms) as f64 / 1000.0;
                last_seen_end = next;
                for &(start, end) in &ranges {
                    let lo = (time.max(start) * 1e6).round() as u64;
                    let hi = (next.min(end) * 1e6).round() as u64;
                    if hi <= lo {
                        continue;
                    }
                    let first = clicks.partition_point(|c| c.0.saturating_add(350_000) <= lo);
                    let last = clicks.partition_point(|c| c.0 < hi);
                    let relevant = &clicks[first..last];
                    let mut cuts = vec![lo, hi];
                    for &(t, _, _) in relevant {
                        if t > lo && t < hi {
                            cuts.push(t);
                        }
                        let stop = t.saturating_add(350_000);
                        if stop > lo && stop < hi {
                            cuts.push(stop);
                        }
                    }
                    cuts.sort_unstable();
                    cuts.dedup();
                    for bounds in cuts.windows(2) {
                        let (src_start, src_end) = (bounds[0], bounds[1]);
                        let included = (src_end - src_start) as f64 / 1e6;
                        let desired = included / speed * 100.0 + timing_error;
                        let mut delay = desired.round().max(1.0) as u64;
                        timing_error = desired - delay as f64;
                        output_cs += delay;
                        ensure!(
                            output_cs <= 360_000,
                            "edited GIF exceeds 1 hour duration budget"
                        );
                        if writer.is_none() {
                            let r = crop.unwrap_or(crate::capture::Region {
                                x: 0,
                                y: 0,
                                width: w,
                                height: h,
                            });
                            writer = Some(GifWriter::new(output, r.width, r.height, 10)?);
                            writer
                                .as_mut()
                                .context("writer missing")?
                                .set_merge_identical(merge_identical);
                            if let Some(limit) = max_bytes {
                                writer.as_mut().context("editor missing")?.set_limit(limit);
                            }
                        }
                        let mut pixels = rgb.to_vec();
                        if color_bits < 8 {
                            let levels = (1u16 << color_bits) - 1;
                            for channel in &mut pixels {
                                let level = (u16::from(*channel) * levels + 127) / 255;
                                *channel = (level * 255 / levels) as u8;
                            }
                        }
                        for mask in masks {
                            for y in mask.y as usize..mask.y as usize + mask.height as usize {
                                let i = (y * w as usize + mask.x as usize) * 3;
                                pixels[i..i + mask.width as usize * 3].fill(24);
                            }
                        }
                        if let Some(r) = crop {
                            let mut clipped =
                                Vec::with_capacity(r.width as usize * r.height as usize * 3);
                            for y in r.y as usize..r.y as usize + r.height as usize {
                                let i = (y * w as usize + r.x as usize) * 3;
                                clipped.extend_from_slice(&pixels[i..i + r.width as usize * 3]);
                            }
                            pixels = clipped;
                        }
                        let mid = src_start + (src_end - src_start) / 2;
                        let (ow, oh) = crop.map_or((width, height), |r| (r.width, r.height));
                        let (ox, oy) = crop.map_or((0, 0), |r| (r.x, r.y));
                        for &(t, x, y) in relevant {
                            if t > mid || mid >= t.saturating_add(350_000) {
                                continue;
                            }
                            for dy in -10i32..=10 {
                                for dx in -10i32..=10 {
                                    let dist = dx * dx + dy * dy;
                                    let (px, py) = (x + dx, y + dy);
                                    if !(64..=100).contains(&dist)
                                        || px < 0
                                        || py < 0
                                        || px >= ow as i32
                                        || py >= oh as i32
                                    {
                                        continue;
                                    }
                                    let (sx, sy) = (px + ox, py + oy);
                                    if masks.iter().any(|r| {
                                        sx >= r.x
                                            && sy >= r.y
                                            && i64::from(sx) < i64::from(r.x) + i64::from(r.width)
                                            && i64::from(sy) < i64::from(r.y) + i64::from(r.height)
                                    }) {
                                        continue;
                                    }
                                    let i = (py as usize * ow as usize + px as usize) * 3;
                                    pixels[i..i + 3].copy_from_slice(&[255, 80, 40]);
                                }
                            }
                        }
                        while delay > 0 {
                            let part = delay.min(65535);
                            let w = writer.as_mut().context("GIF editor not initialized")?;
                            let out_start = w.duration_cs * 10_000;
                            let frame = if delay <= 65535 {
                                std::mem::take(&mut pixels)
                            } else {
                                pixels.clone()
                            };
                            w.push(frame, part as u16)?;
                            // Split long holds while preserving the exact rounded output duration.
                            let total = desired.round().max(1.0) as u64;
                            let consumed = total - delay;
                            spans.push((
                                src_start + (src_end - src_start) * consumed / total,
                                src_start + (src_end - src_start) * (consumed + part) / total,
                                out_start,
                                w.duration_cs * 10_000,
                                w.frames,
                            ));
                            delay -= part;
                        }
                    }
                }
                Ok(next < ranges.last().map_or(0.0, |r| r.1))
            };
        if replay_cached {
            let c = cache.as_ref().context("missing edit frame cache")?;
            for f in &c.frames {
                if !process_frame(f.at, f.delay_ms, f.w, f.h, &f.rgb)? {
                    break;
                }
            }
            crate::frames::DecodeStats {
                decoded_frames: c.work.decoded_frames,
                converted_frames: c.work.converted_frames,
                composited_pixels: c.work.composited_pixels,
            }
        } else {
            if let Some(c) = cache.as_deref_mut()
                && !c.overflowed
            {
                c.frames.clear();
                c.bytes = 0;
                c.complete = false;
            }
            let scan_result = {
                let mut populate = cache.as_deref_mut().filter(|c| !c.overflowed);
                crate::frames::scan(
                    input,
                    |_, at, delay, _, _| {
                        ranges.iter().any(|(start, end)| {
                            (at + delay) as f64 / 1000. > *start && (at as f64 / 1000.) < *end
                        })
                    },
                    |_, at, delay_ms, w, h, rgb| {
                        if let Some(c) = populate.as_deref_mut() {
                            c.last_seen_end = (at + delay_ms) as f64 / 1000.0;
                            if !rgb.is_empty() {
                                if c.bytes.saturating_add(rgb.len()) <= EDIT_CACHE_BUDGET {
                                    c.bytes += rgb.len();
                                    c.frames.push(CachedFrame {
                                        at,
                                        delay_ms,
                                        w,
                                        h,
                                        rgb: rgb.to_vec(),
                                    });
                                } else {
                                    c.overflowed = true;
                                    c.frames.clear();
                                    c.bytes = 0;
                                }
                            }
                        }
                        process_frame(at, delay_ms, w, h, rgb)
                    },
                )
            };
            let work = match scan_result {
                Ok(work) => work,
                Err(err) => {
                    if let Some(c) = cache.as_deref_mut() {
                        c.frames.clear();
                        c.bytes = 0;
                        c.complete = false;
                    }
                    return Err(err);
                }
            };
            if let Some(c) = cache.as_deref_mut().filter(|c| !c.overflowed) {
                c.complete = true;
                c.work = crate::frames::DecodeStats {
                    decoded_frames: work.decoded_frames,
                    converted_frames: work.converted_frames,
                    composited_pixels: work.composited_pixels,
                };
            }
            work
        }
    };
    ensure!(
        !explicit_ranges || ranges.last().is_some_and(|r| r.1 <= last_seen_end),
        "edit range exceeds source duration"
    );
    let mut stats = writer.context("trim range contains no frames")?.finish()?;
    if let Some(data) = source_timeline {
        // A random-ID/remapping failure after media publication must not hide saved output.
        match crate::runtime::guard("timeline.edit.remap", || {
            let mut data = crate::timeline::remap(data.clone(), &spans, &stats)?;
            crate::timeline::transform_coordinates(&mut data, crop, masks)?;
            Ok(data)
        }) {
            Ok(data) => {
                stats.warnings.extend(data.warnings.iter().cloned());
                match crate::timeline::publish(output, &data) {
                    Ok(p) => stats.timeline = Some(p),
                    Err(e) => {
                        crate::runtime::report("timeline.edit.publish", &e);
                        stats
                            .warnings
                            .push(format!("GIF saved; timeline publication failed: {e}"));
                    }
                }
            }
            Err(e) => {
                crate::runtime::report("timeline.edit.remap", &e);
                stats
                    .warnings
                    .push(format!("GIF saved; timeline remapping failed: {e}"));
            }
        }
    }
    if stats.timeline.is_some() {
        match crate::transaction::complete(output) {
            Ok(p) => stats.manifest = Some(p),
            Err(e) => {
                crate::runtime::report("transaction.edit", &e);
                stats
                    .warnings
                    .push(format!("edit saved; transaction incomplete: {e}"));
            }
        }
    }
    Ok(EditResult {
        stats,
        work,
        compression_color_bits_per_channel: color_bits,
    })
}
pub fn inspect(input: &Path) -> Result<serde_json::Value> {
    Ok(inventory(input)?.0.clone())
}
pub(crate) fn inventory(input: &Path) -> Result<Arc<(serde_json::Value, Vec<(u64, u64)>)>> {
    crate::review_cache::get(input, &[input.to_path_buf()], || {
        let value = inventory_uncached(input)?;
        let bytes = value.1.capacity() * 16 + 1024;
        Ok((value, bytes))
    })
}
fn inventory_uncached(input: &Path) -> Result<(serde_json::Value, Vec<(u64, u64)>)> {
    let _lease = crate::file_guard::Lease::input(input)?;
    ensure!(
        std::fs::metadata(input)?.len() <= 512 * 1024 * 1024,
        "GIF exceeds 512 MiB input budget"
    );
    let started = std::time::Instant::now();
    let mut options = gif::DecodeOptions::new();
    options.skip_frame_decoding(true);
    options.set_memory_limit(gif::MemoryLimit::Bytes(
        std::num::NonZeroU64::new(16_777_216 * 4).context("invalid decoder limit")?,
    ));
    let mut reader = options.read_info(File::open(input)?)?;
    let (w, h) = (reader.width(), reader.height());
    ensure!(
        w > 0 && h > 0 && u64::from(w) * u64::from(h) <= 16_777_216,
        "GIF exceeds 16 MP canvas budget"
    );
    let (mut frames, mut cs) = (0u64, 0u64);
    let mut intervals = Vec::new();
    while let Some(f) = reader.read_next_frame()? {
        frames += 1;
        ensure!(
            frames <= 100_000
                && frames * u64::from(w) * u64::from(h) <= 2_000_000_000
                && started.elapsed().as_secs() < 60,
            "GIF exceeds processing budget"
        );
        ensure!(
            u32::from(f.left) + u32::from(f.width) <= u32::from(w)
                && u32::from(f.top) + u32::from(f.height) <= u32::from(h),
            "GIF frame outside canvas"
        );
        let start = cs * 10;
        cs += u64::from(f.delay.max(1));
        intervals.push((start, cs * 10));
    }
    ensure!(frames > 0, "GIF contains no frames");
    Ok((
        serde_json::json!({"input":std::path::absolute(input)?,"width":w,"height":h,"frames":frames,"duration_ms":cs*10,"bytes":std::fs::metadata(input)?.len()}),
        intervals,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_palette_reuse_preserves_all_256_colors_and_stream_hash() {
        let p = std::env::temp_dir().join(format!(
            "framelet-palette-{}.gif",
            crate::identity::new_id().unwrap()
        ));
        let mut w = GifWriter::new(&p, 16, 16, 10).unwrap();
        let a: Vec<u8> = (0..=255).flat_map(|v| [v, v, v]).collect();
        let mut b = a.clone();
        b.rotate_left(3);
        w.push(a.clone(), 10).unwrap();
        w.push(b.clone(), 10).unwrap();
        let prefix = w.checkpoint().unwrap();
        use std::io::Read;
        assert_eq!(
            w.prefix_sha256().unwrap(),
            crate::identity::sha256_reader(File::open(w.partial_path()).unwrap().take(prefix))
                .unwrap()
        );
        let stats = w.finish().unwrap();
        assert_eq!(stats.capture_metrics.unwrap().exact_palette_frames, 2);
        let mut options = gif::DecodeOptions::new();
        options.set_color_output(gif::ColorOutput::RGBA);
        let mut reader = options.read_info(File::open(&p).unwrap()).unwrap();
        for expected in [a, b] {
            let f = reader.read_next_frame().unwrap().unwrap();
            let actual: Vec<_> = f
                .buffer
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|p| [p[0], p[1], p[2]])
                .collect();
            assert_eq!(actual, expected);
        }
        drop(reader);
        std::fs::remove_file(p).unwrap();
    }
    fn path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("framelet-{}-{name}.gif", std::process::id()))
    }
    #[test]
    fn sixty_fps_centisecond_timing_preserves_total_duration() {
        let p = std::env::temp_dir().join(format!(
            "framelet-60fps-{}.gif",
            crate::identity::new_id().unwrap()
        ));
        let mut writer = GifWriter::new(&p, 8, 8, 10).unwrap();
        writer.set_capture_fps(60);
        let mut accounted = 0u64;
        for i in 0..120u64 {
            let target = ((i + 1) * 100 + 30) / 60;
            let delay = (target - accounted) as u16;
            writer.push(vec![i as u8; 8 * 8 * 3], delay).unwrap();
            accounted = target;
        }
        let stats = writer.finish().unwrap();
        assert_eq!(stats.duration_ms, 2000);
        assert_eq!(stats.frames, 120);
        let playback = stats.playback.unwrap();
        assert_eq!(playback.short_delay_frames, 40);
        assert!(playback.browser_timing_warning);
        let mut reader = gif::DecodeOptions::new()
            .read_info(File::open(&p).unwrap())
            .unwrap();
        let mut total = 0;
        let mut frames = 0;
        while let Some(frame) = reader.read_next_frame().unwrap() {
            assert!([1, 2].contains(&frame.delay));
            total += frame.delay as u64;
            frames += 1;
        }
        assert_eq!((frames, total), (120, 200));
        drop(reader);
        std::fs::remove_file(p).unwrap();
    }
    #[test]
    fn delta_merge_and_trim() {
        let p = path("delta");
        let q = path("trim");
        let _ = std::fs::remove_file(&p);
        let _ = std::fs::remove_file(&q);
        let mut w = GifWriter::new(&p, 8, 8, 10).unwrap();
        let a = vec![0; 8 * 8 * 3];
        let mut b = a.clone();
        b[3 * 9] = 255;
        w.push(a.clone(), 10).unwrap();
        w.push(a, 10).unwrap();
        w.push(b, 10).unwrap();
        let s = w.finish().unwrap();
        assert_eq!(s.frames, 2);
        assert_eq!(s.duration_ms, 300);
        assert!(GifWriter::new(&p, 8, 8, 10).is_err());
        let mut r = gif::DecodeOptions::new()
            .read_info(File::open(&p).unwrap())
            .unwrap();
        assert_eq!(r.read_next_frame().unwrap().unwrap().delay, 20);
        let f = r.read_next_frame().unwrap().unwrap();
        assert_eq!((f.left, f.top, f.width, f.height), (1, 1, 1, 1));
        let s = edit(&p, &q, 0.1, Some(0.3), 2.0).unwrap();
        assert_eq!(s.stats.duration_ms, 100);
        std::fs::remove_file(p).unwrap();
        std::fs::remove_file(q).unwrap();
    }
    #[test]
    fn intra_frame_transparency_preserves_exact_composited_pixels() {
        let p = std::env::temp_dir().join(format!(
            "framelet-trans-{}.gif",
            crate::identity::new_id().unwrap()
        ));
        let mut w = GifWriter::new(&p, 16, 16, 10).unwrap();
        let a = vec![10u8; 16 * 16 * 3];
        let mut b = a.clone();
        // L-shaped change so the bounding box covers most of the frame while >1/8 stays unchanged.
        for y in 0..16 {
            let i = (y * 16) * 3;
            b[i..i + 3].copy_from_slice(&[200, 40, 20]);
        }
        for x in 0..16 {
            let i = (15 * 16 + x) * 3;
            b[i..i + 3].copy_from_slice(&[20, 200, 40]);
        }
        w.push(a.clone(), 10).unwrap();
        w.push(b.clone(), 10).unwrap();
        let stats = w.finish().unwrap();
        assert_eq!(stats.capture_metrics.unwrap().exact_palette_frames, 2);
        let mut decoded = Vec::new();
        crate::frames::decode(
            |_, _, _, _, _, rgb| {
                decoded.push(rgb.to_vec());
                Ok(true)
            },
            &p,
        )
        .unwrap();
        assert_eq!(decoded, vec![a, b]);
        std::fs::remove_file(p).unwrap();
    }
    #[test]
    fn invalid_options_and_empty_output() {
        let p = path("empty");
        let _ = std::fs::remove_file(&p);
        assert!(GifWriter::new(&p, 0, 1, 10).is_err());
        assert!(GifWriter::new(&p, 1, 1, 0).is_err());
        let w = GifWriter::new(&p, 1, 1, 10).unwrap();
        assert!(w.finish().is_err());
        assert!(!p.exists());
    }
}
