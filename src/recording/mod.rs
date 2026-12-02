pub mod markers;
mod options;
mod services;
use crate::{
    capture::{self, RecordingSource, Region},
    encode::{GifWriter, Stats},
};
use anyhow::{Context, Result, ensure};
pub use options::RecordArgs;
pub use services::{doctor, shot};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

#[derive(Default)]
pub struct Control {
    pub markers: std::sync::Mutex<markers::Ledger>,
    pub series: std::sync::Mutex<Option<serde_json::Value>>,
    pub stop: AtomicBool,
    pub single: AtomicBool,
    pub cancel: AtomicBool,
    pub paused: AtomicBool,
    pub phase: AtomicU8, // 0 preparing/countdown, 1 recording, 2 paused, 3 finalizing
    pub samples: AtomicU64,
    pub elapsed_ms: AtomicU64,
}
pub fn validate(a: &RecordArgs) -> Result<(Region, u32, u32)> {
    ensure!((1..=60).contains(&a.fps), "fps must be 1..60");
    ensure!(
        a.duration.is_finite() && a.duration > 0.0 && a.duration <= 300.0,
        "single GIF duration must be >0 and <=300 seconds; use record-series for longer capture"
    );
    ensure!(
        a.delay.is_finite() && (0.0..=30.0).contains(&a.delay),
        "delay must be 0..30 seconds"
    );
    ensure!((1..=30).contains(&a.quality), "quality must be 1..30");
    ensure!((1..=1024).contains(&a.max_mib), "max_mib must be 1..1024");
    ensure!(a.masks.len() <= 32, "at most 32 privacy masks");
    crate::safety::extension(&a.output, "gif")?;
    ensure!(!a.output.exists(), "output already exists");
    ensure!(
        a.window_surface.is_none() || a.region.is_none(),
        "choose region or window_surface"
    );
    let r = match a.window_surface {
        Some(hwnd) => crate::window_capture::region(hwnd)?,
        None => a.region.unwrap_or_else(capture::desktop),
    };
    capture::validate(r)?;
    let w = a.max_width.unwrap_or(r.width).min(r.width);
    ensure!(
        w > 0 && a.max_width.is_none_or(|w| w <= 8192),
        "max_width must be 1..8192"
    );
    let h = (u64::from(r.height) * u64::from(w) / u64::from(r.width)).max(1) as u32;
    ensure!(
        u64::from(w) * u64::from(h) * u64::from(a.fps) <= 80_000_000,
        "capture exceeds 80 MP/s encoding budget; lower fps or max_width"
    );
    for m in &a.masks {
        ensure!(
            m.x >= 0
                && m.y >= 0
                && m.width > 0
                && m.height > 0
                && i64::from(m.x) + i64::from(m.width) <= i64::from(r.width)
                && i64::from(m.y) + i64::from(m.height) <= i64::from(r.height),
            "mask must fit inside the source region; coordinates are relative to its top-left"
        );
    }
    Ok((r, w, h))
}
pub(crate) fn transform_into(
    rgb: &mut [u8],
    out: &mut Vec<u8>,
    horiz: &mut Vec<u32>,
    r: Region,
    w: u32,
    h: u32,
    masks: &[Region],
) -> bool {
    // Redact before resampling and before any frame reaches an encoder.
    for m in masks {
        for y in m.y as u32..m.y as u32 + m.height {
            let at = (u64::from(y) * u64::from(r.width) + m.x as u64) as usize * 3;
            rgb[at..at + m.width as usize * 3].fill(24);
        }
    }
    if (w, h) == (r.width, r.height) {
        return false;
    }
    // Separable 2-pass area averaging preserves small text while reusing scratch buffers.
    let rw = r.width as usize;
    let rh = r.height as usize;
    let tw = w as usize;
    let th = h as usize;
    horiz.resize(rh * tw * 3, 0);
    let x_spans: Vec<(usize, usize)> = (0..w)
        .map(|x| {
            let x0 = (x * r.width / w) as usize;
            let x1 = ((x + 1) * r.width / w).max(x0 as u32 + 1) as usize;
            (x0, x1)
        })
        .collect();
    for sy in 0..rh {
        let src_row = &rgb[sy * rw * 3..(sy + 1) * rw * 3];
        let dst_row = &mut horiz[sy * tw * 3..(sy + 1) * tw * 3];
        for (x, &(x0, x1)) in x_spans.iter().enumerate() {
            let mut sums = [0u32; 3];
            for sx in x0..x1 {
                let at = sx * 3;
                sums[0] += u32::from(src_row[at]);
                sums[1] += u32::from(src_row[at + 1]);
                sums[2] += u32::from(src_row[at + 2]);
            }
            let at = x * 3;
            dst_row[at..at + 3].copy_from_slice(&sums);
        }
    }
    out.resize(tw * th * 3, 0);
    for y in 0..th {
        let y0 = y * rh / th;
        let y1 = ((y + 1) * rh / th).max(y0 + 1);
        let out_row = &mut out[y * tw * 3..(y + 1) * tw * 3];
        for (x, &(x0, x1)) in x_spans.iter().enumerate() {
            let mut sums = [0u64; 3];
            for sy in y0..y1 {
                let at = (sy * tw + x) * 3;
                sums[0] += u64::from(horiz[at]);
                sums[1] += u64::from(horiz[at + 1]);
                sums[2] += u64::from(horiz[at + 2]);
            }
            let n = ((y1 - y0) * (x1 - x0)) as u64;
            let at = x * 3;
            out_row[at] = (sums[0] / n) as u8;
            out_row[at + 1] = (sums[1] / n) as u8;
            out_row[at + 2] = (sums[2] / n) as u8;
        }
    }
    true
}

#[cfg(test)]
pub fn transform(mut rgb: Vec<u8>, r: Region, w: u32, h: u32, masks: &[Region]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut horiz = Vec::new();
    if transform_into(&mut rgb, &mut out, &mut horiz, r, w, h, masks) {
        out
    } else {
        rgb
    }
}

type SpanMapping = (u64, u64, u64, u64);

struct EncodeFrame {
    raw: Vec<u8>,
    delay: u16,
    hold_end_us: u64,
}

pub fn run(a: &RecordArgs, c: &Control, external_stop: impl Fn() -> bool) -> Result<Stats> {
    crate::worker::supervise(a, c, external_stop)
}
pub(crate) fn run_local(
    a: &RecordArgs,
    c: &Control,
    external_stop: impl Fn() -> bool,
    mut notify: impl FnMut(&Control),
) -> Result<Stats> {
    let (r, w, h) = validate(a)?;
    crate::timeline::available(&a.output)?;
    let wait = Instant::now();
    while wait.elapsed().as_secs_f64() < a.delay {
        ensure!(
            !c.cancel.load(Ordering::Relaxed)
                && !c.stop.load(Ordering::Relaxed)
                && !external_stop(),
            "recording cancelled before capture"
        );
        notify(c);
        std::thread::sleep(Duration::from_millis(20));
    }
    let grab = RecordingSource::new(r, a.cursor, a.window_surface)?;
    let mut writer = GifWriter::new(&a.output, w, h, a.quality)?;
    writer.set_merge_identical(a.merge_identical);
    writer.set_limit(a.max_mib * 1024 * 1024);
    writer.set_capture_fps(a.fps);
    let _pending = crate::transaction::begin(&a.output)?;
    let mut recorder = crate::timeline::Recorder::new(r, w, h, &a.masks)?;
    recorder.data.capture_fps = Some(a.fps);

    let (enc_tx, enc_rx) = mpsc::sync_channel::<EncodeFrame>(2);
    let (pool_tx, pool_rx) = mpsc::sync_channel::<Vec<u8>>(4);
    let enc_cancel = Arc::new(AtomicBool::new(false));
    let cancel_flag = enc_cancel.clone();
    let masks = a.masks.clone();
    let encoder_thread = std::thread::Builder::new()
        .name("framelet-encoder".into())
        .spawn(move || -> Result<(Stats, Vec<SpanMapping>)> {
            let mut scaled = Vec::new();
            let mut horiz = Vec::new();
            let mut mappings = Vec::new();
            while let Ok(mut item) = enc_rx.recv() {
                if cancel_flag.load(Ordering::Relaxed) {
                    anyhow::bail!("recording cancelled; unfinished output discarded");
                }
                let began = Instant::now();
                let used_scaled =
                    transform_into(&mut item.raw, &mut scaled, &mut horiz, r, w, h, &masks);
                writer.observe_transform(began.elapsed());
                let media_start = writer.duration_cs * 10_000;
                if used_scaled {
                    let mut frame_buf = writer.take_spare_rgb();
                    frame_buf.clear();
                    frame_buf.extend_from_slice(&scaled);
                    let _ = pool_tx.try_send(item.raw);
                    writer.push(frame_buf, item.delay)?;
                } else {
                    writer.push(item.raw, item.delay)?;
                    let spare = writer.take_spare_rgb();
                    if !spare.is_empty() {
                        let _ = pool_tx.try_send(spare);
                    }
                }
                mappings.push((
                    media_start,
                    writer.duration_cs * 10_000,
                    writer.frames,
                    item.hold_end_us,
                ));
            }
            if cancel_flag.load(Ordering::Relaxed) {
                anyhow::bail!("recording cancelled; unfinished output discarded");
            }
            let stats = writer.finish_media()?;
            Ok((stats, mappings))
        })?;

    let start = Instant::now();
    let duration = Duration::from_secs_f64(a.duration);
    let period = Duration::from_secs_f64(1.0 / f64::from(a.fps));
    let mut active = Duration::ZERO;
    let mut tick = start;
    let mut next = Duration::ZERO;
    let mut accounted = 0u64;
    let mut previous: Option<(Vec<u8>, u64)> = None;
    let mut total_sent = 0u64;
    let mut was_paused = false;
    let mut progress = Instant::now();
    let mut capture_us = 0u64;
    let mut source_samples = 0u64;
    let mut missed_full_periods = 0u64;
    let mut reused_window_snapshots = 0u64;
    let backend_name = grab.name();
    if a.events {
        crate::runtime::progress(
            serde_json::json!({"event":"started","region":r,"width":w,"height":h}),
        );
    }
    let loop_result: Result<()> = (|| {
        let mut enc_tx = Some(enc_tx);
        loop {
            recorder.process_markers(c)?;
            notify(c);
            let now = Instant::now();
            if !was_paused {
                active += now.duration_since(start).min(duration)
                    - tick.duration_since(start).min(duration);
            }
            tick = now;
            if c.cancel.load(Ordering::Relaxed) {
                enc_cancel.store(true, Ordering::Relaxed);
                enc_tx.take();
                anyhow::bail!("recording cancelled; unfinished output discarded");
            }
            let paused = c.paused.load(Ordering::Relaxed);
            let stopping = start.elapsed() >= duration
                || active >= duration
                || c.stop.load(Ordering::Relaxed)
                || external_stop();
            c.elapsed_ms
                .store(active.as_millis() as u64, Ordering::Relaxed);
            if a.events && progress.elapsed() >= Duration::from_secs(1) {
                crate::runtime::progress(
                    serde_json::json!({"event":"progress","elapsed_ms":start.elapsed().as_millis(),"recorded_ms":active.as_millis(),"samples":c.samples.load(Ordering::Relaxed),"paused":paused}),
                );
                progress = Instant::now();
            }
            if !paused && !stopping && (was_paused || active >= next) {
                let late = active.saturating_sub(next);
                missed_full_periods = missed_full_periods.saturating_add(
                    (late.as_nanos() / period.as_nanos().max(1)).min(u64::MAX as u128) as u64,
                );
                let mut raw = pool_rx.try_recv().unwrap_or_default();
                let began = Instant::now();
                let at = recorder.begin();
                let reused = grab.rgb_into(&mut raw)?;
                reused_window_snapshots += u64::from(reused);
                recorder.captured(at);
                capture_us += crate::encode_metrics::micros(began.elapsed());
                source_samples += 1;
                let new_at = recorder.capture_us_of_last_pending().unwrap_or(at.0);
                if let Some((prev_raw, _)) = previous.take() {
                    let target = (active.as_secs_f64() * 100.0).round() as u64;
                    let delay = target.saturating_sub(accounted).clamp(1, 65535) as u16;
                    if enc_tx
                        .as_ref()
                        .context("encoder channel closed")?
                        .send(EncodeFrame {
                            raw: prev_raw,
                            delay,
                            hold_end_us: new_at,
                        })
                        .is_err()
                    {
                        break;
                    }
                    accounted += u64::from(delay);
                    total_sent += 1;
                }
                previous = Some((raw, new_at));
                c.samples.fetch_add(1, Ordering::Relaxed);
                c.phase.store(1, Ordering::Relaxed);
                next = if was_paused {
                    active + period
                } else {
                    next + period
                };
                if next <= active {
                    next = active + period;
                }
            } else if (paused || stopping)
                && let Some((prev_raw, prev_at)) = previous.take()
            {
                let target = (active.as_secs_f64() * 100.0).round() as u64;
                let delay = target.saturating_sub(accounted).clamp(1, 65535) as u16;
                let hold_end = recorder.now_us().max(prev_at + 1);
                recorder.advance_floor(hold_end);
                if enc_tx
                    .as_ref()
                    .context("encoder channel closed")?
                    .send(EncodeFrame {
                        raw: prev_raw,
                        delay,
                        hold_end_us: hold_end,
                    })
                    .is_err()
                {
                    break;
                }
                accounted += u64::from(delay);
                total_sent += 1;
            }
            if stopping {
                if total_sent == 0 {
                    let mut raw = pool_rx.try_recv().unwrap_or_default();
                    let began = Instant::now();
                    let at = recorder.begin();
                    let reused = grab.rgb_into(&mut raw)?;
                    reused_window_snapshots += u64::from(reused);
                    recorder.captured(at);
                    capture_us += crate::encode_metrics::micros(began.elapsed());
                    source_samples += 1;
                    let new_at = recorder.capture_us_of_last_pending().unwrap_or(at.0);
                    let hold_end = recorder.now_us().max(new_at + 1);
                    let _ = enc_tx
                        .as_ref()
                        .context("encoder channel closed")?
                        .send(EncodeFrame {
                            raw,
                            delay: 1,
                            hold_end_us: hold_end,
                        });
                }
                break;
            }
            if paused && c.single.swap(false, Ordering::Relaxed) {
                let mut raw = pool_rx.try_recv().unwrap_or_default();
                let began = Instant::now();
                let at = recorder.begin();
                let reused = grab.rgb_into(&mut raw)?;
                reused_window_snapshots += u64::from(reused);
                recorder.captured(at);
                capture_us += crate::encode_metrics::micros(began.elapsed());
                source_samples += 1;
                let new_at = recorder.capture_us_of_last_pending().unwrap_or(at.0);
                let hold_end = recorder.now_us().max(new_at + 1);
                recorder.advance_floor(hold_end);
                if enc_tx
                    .as_ref()
                    .context("encoder channel closed")?
                    .send(EncodeFrame {
                        raw,
                        delay: 10,
                        hold_end_us: hold_end,
                    })
                    .is_err()
                {
                    break;
                }
                accounted += 10;
                active += Duration::from_millis(100);
                total_sent += 1;
                c.samples.fetch_add(1, Ordering::Relaxed);
            }
            if paused {
                c.phase.store(2, Ordering::Relaxed);
            }
            was_paused = paused;
            // Bounded polling keeps pause/stop/EOF responsive, including at 1 fps.
            let wait = sample_wait(next, active, tick.elapsed(), paused);
            if wait.is_zero() {
                std::thread::yield_now()
            } else {
                std::thread::sleep(wait)
            }
        }
        enc_tx.take();
        Ok(())
    })();

    c.phase.store(3, Ordering::Relaxed);
    notify(c);
    if loop_result.is_err() {
        enc_cancel.store(true, Ordering::Relaxed);
    }
    let encoded = encoder_thread
        .join()
        .map_err(|_| anyhow::anyhow!("GIF encoder thread panicked"))?;
    loop_result?;
    let (mut stats, mappings) = encoded?;
    for (start_us, end_us, frame, hold_end_us) in mappings {
        recorder.pushed_with_end(start_us, end_us, frame, hold_end_us);
    }
    if let Some(m) = stats.capture_metrics.as_mut() {
        m.capture_backend = Some(backend_name.into());
        m.reused_window_snapshots = reused_window_snapshots;
        m.source_samples = source_samples;
        m.capture_us = capture_us;
        m.missed_full_periods = missed_full_periods;
        m.samples_per_media_second = (stats.duration_ms > 0 && source_samples > 0)
            .then(|| source_samples as f64 / (stats.duration_ms as f64 / 1000.0));
    }
    let finalize_began = Instant::now();
    match crate::runtime::guard("timeline.finalize", || Ok(recorder.finish(&stats))) {
        Ok(data) => {
            stats.warnings.extend(data.warnings.iter().cloned());
            if data.dropped_events > 0 {
                stats
                    .warnings
                    .push(format!("{} mouse events dropped", data.dropped_events));
            }
            match crate::timeline::publish(&a.output, &data) {
                Ok(p) => stats.timeline = Some(p),
                Err(e) => {
                    crate::runtime::report("timeline.publish", &e);
                    stats
                        .warnings
                        .push(format!("GIF saved; timeline publication failed: {e}"));
                }
            }
        }
        Err(e) => {
            crate::runtime::report("timeline.finalize", &e);
            stats
                .warnings
                .push("GIF saved; timeline finalization failed".into());
        }
    }
    if stats.timeline.is_some() {
        match crate::transaction::complete(&a.output) {
            Ok(p) => stats.manifest = Some(p),
            Err(e) => {
                crate::runtime::report("transaction.complete", &e);
                stats
                    .warnings
                    .push(format!("GIF saved; transaction incomplete: {e}"));
            }
        }
    }
    if let Some(m) = stats.capture_metrics.as_mut() {
        m.finalize_us = m
            .finalize_us
            .saturating_add(crate::encode_metrics::micros(finalize_began.elapsed()));
    }
    if a.events {
        crate::runtime::progress(serde_json::json!({"event":"saved","result":stats}));
    }
    Ok(stats)
}

/// Include capture/encoding work in the wait; fixed polling can consume a 60-FPS frame budget.
pub fn sample_wait(next: Duration, active: Duration, work: Duration, paused: bool) -> Duration {
    if paused {
        Duration::from_millis(10)
    } else {
        next.saturating_sub(active.saturating_add(work))
            .min(Duration::from_millis(10))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sample_wait_accounts_for_work_and_never_blocks_controls() {
        let deadline = Duration::from_micros(16667);
        assert_eq!(
            sample_wait(deadline, Duration::ZERO, Duration::from_millis(5), false),
            Duration::from_millis(10)
        );
        assert_eq!(
            sample_wait(deadline, Duration::ZERO, Duration::from_millis(15), false),
            Duration::from_micros(1667)
        );
        assert_eq!(
            sample_wait(deadline, Duration::ZERO, Duration::from_millis(20), false),
            Duration::ZERO
        );
        assert_eq!(
            sample_wait(deadline, Duration::ZERO, Duration::ZERO, true),
            Duration::from_millis(10)
        );
    }
    #[test]
    fn masks_precede_resampling() {
        let r = Region {
            x: 0,
            y: 0,
            width: 4,
            height: 2,
        };
        let mask = Region {
            x: 0,
            y: 0,
            width: 2,
            height: 2,
        };
        let pixels = transform(vec![255; 24], r, 2, 1, &[mask]);
        assert_eq!(pixels, vec![24, 24, 24, 255, 255, 255]);
    }
}
