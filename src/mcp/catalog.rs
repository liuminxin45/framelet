use serde_json::{Value, json};
pub fn catalog() -> &'static Value {
    static VALUE: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    VALUE.get_or_init(build)
}
fn build() -> Value {
    let region = json!({"type":"object","properties":{"x":{"type":"integer"},"y":{"type":"integer"},"width":{"type":"integer","minimum":1},"height":{"type":"integer","minimum":1}},"required":["x","y","width","height"],"additionalProperties":false});
    let mut tools = json!([
        {"name":"framelet_doctor","description":"Check local screen capture readiness. No network.","inputSchema":{"type":"object","properties":{},"additionalProperties":false}},
        {"name":"framelet_monitors","description":"List monitors in physical screen pixels, including negative coordinates.","inputSchema":{"type":"object","properties":{},"additionalProperties":false}},
        {"name":"framelet_windows","description":"List visible windows, titles and screen bounds. Captures visible pixels, not occluded window contents.","inputSchema":{"type":"object","properties":{},"additionalProperties":false}},
        {"name":"framelet_start_recording","description":"Start a bounded background GIF recording and return session_id immediately. Explicit region or full_screen:true required. Default 30 FPS for human demos; choose lower FPS explicitly for tests. Await ready, then operate the UI. Stop saves; cancel discards unfinished output. EOF cancels an unfinished single GIF; an accepted stop is preserved. Never overwrite.","inputSchema":{"type":"object","properties":{"output":{"type":"string"},"region":region,"duration":{"type":"number","exclusiveMinimum":0,"maximum":300,"default":60},"fps":{"type":"integer","minimum":1,"maximum":60,"default":30},"cursor":{"type":"boolean","default":false},"quality":{"type":"integer","minimum":1,"maximum":30,"default":10}},"required":["output"],"additionalProperties":false}},
        {"name":"framelet_shot","description":"Capture visible screen pixels as a PNG. Output must not exist.","inputSchema":{"type":"object","properties":{"output":{"type":"string"},"region":region,"cursor":{"type":"boolean"}},"required":["output"],"additionalProperties":false}},
        {"name":"framelet_inspect","description":"Read GIF size, frame count and duration.","inputSchema":{"type":"object","properties":{"input":{"type":"string"}},"required":["input"],"additionalProperties":false}},
        {"name":"framelet_edit","description":"Edit a GIF in one pass: select ordered ranges, optionally crop or mask source pixels, and change speed. Output must not exist. Redacted timelines remove keyboard observations.","inputSchema":{"type":"object","properties":{"input":{"type":"string"},"output":{"type":"string"},"start":{"type":"number","minimum":0,"default":0},"end":{"type":"number","exclusiveMinimum":0},"speed":{"type":"number","minimum":0.01,"maximum":100,"default":1},"ranges":{"type":"array","maxItems":64,"items":{"type":"object","properties":{"start":{"type":"number","minimum":0},"end":{"type":"number","exclusiveMinimum":0}},"required":["start","end"],"additionalProperties":false}},"crop":region,"masks":{"type":"array","maxItems":32,"items":region}},"required":["input","output"],"additionalProperties":false}},
        {"name":"framelet_extract_frames","description":"Extract composited PNG frames from a GIF, return a contact-sheet image and timestamp manifest. Scene mode ranks visual change, NOT semantic importance. Review images then use framelet_edit to cut important ranges. Output directory must not exist.","inputSchema":{"type":"object","properties":{"input":{"type":"string"},"output":{"type":"string"},"count":{"type":"integer","minimum":1,"maximum":64,"default":8},"mode":{"type":"string","enum":["uniform","scene"],"default":"scene"},"min_gap":{"type":"number","minimum":0,"maximum":3600,"default":0.5},"min_change":{"type":"number","minimum":0,"maximum":1,"default":0.04},"padding":{"type":"number","minimum":0,"maximum":60,"default":0.75}},"required":["input","output"],"additionalProperties":false}},
        {"name":"framelet_read_image","description":"Read a selected PNG frame as an MCP image block, resized to at most 960px and 1 MiB. Use after reviewing an extraction contact sheet. Local PNG only.","inputSchema":{"type":"object","properties":{"input":{"type":"string"}},"required":["input"],"additionalProperties":false}}
    ]);
    let list = tools.as_array_mut().unwrap();
    for tool in list
        .iter_mut()
        .filter(|t| t["name"] == "framelet_edit" || t["name"] == "framelet_start_recording")
    {
        tool["inputSchema"]["properties"]["merge_identical"] = json!({"type":"boolean","default":true,"description":"Set false to encode consecutive identical images separately; does not guarantee capture FPS or restore missed samples."});
    }
    list.iter_mut()
        .find(|t| t["name"] == "framelet_edit")
        .unwrap()["inputSchema"]["properties"]["highlight_clicks"] = json!({"type":"boolean","default":false,"description":"Overlay short rings only at observed and unmasked mouse clicks; requires a timeline."});
    list.iter_mut()
        .find(|t| t["name"] == "framelet_edit")
        .unwrap()["inputSchema"]["properties"]["max_bytes"] = json!({"type":"integer","minimum":1,"maximum":268435456,"description":"Refuse publication if the exact GIF exceeds this byte limit; quality is not automatically changed."});
    list.iter_mut()
        .find(|t| t["name"] == "framelet_edit")
        .unwrap()["inputSchema"]["properties"]["auto_compress"] = json!({"type":"boolean","default":false,"description":"With max_bytes, try up to two color reductions if normal encoding exceeds the limit. No resize or speed change."});
    let props = json!({"max_width":{"type":"integer","minimum":1,"maximum":8192},"masks":{"type":"array","maxItems":32,"items":region},"delay":{"type":"number","minimum":0,"maximum":30,"default":0},"max_mib":{"type":"integer","minimum":1,"maximum":1024,"default":256},"full_screen":{"type":"boolean","default":false},"window_surface":{"type":"integer","minimum":1,"description":"Capture the HWND surface via WGC even when occluded. Ends on move, resize, minimize or close; no desktop fallback."},"window_handle":{"type":"integer","minimum":1,"description":"Resolve a visible window to a fixed desktop rectangle at start. Does not follow moves or capture through occlusion."}});
    for t in list
        .iter_mut()
        .filter(|t| t["name"] == "framelet_start_recording")
    {
        t["inputSchema"]["properties"]
            .as_object_mut()
            .unwrap()
            .extend(props.as_object().unwrap().clone());
    }
    list.iter_mut()
        .find(|t| t["name"] == "framelet_shot")
        .unwrap()["inputSchema"]["properties"]["full_screen"] =
        json!({"type":"boolean","default":false});
    list.push(json!({"name":"framelet_frame_at","description":"Probe one GIF playback timestamp. By default returns an image block; omit output with include_image:true for a zero-disk in-memory preview, or pass output to export PNG. For bisection use reference PNG + compare_region + include_image:false without output. Cache intervals to skip repeated frames. GIF decoding is sequential. Not semantic highlight detection.","inputSchema":{"type":"object","properties":{"input":{"type":"string"},"at":{"type":"number","minimum":0,"maximum":3600},"output":{"type":"string"},"reference":{"type":"string"},"compare_region":region,"difference_threshold":{"type":"integer","minimum":0,"maximum":255,"default":24},"include_image":{"type":"boolean","default":true}},"required":["input","at"],"additionalProperties":false}}));
    list.push(json!({"name":"framelet_context","description":"Discover executable path, working directory, allowed output/read roots and the recommended recording workflow/FPS presets. Call first; relative paths resolve under output_root.","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}));
    for (name, description) in [
        (
            "framelet_recording_status",
            "Read recording state, sampled frames and captured time. Terminal result contains saved GIF stats or error.",
        ),
        (
            "framelet_pause_recording",
            "Pause sampling; paused time is excluded from the GIF, while the wall-clock deadline remains active.",
        ),
        ("framelet_resume_recording", "Resume a paused recording."),
        (
            "framelet_stop_recording",
            "Request stop and finalize; return immediately. Poll status to terminal. First stop/cancel intent wins. Safe to repeat.",
        ),
        (
            "framelet_cancel_recording",
            "Cancel and discard only this session's unfinished output. Completed files are never deleted. Safe to repeat.",
        ),
    ] {
        list.push(json!({"name":name,"description":description,"inputSchema":{"type":"object","properties":{"session_id":{"type":"string","maxLength":80}},"required":["session_id"],"additionalProperties":false}}));
    }
    list.push(json!({"name":"framelet_timeline","description":"Query adjacent recording timeline: original UTC microseconds, capture intervals, region-relative keyboard down/up, mouse clicks, globally unique observation IDs, sample/frame links, time offsets and positional dwell candidates. Default returns a bounded overview; at selects GIF seconds; utc_us selects original computer time. Use frame_at on mapped media time. Recordings capture this by default, including during low-FPS recording. No semantic UI target inference.","inputSchema":{"type":"object","properties":{"input":{"type":"string"},"at":{"type":"number","minimum":0},"utc_us":{"type":"integer","minimum":0},"event_id":{"type":"integer","minimum":0}},"required":["input"],"additionalProperties":false}}));
    list.push(json!({"name":"framelet_recover","description":"Verify a completed capture or finalize a pending GIF/timeline pair after its worker has exited. Never invent missing events or delete incomplete data. The path and derived files must remain in output_root; an absent GIF reports incomplete data.","inputSchema":{"type":"object","properties":{"input":{"type":"string"}},"required":["input"],"additionalProperties":false}}));
    let mut series = list
        .iter()
        .find(|t| t["name"] == "framelet_start_recording")
        .unwrap()
        .clone();
    series["name"] = json!("framelet_start_series");
    series["description"] = json!(
        "Start a reliable rotating recording group; each GIF is at most 300 seconds. Returns immediately. Choose total duration OR until_stop:true. Parts share a session identity and numbered names. Stop saves, EOF saves, cancel preserves committed parts. Call context for paths."
    );
    let properties = series["inputSchema"]["properties"].as_object_mut().unwrap();
    properties.remove("output");
    properties.insert("output_dir".into(), json!({"type":"string"}));
    properties.insert(
        "name".into(),
        json!({"type":"string","default":"recording","maxLength":48}),
    );
    properties.insert(
        "duration".into(),
        json!({"type":"number","minimum":0.01,"maximum":86400}),
    );
    properties.insert(
        "until_stop".into(),
        json!({"type":"boolean","default":false}),
    );
    properties.insert(
        "segment_seconds".into(),
        json!({"type":"integer","minimum":1,"maximum":300,"default":300}),
    );
    properties.insert(
        "max_wall_seconds".into(),
        json!({"type":"integer","minimum":1,"maximum":86400,"default":28800}),
    );
    properties.insert(
        "total_mib".into(),
        json!({"type":"integer","minimum":1,"maximum":1048576,"default":2048}),
    );
    properties.insert(
        "max_mib".into(),
        json!({"type":"integer","minimum":1,"maximum":256,"default":256}),
    );
    properties.insert(
        "request_id".into(),
        json!({"type":"string","minLength":1,"maxLength":80}),
    );
    series["inputSchema"]["required"] = json!(["output_dir"]);
    list.push(series);
    list.push(json!({"name":"framelet_recording_list","description":"Discover recording groups in output_root, including interrupted groups. Bounded and paginated; no recursive scan.","inputSchema":{"type":"object","properties":{"offset":{"type":"integer","minimum":0,"default":0},"limit":{"type":"integer","minimum":1,"maximum":100,"default":16}},"additionalProperties":false}}));
    let inspect = list
        .iter_mut()
        .find(|t| t["name"] == "framelet_inspect")
        .unwrap();
    inspect["inputSchema"]["properties"]["offset"] =
        json!({"type":"integer","minimum":0,"default":0});
    inspect["inputSchema"]["properties"]["limit"] =
        json!({"type":"integer","minimum":1,"maximum":100,"default":16});
    list.iter_mut()
        .find(|t| t["name"] == "framelet_frame_at")
        .unwrap()["inputSchema"]["properties"]["at"]["maximum"] = json!(86400);
    list.push(json!({"name":"framelet_probe_frames","description":"Probe 1..64 playback timestamps in one forward decode per segment. Numeric by default; omit output with include_image:true for an ephemeral in-memory contact sheet, or pass output to export PNGs/contact sheet atomically. Order and duplicate timestamps are preserved. Optional stable-region comparison.","inputSchema":{"type":"object","properties":{"find_text":{"type":"string","minLength":1,"maxLength":256,"description":"Literal case-insensitive Windows OCR search over up to 16 requested timestamps only; returns text_match without exposing OCR text."},"input":{"type":"string"},"times":{"type":"array","minItems":1,"maxItems":64,"items":{"type":"number","minimum":0,"maximum":86400}},"output":{"type":"string"},"reference":{"type":"string"},"compare_region":region,"difference_threshold":{"type":"integer","minimum":0,"maximum":255,"default":24}},"required":["input","times"],"additionalProperties":false}}));
    let properties = list
        .iter_mut()
        .find(|t| t["name"] == "framelet_probe_frames")
        .unwrap()["inputSchema"]["properties"]
        .as_object_mut()
        .unwrap();
    properties.extend(json!({"export":{"type":"string","enum":["sheet","frames"],"default":"sheet"},"include_image":{"type":"boolean","default":false}}).as_object().unwrap().clone());
    list.push(json!({"name":"framelet_analyze","description":"One bounded visual/input analysis returns quality (holds, action-window sampling, markers, trim suggestion), padded action intervals and transient-aware candidates. Detects spatial changes, not semantic importance. Numeric by default. Set include_image:true without output for an ephemeral in-memory contact sheet, or pass output to write PNG files. Group windows cover at most 16 parts/2 gigapixels; choose a part for image export.","inputSchema":{"type":"object","properties":{"input":{"type":"string"},"output":{"type":"string"},"start":{"type":"number","minimum":0,"default":0},"end":{"type":"number","exclusiveMinimum":0},"min_change":{"type":"number","minimum":0,"maximum":1,"default":0.04},"padding":{"type":"number","minimum":0,"maximum":5,"default":0.25},"count":{"type":"integer","minimum":1,"maximum":16,"default":6},"include_image":{"type":"boolean","default":false}},"required":["input"],"additionalProperties":false}}));
    let properties = list
        .iter_mut()
        .find(|t| t["name"] == "framelet_timeline")
        .unwrap()["inputSchema"]["properties"]
        .as_object_mut()
        .unwrap();
    properties.extend(json!({"detail":{"type":"string","enum":["summary","full"],"default":"summary"},"device":{"type":"string","enum":["mouse","keyboard","marker"]},"event_kinds":{"type":"array","maxItems":32,"items":{"type":"integer","minimum":0}},"include_moves":{"type":"boolean","default":false},"time_range":{"type":"array","minItems":2,"maxItems":2,"items":{"type":"number","minimum":0}},"cursor":{"type":"string","maxLength":96},"limit":{"type":"integer","minimum":1,"maximum":100,"default":8}}).as_object().unwrap().clone());
    list.push(json!({"name":"framelet_wait_recording","description":"Wait for ready or terminal without blocking stop/cancel/status or running analysis. Returns current state after at most timeout_ms. A wait timeout/cancellation does not change recording state. Client can await once instead of asking the model to poll.","inputSchema":{"type":"object","properties":{"session_id":{"type":"string","maxLength":80},"until":{"type":"string","enum":["ready","terminal"],"default":"terminal"},"timeout_ms":{"type":"integer","minimum":1,"maximum":30000,"default":10000}},"required":["session_id"],"additionalProperties":false}}));
    list.push(json!({"name":"framelet_mark_recording","description":"Queue a non-invasive begin/end/point intent anchor during a ready unpaused recording. Never injects mouse/keyboard input. request_id is idempotent; inspect recording_status.markers for native recorded acknowledgement before treating it as an anchor. 64 markers/recording, at most 8 outstanding. Stop or disconnect may leave an unconfirmed marker; inspect the saved timeline.","inputSchema":{"type":"object","properties":{"session_id":{"type":"string","maxLength":80},"request_id":{"type":"string","minLength":1,"maxLength":80},"kind":{"type":"string","enum":["begin","end","point"]},"label":{"type":"string","maxLength":80}},"required":["session_id","request_id","kind"],"additionalProperties":false}}));
    list.push(json!({"name":"framelet_prepare_demo","description":"Analyze and trim a separate demo candidate with original timing and identity preserved. Uses complete explicit markers, otherwise action/visual intervals with opening/closing context. Does not remove internal waits or approve semantics. Review the returned candidate before publication. Raw input stays intact; output must not exist. Provide both start/end to select a reviewed explicit range. Choose one committed part for series.","inputSchema":{"type":"object","properties":{"input":{"type":"string"},"output":{"type":"string"},"start":{"type":"number","minimum":0},"end":{"type":"number","exclusiveMinimum":0}},"required":["input","output"],"additionalProperties":false}}));
    list.push(json!({"name":"framelet_cleanup","description":"Delete intermediate capture files or extraction directories inside output_root (refuses active recordings, pending transactions, symlinks and output_root itself). When include_sidecars is true, deleting a .gif also removes its adjacent .timeline.json and .capture.json. Use after visually approving a compact final deliverable so only small useful artifacts remain.","inputSchema":{"type":"object","properties":{"paths":{"type":"array","minItems":1,"maxItems":64,"items":{"type":"string","minLength":1,"maxLength":1024}},"include_sidecars":{"type":"boolean","default":true}},"required":["paths"],"additionalProperties":false}}));
    for tool in list.iter_mut() {
        let name = tool["name"].as_str().unwrap_or("");
        let readonly = matches!(
            name,
            "framelet_context"
                | "framelet_doctor"
                | "framelet_windows"
                | "framelet_monitors"
                | "framelet_inspect"
                | "framelet_timeline"
                | "framelet_read_image"
                | "framelet_recording_status"
                | "framelet_recording_list"
                | "framelet_wait_recording"
        );
        let idempotent = readonly
            || matches!(
                name,
                "framelet_stop_recording"
                    | "framelet_cancel_recording"
                    | "framelet_pause_recording"
                    | "framelet_resume_recording"
                    | "framelet_mark_recording"
            );
        let destructive = matches!(name, "framelet_cancel_recording" | "framelet_cleanup");
        tool["annotations"] = json!({"readOnlyHint":readonly,"idempotentHint":idempotent,"destructiveHint":destructive,"openWorldHint":false});
        tool["outputSchema"] = json!({"type":"object","properties":{"ok":{"type":"boolean"},"result":{},"failure":{"type":"object"},"performance":{"type":"object"}},"required":["ok"],"additionalProperties":false,"oneOf":[{"properties":{"ok":{"const":true}},"required":["result"]},{"properties":{"ok":{"const":false}},"required":["failure"]}]});
    }
    json!({"schema_version":"4.0","name":"framelet","version":env!("CARGO_PKG_VERSION"),"tools":tools})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn catalog_matches_4_0_26_tool_contract() {
        let cat = catalog();
        assert_eq!(cat["schema_version"], "4.0");
        let tools = cat["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 26);
        let names: std::collections::BTreeSet<_> =
            tools.iter().filter_map(|t| t["name"].as_str()).collect();
        assert_eq!(names.len(), 26);
    }
}
