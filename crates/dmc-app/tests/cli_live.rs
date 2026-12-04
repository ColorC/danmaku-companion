use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use dmc_maa_plugin::{MaaActionDetail, MaaPluginEvent, MaaRecognitionDetail};

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

#[test]
fn cli_live_list_presets_and_inspect_new_packs() {
    let bin = env!("CARGO_BIN_EXE_dmc-console");
    let root = workspace_root();

    let out = Command::new(bin)
        .args(["live", "--list-presets"])
        .output()
        .expect("run dmc-console live --list-presets");
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("arknights-story"), "stdout={stdout}");
    assert!(stdout.contains("arknights-battle"), "stdout={stdout}");
    assert!(stdout.contains("endfield-maa"), "stdout={stdout}");

    for rel in ["examples/laugh-on-death", "examples/maa-endfield-daily"] {
        let out = Command::new(bin)
            .args(["inspect-pack", root.join(rel).to_str().unwrap()])
            .output()
            .expect("inspect-pack");
        assert!(
            out.status.success(),
            "inspect-pack {rel} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn cli_live_maa_mode_fires_rules_with_zero_capture_and_zero_ocr() {
    let bin = env!("CARGO_BIN_EXE_dmc-console");
    let root = workspace_root();
    let tmp = tempfile::tempdir().expect("tempdir");
    let metrics_path = tmp.path().join("maa_metrics.json");
    let event_log_path = tmp.path().join("maa_events.jsonl");

    let pid = std::process::id();
    let pipe_name = format!(r"\\.\pipe\dmc-maa-test-live-{pid}");
    let shm_name = format!(r"Local\dmc-maa-test-live-shm-{pid}");

    let mut child = Command::new(bin)
        .args([
            "live",
            "--source",
            "maa",
            "--game",
            "endfield",
            "--preset",
            "endfield-maa",
            "--pack",
            root.join("examples/maa-endfield-daily").to_str().unwrap(),
            "--pack",
            root.join("examples/laugh-on-death").to_str().unwrap(),
            "--pipe",
            &pipe_name,
            "--shm",
            &shm_name,
            "--stop-after",
            "3.5",
            "--dry-run",
            "--metrics-file",
            metrics_path.to_str().unwrap(),
            "--event-log",
            event_log_path.to_str().unwrap(),
        ])
        .spawn()
        .expect("spawn dmc-console live --source maa");

    // Connect as mock MaaPlugin client over Named Pipe and push 3 realistic events.
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut pipe_file = None;
    while Instant::now() < deadline {
        match OpenOptions::new().write(true).open(&pipe_name) {
            Ok(f) => {
                pipe_file = Some(f);
                break;
            }
            Err(_) => thread::sleep(Duration::from_millis(50)),
        }
    }
    let mut pipe = pipe_file.expect("connect mock MaaPlugin client to dmc live pipe");

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;

    let evs = vec![
        MaaPluginEvent {
            seq: 1,
            timestamp_ms: now_ms,
            pid: 9999,
            scope: "tasker".into(),
            message: "Tasker.Task.Starting".into(),
            details: serde_json::json!({ "entry": "VisitFriends", "task_id": 1001 }),
            recognition: None,
            action: None,
            frame: None,
            callback_us: 45,
            dropped_total: 0,
        },
        MaaPluginEvent {
            seq: 2,
            timestamp_ms: now_ms + 100,
            pid: 9999,
            scope: "context".into(),
            message: "Node.Recognition.Succeeded".into(),
            details: serde_json::json!({}),
            recognition: Some(MaaRecognitionDetail {
                reco_id: 2001,
                node_name: "VisitFriendsEntry".into(),
                algorithm: "OCR".into(),
                hit: true,
                rect: [100, 200, 120, 40],
                detail: serde_json::json!({
                    "best": { "text": "行动失败", "score": 0.99 },
                    "all": [{ "text": "行动失败", "score": 0.99 }]
                }),
            }),
            action: None,
            frame: None,
            callback_us: 120,
            dropped_total: 0,
        },
        MaaPluginEvent {
            seq: 3,
            timestamp_ms: now_ms + 200,
            pid: 9999,
            scope: "context".into(),
            message: "Node.Action.Succeeded".into(),
            details: serde_json::json!({}),
            recognition: None,
            action: Some(MaaActionDetail {
                action_id: 3001,
                node_name: "VisitFriendsEntry".into(),
                action: "Click".into(),
                success: true,
                rect: [100, 200, 120, 40],
                detail: serde_json::json!({}),
            }),
            frame: None,
            callback_us: 25,
            dropped_total: 0,
        },
    ];

    for ev in &evs {
        let mut line = serde_json::to_string(ev).unwrap();
        line.push('\n');
        pipe.write_all(line.as_bytes()).expect("write pipe event");
        pipe.flush().expect("flush pipe");
        thread::sleep(Duration::from_millis(80));
    }
    drop(pipe);

    let status = child.wait().expect("wait dmc-console");
    assert!(status.success(), "dmc live maa exited with {status}");

    let metrics_text = std::fs::read_to_string(&metrics_path).expect("read metrics_file");
    let m: serde_json::Value = serde_json::from_str(&metrics_text).expect("parse metrics JSON");
    let sig = &m["signal_telemetry"];

    // Hard zero-overhead invariant in MAA mode!
    assert_eq!(sig["source_mode"], "maa");
    assert_eq!(sig["standalone_capture_initialized"], false);
    assert_eq!(sig["standalone_ocr_initialized"], false);
    assert_eq!(sig["capture_frames_arrived"], 0);
    assert_eq!(sig["capture_roi_emitted"], 0);
    assert_eq!(sig["ocr_calls"], 0);
    assert_eq!(sig["maa_events_received"], 3);
    assert_eq!(sig["maa_task_events"], 1);
    assert_eq!(sig["maa_reco_hits"], 1);
    assert_eq!(sig["maa_action_events"], 1);

    // Multi-pack rules fired (both maa-endfield-daily + laugh-on-death!)
    assert!(
        m["danmaku_dispatched"].as_u64().unwrap_or(0) >= 4,
        "expected >=4 danmaku, got {m}"
    );
    assert!(
        m["images_dispatched"].as_u64().unwrap_or(0) >= 2,
        "expected >=2 laugh images, got {m}"
    );
    assert!(
        m["audio_dispatched"].as_u64().unwrap_or(0) >= 1,
        "expected >=1 laugh audio, got {m}"
    );
    assert!(event_log_path.is_file());
}
