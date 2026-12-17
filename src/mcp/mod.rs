pub(crate) mod analysis;
mod catalog;
mod dispatch;
mod resources;
mod summary;
mod wait;
use anyhow::Result;
pub use catalog::catalog;
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, Read, Write},
    sync::{atomic::Ordering, mpsc},
    time::Duration,
};
pub(super) enum Input {
    Request(Vec<u8>),
    Oversized,
    Failed(String),
    Eof,
}
pub(super) enum MainEvent {
    Input(Input),
    Analysis(analysis::Event),
}
fn input_reader(tx: mpsc::SyncSender<MainEvent>) {
    let stdin = io::stdin();
    let mut input = stdin.lock();
    let result = (|| -> Result<()> {
        loop {
            let mut buf = Vec::new();
            let n = input
                .by_ref()
                .take(1024 * 1024 + 1)
                .read_until(b'\n', &mut buf)?;
            if n == 0 {
                let _ = tx.send(MainEvent::Input(Input::Eof));
                return Ok(());
            }
            if n > 1024 * 1024 {
                if buf.last() != Some(&b'\n') {
                    loop {
                        let chunk = input.fill_buf()?;
                        if chunk.is_empty() {
                            break;
                        }
                        let end = chunk.iter().position(|b| *b == b'\n');
                        let used = end.map_or(chunk.len(), |i| i + 1);
                        input.consume(used);
                        if end.is_some() {
                            break;
                        }
                    }
                }
                if tx.send(MainEvent::Input(Input::Oversized)).is_err() {
                    return Ok(());
                }
            } else if tx.send(MainEvent::Input(Input::Request(buf))).is_err() {
                return Ok(());
            }
        }
    })();
    if let Err(e) = result {
        let _ = tx.send(MainEvent::Input(Input::Failed(e.to_string())));
    }
}
fn error(code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":null,"error":{"code":code,"message":message}})
}
fn request(
    request: Value,
    paths: &crate::safety::Paths,
    sessions: &mut crate::sessions::Sessions,
    analysis: &mut analysis::Service,
    waits: &mut wait::Waits,
) -> Option<Value> {
    let valid_id = request
        .get("id")
        .filter(|v| v.is_string() || v.is_i64() || v.is_u64())
        .cloned();
    let valid = request.is_object()
        && request["jsonrpc"] == "2.0"
        && request["method"].is_string()
        && request.get("id").is_none_or(|_| valid_id.is_some())
        && request.get("params").is_none_or(Value::is_object);
    if !valid {
        let mut v = error(-32600, "Invalid Request");
        if let Some(id) = valid_id {
            v["id"] = id;
        }
        return Some(v);
    }
    let method = request["method"].as_str().unwrap_or("");
    if request.get("id").is_none() {
        if method == "notifications/cancelled" {
            waits.cancel(&request["params"]["requestId"]);
            if let Some(cancel) = analysis
                .pending
                .get(&request["params"]["requestId"].to_string())
            {
                cancel.store(true, Ordering::Relaxed);
            }
        }
        return None;
    }
    let id = request["id"].clone();
    if analysis.pending.contains_key(&id.to_string()) || waits.contains(&id) {
        let mut v = error(-32600, "Duplicate active request ID");
        v["id"] = id;
        return Some(v);
    }
    if method == "tools/call" && request["params"]["name"] == "framelet_wait_recording" {
        return waits
            .start(
                id.clone(),
                request["params"].get("arguments").unwrap_or(&json!({})),
                sessions,
            )
            .err()
            .map(|e| json!({"jsonrpc":"2.0","id":id,"result":analysis::failure(&e)}));
    }
    if method == "tools/call" && analysis::heavy(request["params"]["name"].as_str().unwrap_or("")) {
        let p = &request["params"];
        let progress = p["_meta"]["progressToken"]
            .as_str()
            .filter(|v| v.len() <= 256)
            .map(|_| p["_meta"]["progressToken"].clone())
            .or_else(|| {
                p["_meta"]["progressToken"]
                    .is_number()
                    .then(|| p["_meta"]["progressToken"].clone())
            });
        let result = analysis.submit(
            id.clone(),
            p["name"].as_str().unwrap_or("").to_owned(),
            p.get("arguments").cloned().unwrap_or_else(|| json!({})),
            progress,
        );
        return result
            .err()
            .map(|e| json!({"jsonrpc":"2.0","id":id,"result":analysis::failure(&e)}));
    }
    let response = match method {
        "initialize" => {
            let version = "2025-11-25";
            json!({"result":{"protocolVersion":version,"capabilities":{"tools":{},"resources":{}},"serverInfo":{"name":"framelet","version":env!("CARGO_PKG_VERSION")},"instructions":"Framelet runs locally on Windows with an interactive desktop. Call framelet_context first to discover paths, documentation and capture_guidance FPS presets. Recording saves GIF + key/mouse/frame timeline + hash-bound capture manifest by default. Query framelet_timeline with event_id, at or utc_us for unique event/sample/frame IDs and offsets. Use framelet_recover after an interrupted worker exits. Recording runs in a supervised child process. Use windows/monitors to choose a region. For human-facing demos explicitly choose 30 FPS. Prepare the app before start_recording, wait_recording until ready, operate your browser/app, stop promptly after the intended response settles, then wait_recording until terminal. Native mark_recording begin/end/point anchors never inject input and require recorded acknowledgement in status. After save analyze quality and prepare_demo a separate candidate; batch-probe opening, every main action and closing result. Saved is not visually approved; never deliver an unreviewed raw demo merely because capture succeeded. Waits and analysis never own the control loop. Relative paths use output_root. Never capture secrets; masks are fixed rectangles relative to the selected region, not automatic detection. No capture starts during initialization. For efficient GIF editing: query filtered timeline events first, analyze once for candidate intervals, then probe_frames with multiple timestamps in one pass. Default to numeric structured output; omit output with include_image:true for ephemeral in-memory previews without writing PNGs to disk. Bisect only a known single monotonic boundary with a fixed reference/compare_region, and skip repeated frame intervals. Review opening and closing context before editing. Keep final deliverables compact (trim with edit/prepare_demo and use max_bytes + auto_compress when appropriate), and call framelet_cleanup after visual approval to remove intermediate raw recordings, extracted frame directories, and temporary PNGs so only small useful artifacts remain unless raw traces were explicitly requested. See framelet_context efficient_review, artifact_hygiene, and docs/performance.md."}})
        }
        "ping" => json!({"result":{}}),
        "resources/list" => json!({"result":resources::list()}),
        "resources/templates/list" => json!({"result":{"resourceTemplates":[]}}),
        "resources/read" => {
            match resources::read(request["params"]["uri"].as_str().unwrap_or("")) {
                Some(value) => json!({"result":value}),
                None => json!({"error":{"code":-32002,"message":"Unknown Framelet guide URI"}}),
            }
        }
        "tools/list" => json!({"result":{"tools":catalog()["tools"]}}),
        "tools/call" => {
            let p = &request["params"];
            match crate::runtime::guard("mcp.tool", || {
                dispatch::call(
                    p["name"].as_str().unwrap_or(""),
                    p.get("arguments").unwrap_or(&json!({})),
                    paths,
                    sessions,
                )
            }) {
                Ok(v) => json!({"result":v}),
                Err(e) => json!({"result":analysis::failure(&e)}),
            }
        }
        _ => json!({"error":{"code":-32601,"message":"Method not found"}}),
    };
    let mut response = response;
    response["jsonrpc"] = json!("2.0");
    response["id"] = id;
    Some(response)
}
pub fn serve() -> Result<()> {
    let paths = crate::safety::Paths::new()?;
    let mut sessions = crate::sessions::Sessions::default();
    let (main_tx, main_rx) = mpsc::sync_channel(16);
    let mut analysis = analysis::Service::new(main_tx.clone())?;
    // Declare main_rx after analysis so it drops first, unblocking any pending send on drop.
    let main_rx = main_rx;
    let mut waits = wait::Waits::default();
    std::thread::Builder::new()
        .name("framelet-mcp-input".into())
        .spawn(move || input_reader(main_tx))?;
    let mut output = io::stdout().lock();
    let mut eof = false;
    loop {
        if !waits.is_empty() {
            for (id, result) in waits.poll(&mut sessions) {
                writeln!(
                    output,
                    "{}",
                    json!({"jsonrpc":"2.0","id":id,"result":result})
                )?;
                output.flush()?;
            }
        }
        if eof && analysis.pending.is_empty() && waits.is_empty() {
            return Ok(());
        }
        let event = if waits.is_empty() && !eof {
            match main_rx.recv() {
                Ok(ev) => Some(ev),
                Err(_) => Some(MainEvent::Input(Input::Eof)),
            }
        } else {
            match main_rx.recv_timeout(Duration::from_millis(20)) {
                Ok(ev) => Some(ev),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => Some(MainEvent::Input(Input::Eof)),
            }
        };
        if let Some(event) = event {
            match event {
                MainEvent::Input(Input::Request(buf)) => {
                    let response = match serde_json::from_slice(&buf) {
                        Ok(v) => request(v, &paths, &mut sessions, &mut analysis, &mut waits),
                        Err(_) => Some(error(-32700, "Parse error")),
                    };
                    if let Some(value) = response {
                        writeln!(output, "{value}")?;
                        output.flush()?;
                    }
                }
                MainEvent::Input(Input::Oversized) => {
                    writeln!(output, "{}", error(-32600, "Request exceeds 1 MiB"))?;
                    output.flush()?;
                }
                MainEvent::Input(Input::Failed(e)) => return Err(anyhow::anyhow!(e)),
                MainEvent::Input(Input::Eof) => {
                    eof = true;
                    waits.cancel_all();
                    analysis.cancel_all();
                    drop(std::mem::take(&mut sessions));
                }
                MainEvent::Analysis(analysis::Event::Reply(id, result)) => {
                    analysis.pending.remove(&id.to_string());
                    writeln!(
                        output,
                        "{}",
                        json!({"jsonrpc":"2.0","id":id,"result":result})
                    )?;
                    output.flush()?;
                }
                MainEvent::Analysis(analysis::Event::Progress(token, elapsed)) => {
                    writeln!(
                        output,
                        "{}",
                        json!({"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":token,"progress":elapsed,"message":"analysis elapsed seconds"}})
                    )?;
                    output.flush()?;
                }
            }
        }
    }
}
