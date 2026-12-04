use std::path::PathBuf;

use dmc_core::event::load_event_jsonl_file;
use dmc_core::*;

fn examples_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("examples")
}

#[test]
fn arknights_pack_enforces_p0_guards_and_p1_chorus_structure() {
    let pack_dir = examples_dir().join("formulaic-arknights");
    let pack = ContentPack::load_dir(&pack_dir).expect("load formulaic-arknights");
    assert!(pack.rules.len() >= 40, "expected upgraded rule count");

    // 1. Structural P0 verification across all rules in pack
    for rule in &pack.rules {
        if rule.event_kinds.iter().any(|k| k == "roi_change") {
            let has_field_age = rule
                .conditions
                .iter()
                .any(|c| matches!(c, Condition::FieldAge { field, .. } if field == "enemy_total"));
            assert!(
                has_field_age,
                "roi_change rule '{}' must guard with FieldAge(enemy_total)",
                rule.id
            );
        }
        if rule.tags.iter().any(|t| t == "rogue_is") && rule.id != "ak_mode_detect_rogue_is" {
            assert!(
                rule.required_modes.iter().any(|m| m == "rogue_is"),
                "rogue_is rule '{}' must require rogue_is mode gate",
                rule.id
            );
        }
        // P1/W12 structural check: every enabled danmaku-emitting rule uses >=2 pools
        let is_control_rule = rule.tags.iter().any(|t| t == "control");
        if rule.enabled && !is_control_rule && !rule.actions.is_empty() {
            assert!(
                rule.actions.len() >= 2,
                "rule '{}' should emit situational/entity + chorus pools",
                rule.id
            );
        }
    }

    // 2. P0-1: Pre-battle loading flash at t=5s MUST NOT trigger screen_nuke_flash or action_flurry
    let mut engine = TriggerEngine::new();
    engine.load_pack(&pack);
    for t in [4.0, 5.0, 6.0] {
        let ev = Event::new(EventSource::CaptureOcr, "arknights", "roi_change", t)
            .with_field("roi_name", "battlefield")
            .with_field("diff_ratio", 0.98)
            .with_field("diff_mad", 65.0);
        let acts = engine.process(&ev);
        assert!(
            acts.is_empty(),
            "pre-battle roi_change at t={t} must not fire, got: {acts:?}"
        );
    }

    // 3. P0-3: Continuous 1X speed across 10 minutes MUST NOT trigger speed_1x_serious
    let hud_seed = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 10.0)
        .with_field("enemy_total", 40i64)
        .with_field("enemy_defeated", 0i64);
    engine.process(&hud_seed);
    for (t, txt) in [(11.0, "1X"), (120.0, "1X ||"), (300.0, "1×"), (533.0, "1X")] {
        let ev = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", t)
            .with_field("roi_name", "top_right")
            .with_field("text", txt);
        let acts = engine.process(&ev);
        assert!(
            !acts.iter().any(|a| a.rule_id == "ak_battle_speed_1x_serious"),
            "continuous 1X at t={t} must not trigger speed_1x_serious"
        );
    }
    // Now real 2X -> 1X transition triggers exactly once, then stays silent while remaining 1X
    let ev_2x = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 540.0)
        .with_field("roi_name", "top_right")
        .with_field("text", "2X");
    engine.process(&ev_2x);
    let ev_1x = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 545.0)
        .with_field("roi_name", "top_right")
        .with_field("text", "1X");
    let acts_switch = engine.process(&ev_1x);
    assert!(
        acts_switch.iter().any(|a| a.rule_id == "ak_battle_speed_1x_serious"),
        "real 2X->1X transition must trigger speed_1x_serious"
    );
    let ev_1x_later = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 660.0)
        .with_field("roi_name", "top_right")
        .with_field("text", "1X ||");
    assert!(
        !engine
            .process(&ev_1x_later)
            .iter()
            .any(|a| a.rule_id == "ak_battle_speed_1x_serious"),
        "staying in 1X past cooldown must not re-fire speed_1x_serious"
    );

    // 4. P0-2: Real battle replay fires ZERO rogue_is rules; real rogue replay activates rogue_is and fires them
    let battle_events = load_event_jsonl_file(&pack_dir.join("replay-battle-h15-4.jsonl"))
        .expect("load battle replay");
    let mut b_engine = TriggerEngine::new();
    b_engine.load_pack(&pack);
    let mut battle_total = 0usize;
    for ev in &battle_events {
        let acts = b_engine.process(ev);
        for a in &acts {
            assert!(
                !a.rule_id.starts_with("ak_is_"),
                "rogue rule '{}' leaked into normal battle replay!",
                a.rule_id
            );
        }
        battle_total += acts.len();
    }
    assert!(battle_total >= 50, "expected healthy battle density, got {battle_total}");
    assert!(!b_engine.is_mode_active("arknights", "rogue_is"));

    let rogue_events = load_event_jsonl_file(&pack_dir.join("replay-rogue-is.jsonl"))
        .expect("load rogue replay");
    let mut r_engine = TriggerEngine::new();
    r_engine.load_pack(&pack);
    let mut rogue_specific = 0usize;
    for ev in &rogue_events {
        for a in r_engine.process(ev) {
            if a.rule_id.starts_with("ak_is_") {
                rogue_specific += 1;
            }
        }
    }
    assert!(r_engine.is_mode_active("arknights", "rogue_is"));
    assert!(rogue_specific >= 20, "expected rogue_is rules to fire in rogue replay, got {rogue_specific}");
}

#[test]
fn arknights_w12_entity_awareness_neutral_restraint_and_blackout_cutoff() {
    let pack_dir = examples_dir().join("formulaic-arknights");
    let pack = ContentPack::load_dir(&pack_dir).expect("load formulaic-arknights");
    assert!(
        !pack.named_pools.is_empty(),
        "expected built-in sample entity pools in manifest.tracks.pools"
    );

    let mut engine = TriggerEngine::with_seed(20261204);
    engine.load_pack(&pack);

    // Seed active battle state
    let seed = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 10.0)
        .with_field("enemy_total", 40i64)
        .with_field("enemy_defeated", 2i64)
        .with_field("enemy_remaining", 38i64)
        .with_field("enemy_progress", 0.05f64)
        .with_field("deploy_limit", 6i64);
    engine.process(&seed);

    // 1. Selecting an operator WITH a sample pool (伊内丝) fires entity-specific danmaku
    let select_ines = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 15.0)
        .with_field("selected_operator", "伊内丝");
    let ines_acts = engine.process(&select_ines);
    assert!(
        ines_acts.iter().any(|a| {
            a.rule_id == "ak_battle_entity_operator_focus"
                && matches!(&a.action, ResolvedAction::Danmaku(d) if d.text.contains("伊内丝"))
        }),
        "expected 伊内丝 entity danmaku, got: {ines_acts:?}"
    );

    // 2. Viewing static skill panel of an operator WITHOUT a pool stays silent (no generic praise!)
    let select_unknown = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 20.0)
        .with_field("selected_operator", "石英");
    assert!(engine.process(&select_unknown).is_empty());
    let static_panel = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 20.5)
        .with_field("roi_name", "center_banner")
        .with_field("text", "自动回复 攻击力 生命 621/621");
    assert!(
        engine.process(&static_panel).is_empty(),
        "static skill panel without pool must stay silent instead of spamming praise"
    );

    // 3. Stage code JT8-3 triggers real JT8-3 stage meme via CompareOp::In + FieldDanmakuPool
    let stage_ev = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 25.0)
        .with_field("stage_code", "JT8-3");
    let stage_acts = engine.process(&stage_ev);
    assert!(
        stage_acts.iter().any(|a| a.rule_id == "ak_battle_entity_stage_context"),
        "expected JT8-3 stage rule to fire, got: {stage_acts:?}"
    );

    // 4. Black screen transition fires CancelPending immediately
    let blackout = Event::new(EventSource::CaptureOcr, "arknights", "screen_state", 90.0)
        .with_field("is_black", true)
        .with_field("mean_luma", 3.5);
    let cancel_acts = engine.process(&blackout);
    assert!(
        cancel_acts.iter().any(|a| {
            a.rule_id == "ak_battle_blackscreen_cutoff"
                && matches!(a.action, ResolvedAction::CancelPending(_))
        }),
        "expected CancelPending on screen blackout, got: {cancel_acts:?}"
    );

    // 5. While screen is black, fade-to-black roi_change spikes must NOT fire action_flurry
    for dt in [0.0, 0.5] {
        let fade_roi = Event::new(EventSource::CaptureOcr, "arknights", "roi_change", 90.0 + dt)
            .with_field("roi_name", "battlefield")
            .with_field("diff_ratio", 0.72)
            .with_field("diff_mad", 45.0);
        let acts = engine.process(&fade_roi);
        assert!(
            acts.iter().all(|a| a.rule_id != "ak_battle_action_flurry"),
            "fade-to-black roi_change must not fire ak_battle_action_flurry: {acts:?}"
        );
    }
}

#[test]
fn hsr_and_endfield_packs_load_and_replay_cleanly() {
    for (pack_name, replay_name) in [
        ("formulaic-hsr-currency-wars", "replay-currency-wars.jsonl"),
        ("formulaic-endfield", "replay-endfield-boss.jsonl"),
    ] {
        let dir = examples_dir().join(pack_name);
        let pack = ContentPack::load_dir(&dir).expect("load pack");
        let events = load_event_jsonl_file(&dir.join(replay_name)).expect("load replay");
        let mut engine = TriggerEngine::new();
        engine.load_pack(&pack);
        let mut fired = 0usize;
        for ev in &events {
            fired += engine.process(ev).len();
        }
        assert!(fired > 0, "expected {pack_name} to fire on {replay_name}");
    }
}
