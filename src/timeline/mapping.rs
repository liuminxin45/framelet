use super::model::*;
use crate::encode::Stats;

pub fn transform_coordinates(
    data: &mut Data,
    crop: Option<crate::capture::Region>,
    masks: &[crate::capture::Region],
) -> anyhow::Result<()> {
    let original = data.region;
    let width = data.width;
    let height = data.height;
    let phys_crop = if let Some(r) = crop {
        anyhow::ensure!(
            r.x >= 0
                && r.y >= 0
                && r.width > 0
                && r.height > 0
                && u64::from(r.x as u32) + u64::from(r.width) <= u64::from(width)
                && u64::from(r.y as u32) + u64::from(r.height) <= u64::from(height),
            "crop must fit inside the source GIF"
        );
        let cx0 = u64::from(r.x as u32) * u64::from(original.width) / u64::from(width);
        let cy0 = u64::from(r.y as u32) * u64::from(original.height) / u64::from(height);
        let cx1 = ((u64::from(r.x as u32) + u64::from(r.width)) * u64::from(original.width))
            .div_ceil(u64::from(width))
            .min(u64::from(original.width));
        let cy1 = ((u64::from(r.y as u32) + u64::from(r.height)) * u64::from(original.height))
            .div_ceil(u64::from(height))
            .min(u64::from(original.height));
        let cw = cx1.saturating_sub(cx0).max(1) as u32;
        let ch = cy1.saturating_sub(cy0).max(1) as u32;
        Some(crate::capture::Region {
            x: cx0 as i32,
            y: cy0 as i32,
            width: cw,
            height: ch,
        })
    } else {
        None
    };
    let map = |point: Option<[i32; 2]>| -> Option<[i32; 2]> {
        let [x, y] = point?;
        let gx = x as u64 * width as u64 / original.width as u64;
        let gy = y as u64 * height as u64 / original.height as u64;
        if masks.iter().any(|r| {
            gx >= r.x as u64
                && gx < r.x as u64 + r.width as u64
                && gy >= r.y as u64
                && gy < r.y as u64 + r.height as u64
        }) {
            return None;
        }
        if let (Some(r), Some(pr)) = (crop, phys_crop) {
            if gx < r.x as u64
                || gx >= r.x as u64 + r.width as u64
                || gy < r.y as u64
                || gy >= r.y as u64 + r.height as u64
            {
                return None;
            }
            let nx = x - pr.x;
            let ny = y - pr.y;
            if nx < 0 || ny < 0 || (nx as u32) >= pr.width || (ny as u32) >= pr.height {
                return None;
            }
            return Some([nx, ny]);
        }
        Some([x, y])
    };
    for s in &mut data.samples {
        s.cursor = map(s.cursor);
    }
    for e in &mut data.events {
        e.point = map(e.point);
    }
    if !masks.is_empty() {
        data.events.retain(|e| e.device != Device::Keyboard);
        anyhow::ensure!(
            data.warnings.len() < 64,
            "timeline warning limit prevents safe redaction"
        );
        data.warnings.push(
            "Keyboard observations removed from redacted output; inspect original trace separately"
                .into(),
        );
    }
    if let (Some(r), Some(pr)) = (crop, phys_crop) {
        data.region.x = data
            .region
            .x
            .checked_add(pr.x)
            .ok_or_else(|| anyhow::anyhow!("crop coordinate overflow"))?;
        data.region.y = data
            .region
            .y
            .checked_add(pr.y)
            .ok_or_else(|| anyhow::anyhow!("crop coordinate overflow"))?;
        data.region.width = pr.width;
        data.region.height = pr.height;
        data.width = r.width;
        data.height = r.height;
    }
    Ok(())
}
// Actual per-frame output timing, including centisecond rounding, drives trim/speed remapping.
pub fn remap(
    mut data: Data,
    spans: &[(u64, u64, u64, u64, u64)],
    stats: &Stats,
) -> anyhow::Result<Data> {
    data.asset_id = Some(crate::identity::new_id()?);
    data.samples = data
        .samples
        .into_iter()
        .flat_map(|s| {
            spans[spans.partition_point(|p| p.1 <= s.media_start_us)..]
                .iter()
                .take_while(move |p| p.0 < s.media_end_us)
                .filter_map(move |&(a, b, c, d, f)| {
                    if b <= a {
                        return None;
                    }
                    let lo = s.media_start_us.max(a);
                    let hi = s.media_end_us.min(b);
                    if hi <= lo {
                        return None;
                    }
                    let mut n = s.clone();
                    n.media_start_us =
                        c + ((lo - a) as u128 * (d - c) as u128 / (b - a) as u128) as u64;
                    n.media_end_us =
                        c + ((hi - a) as u128 * (d - c) as u128 / (b - a) as u128) as u64;
                    n.gif_frame = f;
                    let oldspan = s.media_end_us - s.media_start_us;
                    let shift = ((lo - s.media_start_us) as u128
                        * (s.hold_end_us.saturating_sub(s.coverage_start_us)) as u128
                        / oldspan as u128) as u64;
                    n.coverage_start_us = s.coverage_start_us + shift;
                    n.hold_end_us = s.coverage_start_us
                        + ((hi - s.media_start_us) as u128
                            * (s.hold_end_us.saturating_sub(s.coverage_start_us)) as u128
                            / oldspan as u128) as u64;
                    (n.media_end_us > n.media_start_us && n.hold_end_us > n.coverage_start_us)
                        .then_some(n)
                })
        })
        .take(MAX_SAMPLES)
        .collect();
    if data.samples.len() == MAX_SAMPLES {
        data.warnings
            .push("edited timeline reached sample limit; mapping may be incomplete".into());
    }
    data.events.retain_mut(|e| {
        let Some(t) = e.media_us else {
            return false;
        };
        if let Some(&(a, b, c, d, f)) = spans
            .get(spans.partition_point(|p| p.1 <= t))
            .filter(|p| p.1 > p.0 && t >= p.0 && t < p.1)
        {
            e.media_us = Some(c + ((t - a) as u128 * (d - c) as u128 / (b - a) as u128) as u64);
            e.gif_frame = Some(f);
            true
        } else {
            false
        }
    });
    data.gif_bytes = stats.bytes;
    data.duration_ms = stats.duration_ms;
    data.frames = stats.frames;
    data.gif_sha256 = None;
    for e in &mut data.events {
        if let Some(t) = e.media_us {
            let i = data.samples.partition_point(|s| s.media_end_us <= t);
            if let Some(s) = data.samples.get(i).filter(|s| t >= s.media_start_us) {
                e.sample_id = s.id;
                e.offset_us = Some(
                    (e.mono_us as i128 - s.capture_us as i128)
                        .clamp(i64::MIN as i128, i64::MAX as i128) as i64,
                );
            } else {
                e.sample_id = None;
                e.offset_us = None;
            }
        }
    }
    Ok(data)
}
