use crate::recording::{self, Control, RecordArgs};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, atomic::Ordering},
    thread::JoinHandle,
    time::{Duration, Instant},
};

struct Session {
    series_root: Option<std::path::PathBuf>,
    target_path: std::path::PathBuf,
    began: Instant,
    max_wall: Duration,
    id: String,
    control: Arc<Control>,
    result: Arc<Mutex<Option<Value>>>,
    worker: JoinHandle<()>,
}
#[derive(Default)]
pub struct Sessions {
    active: Option<Session>,
    history: VecDeque<Value>,
}
impl Sessions {
    pub fn mark(&mut self, id: &str, request: crate::recording::markers::Request) -> Result<Value> {
        request.validate()?;
        self.reap();
        let s = self.active.as_ref().filter(|s| s.id == id).ok_or_else(|| {
            anyhow::anyhow!("recording is not active; inspect its terminal markers/timeline")
        })?;
        let mut ledger = s
            .control
            .markers
            .lock()
            .map_err(|_| anyhow::anyhow!("marker queue lock poisoned"))?;
        if let Some(value) = ledger.existing(&request)? {
            return Ok(
                json!({"receipt":value,"next":"inspect recording_status.markers for native acknowledgement"}),
            );
        }
        ensure!(
            s.control.phase.load(Ordering::Relaxed) == 1
                && s.control.samples.load(Ordering::Relaxed) > 0
                && !s.control.stop.load(Ordering::Relaxed)
                && !s.control.cancel.load(Ordering::Relaxed)
                && !s.control.paused.load(Ordering::Relaxed),
            "markers require a ready, unpaused recording"
        );
        let receipt = ledger.submit(request)?;
        Ok(
            json!({"receipt":receipt,"next":"queued, not yet an anchor; inspect recording_status.markers for recorded acknowledgement and original observation ID; never repeat UI input"}),
        )
    }
    pub fn start_series(&mut self, a: crate::series::SeriesArgs) -> Result<Value> {
        a.validate()?;
        self.reap();
        if let Some(root) = self.active.as_ref().and_then(|s| s.series_root.clone()) {
            let old = crate::series::read_index(&root)?;
            if a.request_id.is_some() && a.request_id == old.request_id {
                let mut normalized = a.clone();
                normalized.output_dir = a.output_dir.canonicalize()?;
                ensure!(
                    serde_json::to_value(normalized)? == serde_json::to_value(old.request)?,
                    "request_id parameters conflict"
                );
                let id = self
                    .active
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("session disappeared"))?
                    .id
                    .clone();
                return self.status(&id);
            }
        }
        self.idle()?;
        let a_wall = Duration::from_secs_f64(a.max_wall_seconds as f64 + a.delay);
        let plan = crate::series::create(&a)?;
        let id = plan.index.session_id.clone();
        if plan.index.state != "starting" || plan.index.owner_pid != std::process::id() {
            let terminal = matches!(
                plan.index.state.as_str(),
                "completed" | "partial" | "failed" | "cancelled"
            );
            return Ok(
                json!({"session_id":id,"terminal":terminal,"existing":true,"owned_by_this_connection":false,"result":crate::series::inspect(&plan.directory,0,16)?,"next":"inspect this group; control remains with its original connection, or recover after the owner exits"}),
            );
        }
        let control = Arc::new(Control::default());
        *control
            .series
            .lock()
            .map_err(|_| anyhow::anyhow!("series progress lock poisoned"))? = Some(
            json!({"directory":plan.directory,"index":plan.directory.join("recording.json"),"next_poll_ms":1000}),
        );
        let root = plan.directory.clone();
        let c = control.clone();
        let result = Arc::new(Mutex::new(None));
        let target = result.clone();
        let worker=std::thread::Builder::new().name("framelet-series".into()).spawn(move||{
            let outcome=match crate::runtime::guard("series.host",||crate::series::run(&plan,&c,||false)){
                Ok(value)=>json!({"state":value["state"],"recording":value}),
                Err(e)=>{let failure=crate::runtime::report("series.host",&e);json!({"state":"failed","directory":plan.directory,"index":plan.directory.join("recording.json"),"error":format!("{e:#}"),"failure":failure,"next":"recover the group after worker exits"})}
            };
            if let Ok(mut slot)=target.lock(){*slot=Some(outcome)}else{crate::runtime::report("series.result",&anyhow::anyhow!("result lock poisoned"));}
        })?;
        self.active = Some(Session {
            series_root: Some(root.clone()),
            target_path: root.clone(),
            began: Instant::now(),
            max_wall: a_wall,
            id: id.clone(),
            control,
            result,
            worker,
        });
        Ok(
            json!({"session_id":id,"terminal":false,"state":"starting","directory":root,"index":root.join("recording.json"),"next":"poll status until recording; stop saves all valid parts"}),
        )
    }
    fn reap(&mut self) {
        if self.active.as_ref().is_some_and(|s| s.worker.is_finished()) {
            let Some(s) = self.active.take() else {
                return;
            };
            let joined = s.worker.join();
            if let Ok(mut ledger) = s.control.markers.lock() {
                ledger.terminal(
                    "recording ended before marker acknowledgement; inspect saved timeline",
                );
            }
            let result = if joined.is_err() {
                let failure = crate::runtime::report(
                    "recording.join",
                    &anyhow::anyhow!("recording worker panicked"),
                );
                json!({"state":"failed","error":"recording worker panicked","failure":failure})
            } else {
                s.result
                    .lock()
                    .ok()
                    .and_then(|mut value| value.take())
                    .unwrap_or_else(
                        || {
                            let failure = crate::runtime::report("recording.result", &anyhow::anyhow!("recording result unavailable"));
                            json!({"state":"failed","error":"recording result unavailable","failure":failure})
                        },
                    )
            };
            self.history
                .push_back(json!({"session_id":s.id,"terminal":true,"result":result,"markers":s.control.markers.lock().map(|l|l.snapshot()).unwrap_or_else(|_|json!({"error":"marker ledger unavailable"}))}));
            if self.history.len() > 16 {
                self.history.pop_front();
            }
        }
    }
    pub fn active_target(&mut self) -> Option<std::path::PathBuf> {
        self.reap();
        self.active.as_ref().map(|s| s.target_path.clone())
    }
    pub fn idle(&mut self) -> Result<()> {
        self.reap();
        ensure!(
            self.active.is_none(),
            "a recording is active; stop or cancel it first"
        );
        Ok(())
    }
    pub fn start(&mut self, a: RecordArgs) -> Result<Value> {
        self.idle()?;
        recording::validate(&a)?;
        let wall = a.duration + a.delay;
        let id = crate::identity::new_id()?;
        let control = Arc::new(Control::default());
        let c = control.clone();
        let result = Arc::new(Mutex::new(None));
        let target = result.clone();
        let target_path = a.output.clone();
        let worker=std::thread::Builder::new().name("framelet-capture".into()).spawn(move||{
            let outcome=match crate::runtime::guard("recording.worker",||recording::run(&a,&c,||false)) {
                Ok(stats)=>json!({"state":"completed","recording":stats}),
                Err(e)=>{let failure=crate::runtime::report("recording.worker",&e);json!({"output":a.output,"pending":crate::transaction::pending(&a.output),"failure":failure,"state":if c.cancel.load(Ordering::Relaxed){"cancelled"}else{"failed"},"error":format!("{e:#}")})},
            };
            if let Ok(mut value)=target.lock(){*value=Some(outcome);}else{crate::runtime::report("recording.result",&anyhow::anyhow!("result lock poisoned"));}
        })?;
        self.active = Some(Session {
            series_root: None,
            target_path,
            began: Instant::now(),
            max_wall: Duration::from_secs_f64(wall),
            id: id.clone(),
            control,
            result,
            worker,
        });
        Ok(
            json!({"session_id":id,"state":"starting","terminal":false,"next":"poll recording_status until recording, then operate the UI; stop_recording saves; cancel_recording discards unfinished output"}),
        )
    }
    pub fn wait_check(&mut self, id: &str) -> Result<(bool, bool)> {
        self.reap();
        if let Some(s) = self.active.as_ref().filter(|s| s.id == id) {
            let phase = s.control.phase.load(Ordering::Relaxed);
            let stop_or_cancel =
                s.control.stop.load(Ordering::Relaxed) || s.control.cancel.load(Ordering::Relaxed);
            let ready =
                !stop_or_cancel && phase == 1 && s.control.samples.load(Ordering::Relaxed) > 0;
            return Ok((false, ready));
        }
        if self.history.iter().any(|s| s["session_id"] == id) {
            return Ok((true, false));
        }
        anyhow::bail!("unknown or expired session_id")
    }
    pub fn status(&mut self, id: &str) -> Result<Value> {
        self.reap();
        if let Some(s) = self.active.as_ref().filter(|s| s.id == id) {
            let state = match s.control.phase.load(Ordering::Relaxed) {
                0 => "starting",
                1 => "recording",
                2 => "paused",
                _ => "finalizing",
            };
            let state = if s.control.stop.load(Ordering::Relaxed)
                || s.control.cancel.load(Ordering::Relaxed)
            {
                "finalizing"
            } else {
                state
            };
            return Ok(
                json!({"session_id":id,"terminal":false,"state":state,"ready":state=="recording"&&s.control.samples.load(Ordering::Relaxed)>0,"next_poll_ms":if state=="starting"||state=="finalizing"{100}else{1000},"wall_remaining_ms":s.max_wall.saturating_sub(s.began.elapsed()).as_millis(),"samples":s.control.samples.load(Ordering::Relaxed),"recorded_ms":s.control.elapsed_ms.load(Ordering::Relaxed),"markers":s.control.markers.lock().map(|l|l.snapshot()).unwrap_or_else(|_|json!({"error":"marker ledger unavailable"})),"series":s.control.series.lock().ok().and_then(|v|v.clone())}),
            );
        }
        self.history
            .iter()
            .find(|s| s["session_id"] == id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("unknown or expired session_id"))
    }
    pub fn action(&mut self, id: &str, action: &str) -> Result<Value> {
        ensure!(
            ["pause", "resume", "stop", "cancel"].contains(&action),
            "unknown action"
        );
        self.reap();
        // Terminal stop/cancel is idempotent; never delete an already published recording.
        if self.history.iter().any(|s| s["session_id"] == id) {
            return self.status(id);
        }
        let s = self
            .active
            .as_ref()
            .filter(|s| s.id == id)
            .ok_or_else(|| anyhow::anyhow!("unknown session_id"))?;
        // The first terminal intent wins. A late cancel must not change an
        // accepted save into data loss, nor may pause resurrect finalization.
        if s.control.stop.load(Ordering::Relaxed) || s.control.cancel.load(Ordering::Relaxed) {
            return self.status(id);
        }
        match action {
            "pause" => s.control.paused.store(true, Ordering::Relaxed),
            "resume" => s.control.paused.store(false, Ordering::Relaxed),
            "stop" => s.control.stop.store(true, Ordering::Relaxed),
            "cancel" => s.control.cancel.store(true, Ordering::Relaxed),
            _ => anyhow::bail!("unknown action"),
        }
        self.status(id)
    }
}
impl Drop for Sessions {
    fn drop(&mut self) {
        if let Some(s) = &self.active {
            if s.control.stop.load(Ordering::Relaxed) || s.control.cancel.load(Ordering::Relaxed) {
                // Preserve a stop/cancel already accepted before disconnect.
            } else if s.series_root.is_some() {
                s.control.stop.store(true, Ordering::Relaxed);
            } else {
                s.control.cancel.store(true, Ordering::Relaxed);
            }
            let timeout = if s.series_root.is_some() {
                crate::worker::SERIES_STOP_TIMEOUT + Duration::from_secs(2)
            } else {
                crate::worker::SINGLE_STOP_TIMEOUT + Duration::from_secs(2)
            };
            let wait = Instant::now();
            while !s.worker.is_finished() && wait.elapsed() < timeout {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        self.reap();
    }
}
