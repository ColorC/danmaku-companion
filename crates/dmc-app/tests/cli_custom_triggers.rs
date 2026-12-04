//! End-to-end: `dmc live --source external` with a simulated mod client on the TCP ingress and
//! a read-only memory trigger pointed at THIS test process. Both drive the same rule chain.
#![cfg(windows)]

use std::io::Write;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicI32, AtomicPtr, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use dmc_custom_signal::memory::module_base;

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

#[repr(C)]
struct Unit {
    _id: i64,
    hp: AtomicI32,
}

static STAGE: AtomicI32 = AtomicI32::new(1);
static UNIT: AtomicPtr<Unit> = AtomicPtr::new(std::ptr::null_mut());

fn read_log(path: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

fn wait_for(path: &Path, what: &str, pred: impl Fn(&[serde_json::Value]) -> bool) -> Vec<serde_json::Value> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let lines = read_log(path);
        if pred(&lines) {
            return lines;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}; log={lines:#?}");
        thread::sleep(Duration::from_millis(50));
    }
}

fn danmaku_texts(lines: &[serde_json::Value]) -> Vec<String> {
    lines
        .iter()
        .filter(|l| l["kind"] == "danmaku")
        .filter_map(|l| l["text"].as_str().map(str::to_owned))
        .collect()
}

#[test]
fn external_mode_mod_ingress_and_memory_reader_drive_rules_and_story_anchor() {
    let bin = env!("CARGO_BIN_EXE_dmc-console");
    let root = workspace_root();
    let tmp = tempfile::tempdir().unwrap();
    let log_path = tmp.path().join("events.jsonl");
    let metrics_path = tmp.path().join("metrics.json");

    // Memory target = this test process: STAGE (direct static) and UNIT->hp (pointer chain).
    let unit: &'static Unit = Box::leak(Box::new(Unit {
        _id: 7,
        hp: AtomicI32::new(100),
    }));
    UNIT.store(unit as *const Unit as *mut Unit, Ordering::SeqCst);
    let exe = std::env::current_exe().unwrap();
    let exe_name = exe.file_name().unwrap().to_string_lossy().into_owned();
    let pid = std::process::id();
    let base = module_base(pid, &exe_name).expect("own module base");
    let cfg = serde_json::json!({
        "id": "self-test",
        "game": "demo",
        "process": exe_name,
        "pid": pid,
        "interval_ms": 20,
        "fields": [
            {"name": "stage", "base_offset": format!("0x{:X}", &STAGE as *const _ as u64 - base), "type": "i32"},
            {"name": "hp", "base_offset": format!("0x{:X}", &UNIT as *const _ as u64 - base),
             "offsets": [std::mem::offset_of!(Unit, hp)], "type": "i32"}
        ]
    });
    let cfg_path = tmp.path().join("mem.json");
    std::fs::write(&cfg_path, cfg.to_string()).unwrap();

    let mut child = Command::new(bin)
        .args([
            "live",
            "--source",
            "external",
            "--game",
            "demo",
            "--pack",
            root.join("examples/custom-triggers-demo").to_str().unwrap(),
            "--ingress",
            "127.0.0.1:0",
            "--memory-config",
            cfg_path.to_str().unwrap(),
            "--dry-run",
            "--no-audio",
            "--stop-after",
            "6",
            "--event-log",
            log_path.to_str().unwrap(),
            "--metrics-file",
            metrics_path.to_str().unwrap(),
        ])
        .spawn()
        .expect("spawn dmc-console live --source external");

    let lines = wait_for(&log_path, "live_started", |l| l.iter().any(|x| x["kind"] == "live_started"));
    let started = lines.iter().find(|x| x["kind"] == "live_started").unwrap();
    assert_eq!(started["source_mode"], "external");
    let addr = started["ingress_addr"].as_str().expect("ingress_addr").to_owned();

    // Initial memory reads arrive (stage=1, hp=100) before we change anything.
    wait_for(&log_path, "initial memory reads", |l| {
        l.iter().filter(|x| x["kind"] == "signal" && x["source"] == "memory_read").count() >= 3
    });

    // Simulated mod client.
    let mut sock = TcpStream::connect(&addr).expect("connect ingress");
    let push = [
        r#"{"kind":"story_line","fields":{"story_id":"demo_story","line_index":2,"speaker":"但丁","text":"滴答"}}"#,
        r#"{"source":"limbus_mod","kind":"limbus.battle.clash","fields":{"result":"win","speaker":"以实玛利"}}"#,
        r#"{"source":"limbus_mod","kind":"limbus.battle.clash","fields":{"result":"lose"}}"#,
        r#"this is not json"#,
    ];
    for line in push {
        sock.write_all(line.as_bytes()).unwrap();
        sock.write_all(b"\n").unwrap();
    }
    sock.flush().unwrap();

    // Game state changes in memory.
    unit.hp.store(20, Ordering::SeqCst);
    STAGE.store(2, Ordering::SeqCst);

    let expected = [
        "[固定弹幕] mod 直推锚点：第 2 句",
        "这句不用 OCR 也能对上",
        "拼点赢了！以实玛利 稳住",
        "拼点输了，45 理智警告",
        "血线告急（内存读到 HP=20）",
        "进入第 2 关",
    ];
    let lines = wait_for(&log_path, "all danmaku", |l| {
        let got = danmaku_texts(l);
        expected.iter().all(|e| got.iter().any(|g| g == e))
    });
    drop(sock);

    let anchor = lines
        .iter()
        .find(|x| x["kind"] == "anchor")
        .expect("external anchor logged");
    assert_eq!(anchor["transition"], "external");
    assert_eq!(anchor["story_id"], "demo_story");
    assert_eq!(anchor["line_index"], 2);
    // stage=1 → first read must not fire the "changed" rule.
    assert!(!danmaku_texts(&lines).iter().any(|t| t == "进入第 1 关"));

    let status = child.wait().expect("wait dmc live");
    assert!(status.success(), "dmc live exited with {status}");
    let metrics: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&metrics_path).unwrap()).unwrap();
    assert_eq!(metrics["source_mode"], "external");
    assert_eq!(metrics["story_anchors_emitted"], 1);
    let ct = &metrics["custom_trigger_telemetry"];
    assert_eq!(ct["ingress"]["events_accepted"], 3, "{ct:#}");
    assert_eq!(ct["ingress"]["lines_rejected"], 1, "{ct:#}");
    assert_eq!(ct["memory"][0]["attach_count"], 1, "{ct:#}");
    assert_eq!(ct["memory"][0]["attached_pid"], pid, "{ct:#}");
    for rule in ["mod_clash_win", "mod_clash_lose", "mem_hp_low", "mem_stage_changed"] {
        assert_eq!(metrics["rules_fired"][rule], 1, "rule {rule}: {:#}", metrics["rules_fired"]);
    }
}

#[test]
fn external_mode_requires_a_custom_source_and_memory_config_refuses_anti_cheat_clients() {
    let bin = env!("CARGO_BIN_EXE_dmc-console");
    let root = workspace_root();
    let pack = root.join("examples/custom-triggers-demo");
    let out = Command::new(bin)
        .args(["live", "--source", "external", "--pack", pack.to_str().unwrap(), "--dry-run"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(text.contains("--ingress"), "{text}");

    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("ak.json");
    std::fs::write(
        &cfg,
        r#"{"game":"arknights","process":"Arknights.exe","fields":[{"name":"a","base_offset":0,"type":"i32"}]}"#,
    )
    .unwrap();
    let out = Command::new(bin)
        .args([
            "live",
            "--source",
            "external",
            "--pack",
            pack.to_str().unwrap(),
            "--memory-config",
            cfg.to_str().unwrap(),
            "--dry-run",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(text.contains("anti-cheat"), "{text}");
}
