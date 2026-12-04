//! Real `ReadProcessMemory` test against the bundled `dmc-memtest-target` process.
#![cfg(windows)]

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::time::{Duration, Instant};

use dmc_core::{Event, FieldValue};
use dmc_custom_signal::memory::{module_base, MemorySignalSource, MemorySourceConfig};
use dmc_signal::SignalSource;

struct Target {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<std::process::ChildStdout>,
}

impl Target {
    fn cmd(&mut self, c: &str) {
        writeln!(self.stdin, "{c}").unwrap();
        self.stdin.flush().unwrap();
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "ok");
    }
}

fn poll_for(src: &mut MemorySignalSource, pred: impl Fn(&Event) -> bool) -> Vec<Event> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut all = Vec::new();
    while Instant::now() < deadline {
        let mut out = Vec::new();
        src.poll(&mut out).unwrap();
        let hit = out.iter().any(&pred);
        all.extend(out);
        if hit {
            return all;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("timed out; events so far: {all:#?}");
}

fn value_of<'a>(evs: &'a [Event], kind: &str) -> Option<&'a FieldValue> {
    evs.iter().rev().find(|e| e.kind == kind).and_then(|e| e.field("value"))
}

#[test]
fn reads_pointer_chains_in_a_live_process_and_emits_on_change() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_dmc-memtest-target"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn memtest target");
    let stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut first = String::new();
    stdout.read_line(&mut first).unwrap();
    let info: serde_json::Value = serde_json::from_str(&first).unwrap();
    let mut t = Target { child, stdin, stdout };

    let pid = info["pid"].as_u64().unwrap() as u32;
    let exe = info["exe"].as_str().unwrap().to_owned();
    let base = {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(b) = module_base(pid, &exe) {
                break b;
            }
            assert!(Instant::now() < deadline, "module base not found");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    assert_eq!(info["image_base"].as_u64(), Some(base), "Toolhelp module base must equal __ImageBase");
    let rel = |key: &str| info[key].as_u64().unwrap() - base;
    let cfg_json = serde_json::json!({
        "game": "memtest",
        "process": exe,
        "pid": pid,
        "interval_ms": 20,
        "fields": [
            {"name": "stage", "base_offset": format!("0x{:X}", rel("stage_addr")), "type": "i32"},
            {"name": "hp", "base_offset": format!("0x{:X}", rel("player_ptr_addr")), "offsets": [info["off_hp"]], "type": "i32"},
            {"name": "gold", "base_offset": rel("player_ptr_addr"), "offsets": [info["off_gold"]], "type": "i64"},
            {"name": "speed", "base_offset": rel("player_ptr_addr"), "offsets": [info["off_speed"]], "type": "f32", "min_delta": 0.25},
            {"name": "name", "base_offset": rel("player_ptr_addr"), "offsets": [info["off_name"]], "type": "utf8", "max_len": 16, "event_kind": "player_name"}
        ]
    });
    let cfg = MemorySourceConfig::from_json(&cfg_json.to_string()).unwrap();
    let mut src = MemorySignalSource::new(cfg).unwrap();
    src.start().unwrap();

    // Attach + first sample: one event per field.
    let evs = poll_for(&mut src, |e| e.kind == "player_name");
    assert!(evs.iter().any(|e| e.kind == "mem.attached"));
    assert_eq!(value_of(&evs, "mem.stage"), Some(&FieldValue::Int(1)));
    assert_eq!(value_of(&evs, "mem.hp"), Some(&FieldValue::Int(100)));
    assert_eq!(value_of(&evs, "mem.gold"), Some(&FieldValue::Int(5_000_000_000)));
    assert_eq!(value_of(&evs, "mem.speed"), Some(&FieldValue::Float(1.0)));
    assert_eq!(value_of(&evs, "player_name"), Some(&FieldValue::String("Dante".into())));
    let hp_ev = evs.iter().find(|e| e.kind == "mem.hp").unwrap();
    assert_eq!(hp_ev.game, "memtest");
    assert_eq!(hp_ev.source.as_str(), "memory_read");
    assert_eq!(hp_ev.field("hp"), Some(&FieldValue::Int(100)));
    assert_eq!(hp_ev.field("prev"), Some(&FieldValue::Null));

    // Value change → exactly one event with prev.
    t.cmd("hp 42");
    let evs = poll_for(&mut src, |e| e.kind == "mem.hp");
    let hp_ev = evs.iter().find(|e| e.kind == "mem.hp").unwrap();
    assert_eq!(hp_ev.field("value"), Some(&FieldValue::Int(42)));
    assert_eq!(hp_ev.field("prev"), Some(&FieldValue::Int(100)));
    assert!(evs.iter().all(|e| e.kind == "mem.hp"), "unchanged fields must stay silent: {evs:#?}");

    // Below min_delta: silent. Above: event.
    t.cmd("speed 1.1");
    t.cmd("stage 2");
    let evs = poll_for(&mut src, |e| e.kind == "mem.stage");
    assert!(!evs.iter().any(|e| e.kind == "mem.speed"), "{evs:#?}");
    t.cmd("speed 2.0");
    let evs = poll_for(&mut src, |e| e.kind == "mem.speed");
    assert_eq!(value_of(&evs, "mem.speed"), Some(&FieldValue::Float(2.0)));

    // Broken chain (null pointer) → no crash, no bogus event; restored chain resumes.
    t.cmd("null");
    std::thread::sleep(Duration::from_millis(80));
    let mut quiet = Vec::new();
    src.poll(&mut quiet).unwrap();
    assert!(quiet.iter().all(|e| e.kind != "mem.hp"), "{quiet:#?}");
    let failed_before = src.telemetry_snapshot().reads_failed;
    assert!(failed_before > 0);
    t.cmd("hp 7");
    t.cmd("name Ishmael");
    t.cmd("restore");
    let evs = poll_for(&mut src, |e| e.kind == "player_name");
    assert_eq!(value_of(&evs, "mem.hp"), Some(&FieldValue::Int(7)));
    assert_eq!(value_of(&evs, "player_name"), Some(&FieldValue::String("Ishmael".into())));

    // Target exits → detached event.
    writeln!(t.stdin, "exit").unwrap();
    t.stdin.flush().unwrap();
    let _ = t.child.wait();
    let evs = poll_for(&mut src, |e| e.kind == "mem.detached");
    assert!(evs.iter().any(|e| e.kind == "mem.detached"));
    let tel = src.telemetry_snapshot();
    assert_eq!(tel.attach_count, 1);
    assert!(tel.change_events >= 9, "{tel:?}");
    src.stop().unwrap();
}
