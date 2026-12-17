use super::catalog;
use anyhow::{Context, Result};
use base64::Engine;
use serde_json::{Value, json};
use std::path::Path;
fn string<'a>(a: &'a Value, k: &str) -> Result<&'a str> {
    a.get(k)
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("missing string: {k}"))
}
fn number(a: &Value, k: &str, d: f64) -> Result<f64> {
    match a.get(k) {
        None => Ok(d),
        Some(v) => v
            .as_f64()
            .ok_or_else(|| anyhow::anyhow!("invalid number: {k}")),
    }
}
fn region(a: &Value) -> Result<Option<crate::capture::Region>> {
    a.get("region")
        .map(|r| serde_json::from_value(r.clone()))
        .transpose()
        .map_err(Into::into)
}
type MemoryPreview = (u32, u32, Vec<u8>);

fn call_value(
    name: &str,
    a: &Value,
    paths: &crate::safety::Paths,
    sessions: &mut crate::sessions::Sessions,
) -> Result<(Value, Option<MemoryPreview>)> {
    let cat = catalog();
    let tool = cat["tools"]
        .as_array()
        .context("tool catalog is not an array")?
        .iter()
        .find(|t| t["name"] == name)
        .ok_or_else(|| anyhow::anyhow!("unknown tool: {name}"))?;
    let obj = a
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("arguments must be an object"))?;
    for k in obj.keys() {
        anyhow::ensure!(
            tool["inputSchema"]["properties"].get(k).is_some(),
            "unknown argument: {k}"
        );
    }
    if name == "framelet_timeline" {
        if let Some(v) = a.get("at") {
            anyhow::ensure!(v.is_number(), "at must be a number");
        }
        if let Some(v) = a.get("event_id") {
            anyhow::ensure!(
                v.as_u64().is_some(),
                "event_id must be a nonnegative integer"
            );
        }
        if let Some(v) = a.get("utc_us") {
            anyhow::ensure!(v.as_u64().is_some(), "utc_us must be a nonnegative integer");
        }
    }
    for key in ["cursor", "include_image", "auto_compress"] {
        if key == "cursor" && name == "framelet_timeline" {
            continue;
        }
        if let Some(v) = a.get(key) {
            anyhow::ensure!(v.is_boolean(), "{key} must be boolean");
        }
    }
    let mut args = a.clone();
    let mut window_selection = None;
    for key in ["offset", "limit"] {
        if let Some(v) = a.get(key) {
            anyhow::ensure!(v.as_u64().is_some(), "{key} must be a nonnegative integer");
        }
    }
    if args.get("output_dir").is_some() {
        args["output_dir"] = json!(paths.output_directory(string(&args, "output_dir")?)?);
    }
    for (key, is_output) in [("input", false), ("output", true), ("reference", false)] {
        if args.get(key).is_some() {
            args[key] = json!(if name == "framelet_recover" && key == "input" {
                paths.recovery_target(string(&args, key)?)?
            } else {
                paths.resolve(string(&args, key)?, is_output)?
            });
        }
    }
    if [
        "framelet_start_recording",
        "framelet_start_series",
        "framelet_shot",
    ]
    .contains(&name)
    {
        let full = match args.get("full_screen") {
            None => false,
            Some(v) => v
                .as_bool()
                .ok_or_else(|| anyhow::anyhow!("full_screen must be boolean"))?,
        };
        let window = args
            .get("window_handle")
            .map(|v| {
                v.as_u64()
                    .filter(|v| *v > 0)
                    .ok_or_else(|| anyhow::anyhow!("window_handle must be a positive integer"))
            })
            .transpose()?;
        anyhow::ensure!(
            usize::from(args.get("region").is_some_and(|v| !v.is_null()))
                + usize::from(full)
                + usize::from(window.is_some())
                + usize::from(args.get("window_surface").is_some())
                == 1,
            "choose exactly one region, window_handle, window_surface, or full_screen:true"
        );
        if let Some(handle) = window {
            let mut selected = None;
            crate::capture::resolve_window(&mut selected, Some(handle))?;
            args["region"] = json!(selected);
            window_selection = Some(
                json!({"handle":handle,"region":selected,"mode":"fixed_desktop_region","warning":"Window movement or occlusion changes captured content; the region does not follow it."}),
            );
            args.as_object_mut()
                .context("arguments must be an object")?
                .remove("window_handle");
        }
        args.as_object_mut()
            .context("arguments must be an object")?
            .remove("full_screen");
    }
    let a = &args;
    match name {
        "framelet_prepare_demo" => Ok((
            crate::review::demo::run(&serde_json::from_value(a.clone())?)?,
            None,
        )),
        "framelet_mark_recording" => Ok((
            sessions.mark(
                string(a, "session_id")?,
                serde_json::from_value(json!({
                    "request_id": string(a, "request_id")?,
                    "kind": string(a, "kind")?,
                    "label": a.get("label").cloned().unwrap_or_else(|| json!(""))
                }))?,
            )?,
            None,
        )),
        "framelet_analyze" => {
            crate::review::analyze::run_with_preview(&serde_json::from_value(a.clone())?)
        }
        "framelet_probe_frames" => {
            let args: crate::review::probe::Args = serde_json::from_value(a.clone())?;
            crate::review::probe::batch_with_preview(
                &args.input,
                &args.times,
                crate::frames::ProbeOptions {
                    reference: args.reference,
                    region: args.compare_region,
                    threshold: args.difference_threshold,
                },
                args.output.as_deref(),
                args.export,
                args.find_text.as_deref(),
                args.include_image,
            )
        }
        "framelet_cleanup" => {
            let raw = a
                .get("paths")
                .and_then(Value::as_array)
                .context("paths must be an array of strings")?;
            let mut targets = Vec::with_capacity(raw.len());
            for item in raw {
                targets.push(
                    item.as_str()
                        .context("each cleanup path must be a string")?
                        .to_owned(),
                );
            }
            let include_sidecars = match a.get("include_sidecars") {
                None => true,
                Some(v) => v
                    .as_bool()
                    .ok_or_else(|| anyhow::anyhow!("include_sidecars must be boolean"))?,
            };
            let active = sessions.active_target();
            Ok((
                paths.cleanup_paths(&targets, include_sidecars, active.as_deref())?,
                None,
            ))
        }
        "framelet_recover" => {
            let p = Path::new(string(a, "input")?);
            let value = if crate::series::is_group(p) {
                crate::series::recover(p)?
            } else {
                crate::transaction::recover(p)?
            };
            Ok((value, None))
        }
        "framelet_start_series" => {
            let mut result = sessions.start_series(serde_json::from_value(a.clone())?)?;
            if let Some(selection) = window_selection {
                result["window_selection"] = selection;
            }
            Ok((result, None))
        }
        "framelet_recording_list" => Ok((
            crate::series::discover(
                paths.output_root(),
                a["offset"].as_u64().unwrap_or(0) as usize,
                a["limit"].as_u64().unwrap_or(16) as usize,
            )?,
            None,
        )),
        "framelet_timeline" => Ok((
            crate::timeline::query(
                Path::new(string(a, "input")?),
                a.get("at").and_then(Value::as_f64),
                a.get("utc_us").and_then(Value::as_u64),
                a.get("event_id").and_then(Value::as_u64),
                &serde_json::from_value(serde_json::Value::Object(
                    obj.iter()
                        .filter(|(k, _)| {
                            [
                                "detail",
                                "device",
                                "event_kinds",
                                "include_moves",
                                "time_range",
                                "cursor",
                                "limit",
                            ]
                            .contains(&k.as_str())
                        })
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                ))?,
            )?,
            None,
        )),
        "framelet_context" => Ok((paths.context(), None)),
        "framelet_recording_status" => Ok((sessions.status(string(a, "session_id")?)?, None)),
        "framelet_pause_recording" => {
            Ok((sessions.action(string(a, "session_id")?, "pause")?, None))
        }
        "framelet_resume_recording" => {
            Ok((sessions.action(string(a, "session_id")?, "resume")?, None))
        }
        "framelet_stop_recording" => Ok((sessions.action(string(a, "session_id")?, "stop")?, None)),
        "framelet_cancel_recording" => {
            Ok((sessions.action(string(a, "session_id")?, "cancel")?, None))
        }
        "framelet_start_recording" => {
            let args: crate::recording::RecordArgs = serde_json::from_value(a.clone())?;
            let mut result = sessions.start(args)?;
            if let Some(selection) = window_selection {
                result["window_selection"] = selection;
            }
            Ok((result, None))
        }
        "framelet_doctor" => Ok((crate::recording::doctor(), None)),
        "framelet_monitors" => Ok((serde_json::to_value(crate::capture::monitors())?, None)),
        "framelet_windows" => Ok((serde_json::to_value(crate::capture::windows())?, None)),
        "framelet_shot" => {
            crate::safety::extension(Path::new(string(a, "output")?), "png")?;
            Ok((
                crate::recording::shot(
                    region(a)?,
                    Path::new(string(a, "output")?),
                    a["cursor"].as_bool().unwrap_or(false),
                )?,
                None,
            ))
        }
        "framelet_inspect" => {
            let p = Path::new(string(a, "input")?);
            let value = if crate::series::is_group(p) {
                crate::series::inspect(
                    p,
                    a["offset"].as_u64().unwrap_or(0) as usize,
                    a["limit"].as_u64().unwrap_or(16) as usize,
                )?
            } else {
                crate::encode::inspect(p)?
            };
            Ok((value, None))
        }
        "framelet_frame_at" => {
            let output = a
                .get("output")
                .map(|_| string(a, "output").map(Path::new))
                .transpose()?;
            let include_image = a["include_image"].as_bool().unwrap_or(true);
            let threshold = match a.get("difference_threshold") {
                None => 24,
                Some(v) => v
                    .as_u64()
                    .and_then(|v| u8::try_from(v).ok())
                    .ok_or_else(|| {
                        anyhow::anyhow!("difference_threshold must be an integer 0..255")
                    })?,
            };
            crate::frames::at_with_preview(
                Path::new(string(a, "input")?),
                number(a, "at", f64::NAN)?,
                output,
                include_image,
                crate::frames::ProbeOptions {
                    reference: a
                        .get("reference")
                        .map(|_| string(a, "reference").map(std::path::PathBuf::from))
                        .transpose()?,
                    region: a
                        .get("compare_region")
                        .map(|r| serde_json::from_value(r.clone()))
                        .transpose()?,
                    threshold,
                },
            )
        }
        "framelet_extract_frames" => Ok((
            crate::frames::extract_value(&serde_json::from_value(a.clone())?)?,
            None,
        )),
        "framelet_read_image" => Ok((json!({"input":string(a,"input")?}), None)),
        "framelet_edit" => Ok((
            serde_json::to_value(crate::encode::edit_advanced(
                Path::new(string(a, "input")?),
                Path::new(string(a, "output")?),
                crate::encode::EditOptions {
                    start: number(a, "start", 0.0)?,
                    end: a.get("end").map(|_| number(a, "end", 0.0)).transpose()?,
                    speed: number(a, "speed", 1.0)?,
                    ranges: &serde_json::from_value::<Vec<crate::encode::EditRange>>(
                        a.get("ranges").cloned().unwrap_or_else(|| json!([])),
                    )?,
                    crop: a
                        .get("crop")
                        .map(|r| serde_json::from_value(r.clone()))
                        .transpose()?,
                    masks: &serde_json::from_value::<Vec<crate::capture::Region>>(
                        a.get("masks").cloned().unwrap_or_else(|| json!([])),
                    )?,
                    highlight_clicks: a
                        .get("highlight_clicks")
                        .map(|v| {
                            v.as_bool()
                                .ok_or_else(|| anyhow::anyhow!("highlight_clicks must be boolean"))
                        })
                        .transpose()?
                        .unwrap_or(false),
                    max_bytes: a
                        .get("max_bytes")
                        .map(|v| {
                            v.as_u64().ok_or_else(|| {
                                anyhow::anyhow!("max_bytes must be a positive integer")
                            })
                        })
                        .transpose()?,
                    auto_compress: a["auto_compress"].as_bool().unwrap_or(false),
                    merge_identical: a
                        .get("merge_identical")
                        .map(|v| {
                            v.as_bool()
                                .ok_or_else(|| anyhow::anyhow!("merge_identical must be boolean"))
                        })
                        .transpose()?
                        .unwrap_or(true),
                },
            )?)?,
            None,
        )),
        _ => anyhow::bail!("unknown tool"),
    }
}
pub(super) fn call(
    name: &str,
    a: &Value,
    paths: &crate::safety::Paths,
    sessions: &mut crate::sessions::Sessions,
) -> Result<Value> {
    let (mut value, memory_image) = call_value(name, a, paths, sessions)?;
    let image_path = match name {
        "framelet_probe_frames" | "framelet_analyze"
            if a["include_image"].as_bool().unwrap_or(false) =>
        {
            value["contact_sheet"].as_str()
        }
        "framelet_shot" => value["output"].as_str(),
        "framelet_frame_at" if a["include_image"].as_bool().unwrap_or(true) => {
            value["output"].as_str()
        }
        "framelet_extract_frames" => value["contact_sheet"].as_str(),
        "framelet_read_image" => value["input"].as_str(),
        _ => None,
    }
    .map(str::to_owned);
    let mut content = Vec::new();
    if let Some((w, h, rgb)) = memory_image {
        match crate::frames::preview_rgb(&rgb, w, h, 960) {
            Ok((meta, png)) => {
                value["preview"] = meta;
                content.push(json!({"type":"image","mimeType":"image/png","data":base64::engine::general_purpose::STANDARD.encode(png)}));
            }
            Err(error) => {
                value["preview_error"] = json!(error.to_string());
            }
        }
    } else if let Some(path) = image_path {
        match crate::frames::preview_png(Path::new(&path), 960) {
            Ok((meta, png)) => {
                if name == "framelet_read_image" {
                    value = meta;
                } else {
                    value["preview"] = meta;
                }
                content.push(json!({"type":"image","mimeType":"image/png","data":base64::engine::general_purpose::STANDARD.encode(png)}));
            }
            Err(error) if name != "framelet_read_image" => {
                value["preview_error"] = json!(error.to_string());
            }
            Err(error) => return Err(error),
        }
    }
    let result =
        json!({"ok":true,"result":value,"performance":{"cache":crate::review_cache::stats()}});
    content.insert(
        0,
        json!({"type":"text","text":super::summary::text(name, &result["result"])}),
    );
    Ok(json!({"content":content,"structuredContent":result,"isError":false}))
}
