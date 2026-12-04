use std::ffi::{c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::maafw_ffi::{MaaFwApi, cstr_to_string};
use crate::pipe_client::NonBlockingPipeClient;
use crate::protocol::{
    DEFAULT_PIPE_NAME, DEFAULT_SHM_NAME, ENV_FRAME_ROI, ENV_PIPE_NAME, ENV_PLUGIN_LOG,
    ENV_SHM_NAME, FrameRoi, MaaFrameRef, MaaPluginEvent, MaaRecognitionDetail, now_unix_ms,
};
use crate::shm::ShmFrameWriter;

static PLUGIN_VERSION_CSTR: &[u8] = b"0.1.0-dmc\0";

fn parse_embedded_reco_detail(details: &Value, hit: bool) -> Option<MaaRecognitionDetail> {
    let rd = details.get("reco_details")?;
    let reco_id = rd
        .get("reco_id")
        .or_else(|| details.get("reco_id"))
        .and_then(Value::as_i64)?;
    let node_name = rd
        .get("name")
        .or_else(|| details.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let algorithm = rd
        .get("algorithm")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let rect = rd
        .get("box")
        .and_then(Value::as_array)
        .and_then(|arr| {
            if arr.len() == 4 {
                Some([
                    arr[0].as_i64()? as i32,
                    arr[1].as_i64()? as i32,
                    arr[2].as_i64()? as i32,
                    arr[3].as_i64()? as i32,
                ])
            } else {
                None
            }
        })
        .unwrap_or([0, 0, 0, 0]);
    let detail = rd.get("detail").cloned().unwrap_or(Value::Null);
    Some(MaaRecognitionDetail {
        reco_id,
        node_name,
        algorithm,
        hit,
        rect,
        detail,
    })
}

struct PluginRuntime {
    client: NonBlockingPipeClient,
    shm_name: String,
    shm_writer: Mutex<Option<ShmFrameWriter>>,
    roi: Option<FrameRoi>,
    seq: AtomicU64,
    events_seen: AtomicU64,
    pid: u32,
}

impl PluginRuntime {
    fn new() -> Self {
        let pipe_name = std::env::var(ENV_PIPE_NAME)
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_PIPE_NAME.to_string());
        let shm_name = std::env::var(ENV_SHM_NAME)
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_SHM_NAME.to_string());
        let roi = std::env::var(ENV_FRAME_ROI)
            .ok()
            .and_then(|s| FrameRoi::parse_pixels(&s));
        let log_path = std::env::var(ENV_PLUGIN_LOG)
            .ok()
            .filter(|s| !s.trim().is_empty());

        let client = NonBlockingPipeClient::start(pipe_name, log_path);
        Self {
            client,
            shm_name,
            shm_writer: Mutex::new(None),
            roi,
            seq: AtomicU64::new(0),
            events_seen: AtomicU64::new(0),
            pid: std::process::id(),
        }
    }

    fn write_cached_frame(&self, api: &MaaFwApi, ctrl: *const c_void) -> Option<MaaFrameRef> {
        if ctrl.is_null() {
            return None;
        }
        let mut guard = self.shm_writer.try_lock().ok()?;
        if guard.is_none() {
            *guard = ShmFrameWriter::create_or_open(&self.shm_name).ok();
        }
        let writer = guard.as_mut()?;
        unsafe {
            api.with_cached_image(ctrl, |raw, w, h, ch, cv_type| {
                writer.write_frame(raw, w, h, ch, cv_type, self.roi)
            })
        }
        .flatten()
    }

    fn emit_lifecycle(&self, message: &str) {
        if !self.client.is_active() {
            return;
        }
        let ev = MaaPluginEvent {
            seq: self.seq.fetch_add(1, Ordering::Relaxed) + 1,
            timestamp_ms: now_unix_ms(),
            pid: self.pid,
            scope: "plugin".to_string(),
            message: message.to_string(),
            details: json!({
                "version": "0.1.0-dmc",
                "shm_name": self.shm_name,
                "roi": self.roi,
                "events_seen": self.events_seen.load(Ordering::Relaxed),
            }),
            recognition: None,
            action: None,
            frame: None,
            callback_us: 0,
            dropped_total: self.client.dropped_total(),
        };
        if let Ok(line) = serde_json::to_string(&ev) {
            self.client.try_send(line);
        }
    }

    fn handle_event(
        &self,
        scope: &str,
        handle: *mut c_void,
        message: *const c_char,
        details_json: *const c_char,
    ) {
        self.events_seen.fetch_add(1, Ordering::Relaxed);

        // FAST PATH: When no consumer is listening on the Named Pipe (and no debug log is configured),
        // return in < 1 microsecond with zero heap allocations and zero MaaFramework queries.
        if !self.client.is_active() {
            return;
        }

        let t0 = Instant::now();
        let msg = unsafe { cstr_to_string(message) };
        let details_str = unsafe { cstr_to_string(details_json) };
        let details: Value = if details_str.is_empty() {
            json!({})
        } else {
            serde_json::from_str(&details_str).unwrap_or(Value::String(details_str))
        };

        let mut recognition = None;
        let mut action = None;
        let mut frame = None;

        if !handle.is_null()
            && let Some(api) = MaaFwApi::get() {
                match scope {
                    "controller" => {
                        // On screencap completion, pull controller cached image (never triggers new screencap).
                        if msg == "Controller.Action.Succeeded"
                            && details.get("action").and_then(Value::as_str) == Some("screencap")
                        {
                            frame = self.write_cached_frame(api, handle);
                        }
                    }
                    "context" => {
                        let is_reco_terminal = msg == "Node.Recognition.Succeeded"
                            || msg == "Node.Recognition.Failed";
                        let is_act_terminal =
                            msg == "Node.Action.Succeeded" || msg == "Node.Action.Failed";

                        if is_reco_terminal || is_act_terminal {
                            let tasker = unsafe { api.context_get_tasker(handle) };
                            if is_reco_terminal {
                                // MaaFramework v6 embeds `reco_details` directly in callback JSON (zero extra FFI).
                                // Fall back to `MaaTaskerGetRecognitionDetail` on older versions or when absent.
                                recognition = parse_embedded_reco_detail(&details, msg == "Node.Recognition.Succeeded")
                                    .or_else(|| {
                                        if tasker.is_null() {
                                            return None;
                                        }
                                        let reco_id = details.get("reco_id").and_then(Value::as_i64)?;
                                        unsafe { api.get_recognition_detail(tasker, reco_id) }
                                    });
                                // Attach (deduplicated) cached frame reference on recognition completion.
                                if !tasker.is_null() {
                                    let ctrl = unsafe { api.tasker_get_controller(tasker) };
                                    frame = self.write_cached_frame(api, ctrl);
                                }
                            }
                            if is_act_terminal && !tasker.is_null()
                                && let Some(action_id) =
                                    details.get("action_id").and_then(Value::as_i64)
                                {
                                    action = unsafe { api.get_action_detail(tasker, action_id) };
                                }
                        }
                    }
                    "tasker"
                        // Only read cached image on task terminal events (at Task.Starting no screenshot exists yet).
                        if (msg == "Tasker.Task.Succeeded" || msg == "Tasker.Task.Failed") => {
                            let ctrl = unsafe { api.tasker_get_controller(handle) };
                            frame = self.write_cached_frame(api, ctrl);
                        }
                    _ => {}
                }
            }

        let ev = MaaPluginEvent {
            seq: self.seq.fetch_add(1, Ordering::Relaxed) + 1,
            timestamp_ms: now_unix_ms(),
            pid: self.pid,
            scope: scope.to_string(),
            message: msg,
            details,
            recognition,
            action,
            frame,
            callback_us: t0.elapsed().as_micros() as u64,
            dropped_total: self.client.dropped_total(),
        };

        if let Ok(line) = serde_json::to_string(&ev) {
            self.client.try_send(line);
        }
    }
}

static RUNTIME: OnceLock<PluginRuntime> = OnceLock::new();

fn runtime() -> &'static PluginRuntime {
    RUNTIME.get_or_init(PluginRuntime::new)
}

#[unsafe(no_mangle)]
pub extern "C" fn GetPluginVersion() -> *const c_char {
    PLUGIN_VERSION_CSTR.as_ptr() as *const c_char
}

#[unsafe(no_mangle)]
pub extern "C" fn GetApiVersion() -> u32 {
    1
}

#[unsafe(no_mangle)]
pub extern "C" fn OnPluginInit() {
    let _ = catch_unwind(|| {
        runtime().emit_lifecycle("Plugin.Init");
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn OnPluginFlush() {
    let _ = catch_unwind(|| {
        if let Some(rt) = RUNTIME.get() {
            rt.client.flush_bounded(Duration::from_millis(50));
        }
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn OnPluginShutdown() {
    let _ = catch_unwind(|| {
        if let Some(rt) = RUNTIME.get() {
            rt.emit_lifecycle("Plugin.Shutdown");
            rt.client.flush_bounded(Duration::from_millis(50));
            rt.client.shutdown();
        }
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn OnResourceEvent(
    handle: *mut c_void,
    message: *const c_char,
    details_json: *const c_char,
    _trans_arg: *mut c_void,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        runtime().handle_event("resource", handle, message, details_json);
    }));
}

#[unsafe(no_mangle)]
pub extern "C" fn OnControllerEvent(
    handle: *mut c_void,
    message: *const c_char,
    details_json: *const c_char,
    _trans_arg: *mut c_void,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        runtime().handle_event("controller", handle, message, details_json);
    }));
}

#[unsafe(no_mangle)]
pub extern "C" fn OnTaskerEvent(
    handle: *mut c_void,
    message: *const c_char,
    details_json: *const c_char,
    _trans_arg: *mut c_void,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        runtime().handle_event("tasker", handle, message, details_json);
    }));
}

#[unsafe(no_mangle)]
pub extern "C" fn OnContextEvent(
    handle: *mut c_void,
    message: *const c_char,
    details_json: *const c_char,
    _trans_arg: *mut c_void,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        runtime().handle_event("context", handle, message, details_json);
    }));
}
