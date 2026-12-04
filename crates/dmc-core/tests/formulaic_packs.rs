use std::collections::HashSet;
use std::path::PathBuf;

use dmc_core::{ContentPack, Event, EventSource, TriggerEngine};

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

fn load_events(path: &std::path::Path) -> Vec<Event> {
    let raw = std::fs::read_to_string(path).expect("read replay events");
    raw.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_str::<Event>(line).expect("parse replay event"))
        .collect()
}

fn assert_pack_observability(pack: &ContentPack, expected_game: &str, min_rules: usize) {
    assert!(
        pack.rules.len() >= min_rules,
        "pack {} should have >= {min_rules} rules, got {}",
        pack.manifest.id,
        pack.rules.len()
    );
    let allowed_kinds: HashSet<&str> = ["ocr_hit", "ocr_hud", "roi_change"].into_iter().collect();
    let mut ids = HashSet::new();
    for rule in &pack.rules {
        assert!(ids.insert(rule.id.as_str()), "duplicate rule id {}", rule.id);
        assert_eq!(rule.game.as_deref(), Some(expected_game));
        assert!(
            !rule.event_kinds.is_empty(),
            "rule {} must declare explicit observable event_kinds",
            rule.id
        );
        for kind in &rule.event_kinds {
            assert!(
                allowed_kinds.contains(kind.as_str()),
                "rule {} uses non-observable event kind {kind}",
                rule.id
            );
        }
        assert!(
            !rule.description.trim().is_empty(),
            "rule {} must document video provenance",
            rule.id
        );
        assert!(
            !rule.actions.is_empty(),
            "rule {} must emit at least one action",
            rule.id
        );
    }
}

#[test]
fn limbus_formulaic_pack_loads_and_triggers_every_rule() {
    let pack_dir = workspace_root().join("examples").join("formulaic-limbus");
    let pack = ContentPack::load_dir(&pack_dir).expect("load limbus pack");
    pack.validate_assets().expect("validate pack assets");
    assert_pack_observability(&pack, "limbus", 8);

    // Deterministic copy (probability=1.0) ensures every single rule is reachable via replay-events.jsonl.
    let mut det_pack = pack.clone();
    for rule in &mut det_pack.rules {
        rule.probability = 1.0;
    }
    let mut engine = TriggerEngine::new();
    engine.load_pack(&det_pack);

    let events = load_events(&pack_dir.join("replay-events.jsonl"));
    let mut fired_ids = HashSet::new();
    for ev in &events {
        for act in engine.process(ev) {
            fired_ids.insert(act.rule_id);
        }
    }

    let expected_ids: HashSet<String> = pack.rules.iter().map(|r| r.id.clone()).collect();
    let missed: Vec<_> = expected_ids.difference(&fired_ids).cloned().collect();
    assert!(
        missed.is_empty(),
        "limbus rules never fired in deterministic replay: {missed:?}"
    );

    // Stale-state guard: an unrelated ocr_hud after an ocr_hit must NOT re-trigger text-only rules.
    let mut guard_engine = TriggerEngine::new();
    guard_engine.load_pack(&det_pack);
    let _ = guard_engine.process(
        &Event::new(EventSource::CaptureOcr, "limbus", "ocr_hud", 1.0)
            .with_field("turn", 1i64)
            .with_field("sp", 10i64)
            .with_field("floor", 1i64),
    );
    let hit_actions = guard_engine.process(
        &Event::new(EventSource::CaptureOcr, "limbus", "ocr_hit", 5.0).with_field("text", "侵蚀 警告"),
    );
    assert!(
        hit_actions.iter().any(|a| a.rule_id == "limbus_sanity_corrosion"),
        "expected corrosion rule to fire on ocr_hit text"
    );
    let stale_actions = guard_engine.process(
        &Event::new(EventSource::CaptureOcr, "limbus", "ocr_hud", 60.0).with_field("sp", 15i64),
    );
    assert!(
        stale_actions.is_empty(),
        "stale ocr_hit text must not trigger on later ocr_hud: {stale_actions:?}"
    );
}

#[test]
fn zzz_formulaic_pack_loads_and_triggers_every_rule() {
    let pack_dir = workspace_root().join("examples").join("formulaic-zzz");
    let pack = ContentPack::load_dir(&pack_dir).expect("load zzz pack");
    pack.validate_assets().expect("validate pack assets");
    assert_pack_observability(&pack, "zzz", 8);

    let mut det_pack = pack.clone();
    for rule in &mut det_pack.rules {
        rule.probability = 1.0;
    }
    let mut engine = TriggerEngine::new();
    engine.load_pack(&det_pack);

    let events = load_events(&pack_dir.join("replay-events.jsonl"));
    let mut fired_ids = HashSet::new();
    for ev in &events {
        for act in engine.process(ev) {
            fired_ids.insert(act.rule_id);
        }
    }

    let expected_ids: HashSet<String> = pack.rules.iter().map(|r| r.id.clone()).collect();
    let missed: Vec<_> = expected_ids.difference(&fired_ids).cloned().collect();
    assert!(
        missed.is_empty(),
        "zzz rules never fired in deterministic replay: {missed:?}"
    );

    // Stale-state guard: an ocr_hit with "侵蚀" followed by unrelated ocr_hud after cooldown must not re-fire.
    let mut guard_engine = TriggerEngine::new();
    guard_engine.load_pack(&det_pack);
    let _ = guard_engine.process(
        &Event::new(EventSource::CaptureOcr, "zzz", "ocr_hud", 1.0)
            .with_field("hp_ratio", 1.0)
            .with_field("corruption_count", 1i64),
    );
    let hit_actions = guard_engine.process(
        &Event::new(EventSource::CaptureOcr, "zzz", "ocr_hit", 5.0).with_field("text", "侵蚀症状 压力值"),
    );
    assert!(
        hit_actions
            .iter()
            .any(|a| a.rule_id == "zzz_hollow_corruption_alert"),
        "expected corruption alert on ocr_hit"
    );
    let stale_actions = guard_engine.process(
        &Event::new(EventSource::CaptureOcr, "zzz", "ocr_hud", 60.0).with_field("corruption_count", 1i64),
    );
    assert!(
        stale_actions.is_empty(),
        "stale ocr_hit text must not trigger on later ocr_hud: {stale_actions:?}"
    );
}
