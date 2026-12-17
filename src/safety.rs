use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::path::{Component, Path, PathBuf};

// These are mistake guards for a trusted local MCP client, not an OS security sandbox.
pub struct Paths {
    root: PathBuf,
    reads: Vec<PathBuf>,
}
impl Paths {
    pub fn output_root(&self) -> &std::path::Path {
        &self.root
    }
    pub fn output_directory(&self, value: &str) -> Result<PathBuf> {
        let path = self.resolve(value, false)?;
        ensure!(
            path.is_dir() && path.starts_with(&self.root),
            "output_dir must be a directory inside output_root"
        );
        // Validate non-reparse writability at dispatch time; each downstream operation acquires its own lease.
        drop(crate::file_guard::Lease::output(
            &path.join(".framelet-directory"),
        )?);
        Ok(path)
    }
    pub fn new() -> Result<Self> {
        let root = std::env::var_os("FRAMELET_MCP_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_else(|| ".".into()))
                    .join("Framelet")
                    .join("Captures")
            });
        std::fs::create_dir_all(&root)?;
        let root = crate::file_guard::writable_directory(&root)?;
        let mut reads = vec![root.clone()];
        if let Ok(value) = std::env::var("FRAMELET_MCP_READ_ROOTS") {
            for p in serde_json::from_str::<Vec<PathBuf>>(&value)
                .context("FRAMELET_MCP_READ_ROOTS must be a JSON array of directories")?
            {
                let p = p.canonicalize().context("read root must exist")?;
                ensure!(p.is_dir(), "read root must be a directory");
                reads.push(p);
            }
        }
        Ok(Self { root, reads })
    }
    pub fn context(&self) -> Value {
        let mut value = json!({"executable":std::env::current_exe().ok(),"working_directory":std::env::current_dir().ok(),"output_root":self.root,"read_roots":self.reads,"transport":"stdio","platform":"windows","formats":["gif","png"],"max_recording_seconds":300,"max_active_recordings":1,"network_required":false,"recovery_discovery":crate::transaction::discover(&self.root),"diagnostics":{"directory":crate::runtime::log_directory(),"format":"bounded rotating JSONL","failure_fields":["code","stage","message","unix_ms","retryable"]},"documentation":{"installation":"docs/installation.md","resources":["framelet://guides/workflow","framelet://guides/installation","framelet://guides/testing","framelet://guides/demos","framelet://guides/editing"],"agent_guide":"docs/agent-guide.md","performance":"docs/performance.md","engineering_standard":"docs/engineering-standard.md","timeline":"docs/timeline.md","development":"docs/development.md","architecture":"docs/architecture.md","audit":"docs/code-audit.md","mcp":"docs/mcp.md","base":"https://github.com/liuminxin45/framelet/blob/main/","local_base":std::env::current_exe().ok().and_then(|p|p.ancestors().skip(1).find(|p|p.join("docs/agent-guide.md").is_file()).map(|p|p.to_path_buf()))},"timeline":{"default_enabled":true,"keyboard":true,"schema":3,"identity":"random session/asset IDs plus one shared observation counter","isolation":"kill-on-close recording worker process","recovery_tool":"framelet_recover","sidecar":"<GIF stem>.timeline.json","query_tool":"framelet_timeline","clocks":"UTC microseconds plus monotonic capture intervals","coordinates":"source-region-relative physical pixels; masked coordinates omitted","event_limit":100000},"capture_guidance":{
            "fps_range":{"min":1,"max":60},
            "presets":[
                {"intent":"static_state_check","fps":1,"description_en":"Check stable UI states or long waits; use shot for one final state.","description_zh":"检查稳定界面或长时间等待；只验证最终状态时优先用 shot。"},
                {"intent":"development_workflow","fps":5,"description_en":"Trace forms, clicks and state changes; use 3-5 FPS when transient details do not matter.","description_zh":"跟踪表单、点击和状态切换；不关心瞬态细节时选 3-5 FPS。"},
                {"intent":"compact_documentation","fps":12,"description_en":"Only an explicitly requested size-first still/step tutorial; never infer low FPS merely from README placement.","description_zh":"仅在明确要求体积优先、允许动作不流畅时使用；README 演示仍默认 30 FPS。"},
                {"intent":"presentation","fps":30,"description_en":"Default for polished software demos, scrolling, dragging and transitions.","description_zh":"正式软件演示、滚动、拖拽和转场默认选 30 FPS。"},
                {"intent":"fast_motion_check","fps":50,"description_en":"Use 40-50 FPS only for fast motion or brief visual defects after checking performance.","description_zh":"快速动作或短暂视觉缺陷可选 40-50 FPS，先验证性能。"}
            ],
            "selection_rule":"Choose by the evidence needed, not merely whether the task is development. At 1 FPS, sub-second states may be missed; even 60 FPS does not guarantee every transient is captured.",
            "performance_rule":"Record at the intended size without default downscaling. Use a short trial only for large regions, high FPS or uncertain performance. Requested FPS is a target, not a measured guarantee; encoded GIF images are not capture samples. If performance is insufficient, adjust region, output size or FPS and report the trade-off. Encoded width * height * FPS must be <= 80000000.",
            "timing_note":"GIF delays use centiseconds. 60 FPS mixes 10/20ms delays; Chromium stretches <=10ms to 100ms. Use 30 FPS for sharing; inspect playback.browser_timing_warning and actual sample rate.",
            "guide":"docs/agent-guide.md"
        },"workflow":"cache context/catalog -> choose region -> start_recording -> wait_recording ready -> operate UI -> stop_recording -> wait_recording terminal -> analyze -> batch probe uncertain boundaries -> edit and verify","editing_recipe":{"algorithm":"stable-region difference + bisection + frame-interval cache","steps":["inspect duration; identify a single action or extract 4-6 overview frames first","save opening and closing frame_at PNG anchors; select a stable image region that reflects page position","probe midpoint with reference, compare_region, include_image:false; omit output to avoid PNG writes","use comparison.changed_fraction for the boundary predicate; pixel threshold defaults to 24 but tune for content","reuse [timestamp_ms,timestamp_ms+duration_ms) and frame_index to skip repeated queries","stop near 200-500 ms uncertainty; visually confirm boundary images; trim with context and verify 3-4 final frames"],"assumption":"single monotonic action with stable endpoint regions; not semantic importance","decoder_note":"GIF prefix decoding remains sequential; this reduces model images, PNG writes and repeated probes"},"path_policy":"relative paths resolve under output_root; outputs and reads must stay inside configured roots"});
        value["demo_workflow"] = json!({"default_fps":30,"marker_tool":"framelet_mark_recording","marker_limit":64,"marker_ack":"recording_status.markers state=recorded; actual worker UTC/monotonic time and shared observation ID","prepare_tool":"framelet_prepare_demo","quality":"framelet_analyze.result.quality; saved is not approved","guide":"docs/demo-workflow.md","steps":["prepare app and plan before capture","start and await ready","operate real business inputs; optional non-invasive markers, never synthetic anchor clicks","stop immediately after intended result settles; await terminal","analyze once or prepare_demo for a separate candidate","batch-probe opening, each main action and closing; visually review before publication"],"failure":"preserve raw and already published candidates; inspect terminal markers, warnings and pending recovery; never retry UI input automatically"});
        value["efficient_review"] = json!({"catalog_version":"4.0","tools":26,"wait_tool":"framelet_wait_recording","analyze_tool":"framelet_analyze","batch_tool":"framelet_probe_frames","cleanup_tool":"framelet_cleanup","timeline_defaults":{"detail":"summary","include_moves":false,"limit":8},"result_contract":"short text plus structuredContent; images only where requested","analysis_queue":{"active":1,"queued":2,"deadline_seconds":120},"cache":{"entries":8,"estimated_budget_mib":64,"fresh_seconds":300,"identity":"leased content SHA-256; never mtime alone"},"guide":"docs/performance.md"});
        value["artifact_hygiene"] = json!({"cleanup_tool":"framelet_cleanup","memory_preview_tools":["framelet_analyze","framelet_probe_frames","framelet_frame_at"],"policy":"Prefer numeric probes or omitting output with include_image:true for ephemeral in-memory previews. Trim and compress final deliverables (use edit/prepare_demo with max_bytes + auto_compress when appropriate). After visually approving the final compact deliverable, clean up intermediate raw recordings, extracted frame directories, and temporary PNGs via framelet_cleanup unless the user explicitly requested keeping raw traces."});
        value["editing_features"] = json!({"tool":"framelet_edit","options":["ranges","crop","masks","highlight_clicks","max_bytes"],"coordinates":"crop and masks use source GIF pixels","window_handle":"fixed desktop rectangle, may be obscured or move","guide":"skills/framelet/references/editing.md"});
        value["frame_review"] = json!({"default_merge_identical":true,"record_and_edit_option":"merge_identical:false preserves consecutive identical encoded images; CLI --merge-identical false","review":"GIF frame index is not seconds or necessarily a capture sample. Probe playback timestamps for time-based review. One image per second is not frame-by-frame verification; use actual timeline sample times and inspect relevant encoded frames for transient changes.","limits":"Sampling gaps cannot be reconstructed; GIF quantization and centisecond delays still apply. Editing can change frame boundaries. Keep the original and inspect recorded capture intervals.","guide":"docs/timeline.md"});
        value["max_recording_seconds_scope"] =
            json!("single GIF CLI/MCP/GUI; series have a separate bounded task lifetime");
        value["window_capture"] = json!({"hwnd_source":"framelet_windows","independent_window_option":"window_surface","desktop_rectangle_option":"window_handle","limits":"WGC can capture covered windows that remain rendered. Keep the target open, unminimized, at its original position and size. Check capture_metrics.reused_window_snapshots before interpreting sampling rate.","guide":"docs/performance.md"});
        value["long_recording"] = json!({"start_tool":"framelet_start_series","list_tool":"framelet_recording_list","per_part_max_seconds":300,"checkpoint_target_seconds":5,"max_wall_seconds":86400,"default_wall_seconds":28800,"directory_suffix":".framelet","index":"recording.json","guide":"docs/long-recording.md","disconnect":"normal EOF stops and saves; killed workers require recovery"});
        value["documentation"]["long_recording"] = json!("docs/long-recording.md");
        value
    }
    pub fn recovery_target(&self, value: &str) -> Result<PathBuf> {
        match self.resolve(value, false) {
            Ok(p) => {
                ensure!(
                    p.starts_with(&self.root),
                    "recovery writes must remain inside output_root"
                );
                Ok(p)
            }
            Err(_) => self.resolve(value, true),
        }
    }
    pub fn resolve(&self, value: &str, output: bool) -> Result<PathBuf> {
        let p = validate_lexical_path(value)?;
        let joined = if p.is_absolute() {
            p.to_owned()
        } else {
            self.root.join(p)
        };
        let resolved = if output {
            ensure!(
                !joined.exists(),
                "output already exists: {}",
                joined.display()
            );
            let parent = joined
                .parent()
                .context("missing parent")?
                .canonicalize()
                .context("output parent must exist")?;
            parent.join(joined.file_name().context("missing file name")?)
        } else {
            joined.canonicalize().context("input must exist")?
        };
        let allowed = if output {
            std::slice::from_ref(&self.root)
        } else {
            self.reads.as_slice()
        };
        ensure!(
            allowed.iter().any(|r| resolved.starts_with(r)),
            "path is outside configured MCP roots; call framelet_context"
        );
        Ok(resolved)
    }
    pub fn cleanup_target(&self, value: &str) -> Result<PathBuf> {
        let p = validate_lexical_path(value)?;
        let joined = if p.is_absolute() {
            p.to_owned()
        } else {
            self.root.join(p)
        };
        let meta = std::fs::symlink_metadata(&joined)
            .with_context(|| format!("cleanup target not found: {}", joined.display()))?;
        ensure!(
            !is_reparse_or_symlink(&meta),
            "cleanup refuses symlinks or reparse points"
        );
        let resolved = joined.canonicalize().context("cleanup target must exist")?;
        ensure!(
            resolved.starts_with(&self.root) && resolved != self.root,
            "cleanup targets must stay inside output_root and cannot remove output_root"
        );
        Ok(resolved)
    }
    pub fn cleanup_paths(
        &self,
        raw_paths: &[String],
        include_sidecars: bool,
        active_target: Option<&Path>,
    ) -> Result<Value> {
        ensure!(
            !raw_paths.is_empty() && raw_paths.len() <= 64,
            "paths must contain 1..64 entries"
        );
        let active_canonical = active_target.map(|p| {
            let joined = if p.is_absolute() {
                p.to_path_buf()
            } else {
                self.root.join(p)
            };
            joined.canonicalize().unwrap_or(joined)
        });
        let mut resolved_targets = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        for raw in raw_paths {
            let resolved = self.cleanup_target(raw)?;
            if let Some(active) = active_canonical.as_deref() {
                ensure!(
                    resolved != active
                        && !resolved.starts_with(active)
                        && !active.starts_with(&resolved),
                    "cannot delete path while recording is active"
                );
            }
            if resolved
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("gif"))
                && crate::transaction::pending(&resolved).try_exists()?
            {
                anyhow::bail!(
                    "cannot delete GIF with pending transaction; recover or cancel first"
                );
            }
            if seen.insert(resolved.clone()) {
                resolved_targets.push(resolved);
            }
        }
        let mut deleted = Vec::<PathBuf>::new();
        let mut reclaimed_bytes = 0u64;
        for target in resolved_targets {
            if !target.try_exists()? {
                continue;
            }
            let meta = std::fs::symlink_metadata(&target)?;
            ensure!(
                !is_reparse_or_symlink(&meta),
                "cleanup refuses symlinks or reparse points"
            );
            if meta.is_dir() {
                reclaimed_bytes = reclaimed_bytes.saturating_add(dir_bytes_no_reparse(&target)?);
                std::fs::remove_dir_all(&target)?;
                deleted.push(target);
                continue;
            }
            reclaimed_bytes = reclaimed_bytes.saturating_add(meta.len());
            std::fs::remove_file(&target)?;
            deleted.push(target.clone());
            if include_sidecars
                && target
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("gif"))
            {
                for sidecar in [
                    crate::timeline::sidecar_path(&target),
                    crate::transaction::manifest(&target),
                ] {
                    if !sidecar.try_exists()? {
                        continue;
                    }
                    let side_meta = std::fs::symlink_metadata(&sidecar)?;
                    if is_reparse_or_symlink(&side_meta) || side_meta.is_dir() {
                        continue;
                    }
                    let side_canon = sidecar.canonicalize()?;
                    if side_canon.starts_with(&self.root) && side_canon != self.root {
                        reclaimed_bytes = reclaimed_bytes.saturating_add(side_meta.len());
                        std::fs::remove_file(&side_canon)?;
                        deleted.push(side_canon);
                    }
                }
            }
        }
        Ok(json!({
            "deleted": deleted,
            "reclaimed_bytes": reclaimed_bytes,
            "include_sidecars": include_sidecars
        }))
    }
}

fn validate_lexical_path(value: &str) -> Result<&Path> {
    // canonicalize() returns extended DOS paths. Accept our own returned file paths,
    // but never extended UNC/device namespaces such as GLOBALROOT.
    let value = value
        .strip_prefix(r"\\?\")
        .filter(|s| {
            let b = s.as_bytes();
            b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\'
        })
        .unwrap_or(value);
    ensure!(
        !value.is_empty() && value.len() <= 1024,
        "path must be 1..1024 characters"
    );
    let p = Path::new(value);
    // Reject network/device paths and alternate data streams, even before canonicalization.
    ensure!(
        !value.starts_with(['\\', '/']),
        "UNC, device and root-relative paths are not supported"
    );
    for c in p.components() {
        ensure!(
            !matches!(c, Component::ParentDir),
            "parent traversal is not allowed"
        );
        if let Component::Normal(s) = c {
            let s = s.to_string_lossy();
            ensure!(
                !s.contains(':') && !s.ends_with([' ', '.']),
                "invalid Windows path component"
            );
            ensure!(
                !is_reserved_windows_name(&s),
                "reserved Windows device name"
            );
        }
    }
    Ok(p)
}

fn is_reparse_or_symlink(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

fn dir_bytes_no_reparse(dir: &Path) -> Result<u64> {
    let mut total = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        for entry in std::fs::read_dir(&current)? {
            let entry = entry?;
            let meta = std::fs::symlink_metadata(entry.path())?;
            ensure!(
                !is_reparse_or_symlink(&meta),
                "cleanup refuses directories containing symlinks or reparse points"
            );
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                total = total.saturating_add(meta.len());
            }
        }
    }
    Ok(total)
}

pub fn is_reserved_windows_name(component: &str) -> bool {
    let stem = component
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches([' ', '.'])
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let rest = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"));
    matches!(
        rest,
        Some("0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
    )
}

pub fn extension(path: &Path, expected: &str) -> Result<()> {
    ensure!(
        path.extension()
            .is_some_and(|s| s.eq_ignore_ascii_case(expected)),
        "output must use .{expected} extension"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn detects_reserved_windows_device_names() {
        for name in [
            "CON.gif",
            "NUL .gif",
            "COM0.gif",
            "LPT0.gif",
            "CONIN$.gif",
            "CONOUT$.gif",
            "COM¹.gif",
            "LPT³.gif",
        ] {
            assert!(is_reserved_windows_name(name), "{name}");
        }
        for name in ["normal.gif", "console.gif", "com10.gif"] {
            assert!(!is_reserved_windows_name(name), "{name}");
        }
    }

    #[test]
    fn cleanup_paths_removes_gif_with_sidecars_and_blocks_escapes() {
        let root =
            std::env::temp_dir().join(format!("framelet-cleanup-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let canonical_root = root.canonicalize().unwrap();
        let paths = Paths {
            root: canonical_root.clone(),
            reads: vec![canonical_root.clone()],
        };
        let gif = canonical_root.join("raw.gif");
        let timeline = crate::timeline::sidecar_path(&gif);
        let manifest = crate::transaction::manifest(&gif);
        let extract_dir = canonical_root.join("frames");
        std::fs::create_dir_all(&extract_dir).unwrap();
        std::fs::write(&gif, b"GIF89a-raw").unwrap();
        std::fs::write(&timeline, b"{}").unwrap();
        std::fs::write(&manifest, b"{}").unwrap();
        std::fs::write(extract_dir.join("contact-sheet.png"), b"png").unwrap();

        assert!(paths.cleanup_target(".").is_err());
        assert!(paths.cleanup_target("../outside.gif").is_err());
        assert!(
            paths
                .cleanup_paths(&["raw.gif".into()], true, Some(&gif))
                .is_err()
        );

        let result = paths
            .cleanup_paths(&["raw.gif".into(), "frames".into()], true, None)
            .unwrap();
        assert!(!gif.exists());
        assert!(!timeline.exists());
        assert!(!manifest.exists());
        assert!(!extract_dir.exists());
        assert!(result["reclaimed_bytes"].as_u64().unwrap() > 0);
        let _ = std::fs::remove_dir_all(&root);
    }
}
