use std::path::PathBuf;

use dmc_core::event::{parse_event_jsonl, write_event_jsonl};
use dmc_core::*;

fn make_rule(id: &str, event_kind: &str, text: &str) -> TriggerRule {
    TriggerRule {
        id: id.to_owned(),
        name: id.to_owned(),
        description: String::new(),
        tags: Vec::new(),
        provenance: None,
        game: None,
        event_kinds: vec![event_kind.to_owned()],
        required_modes: Vec::new(),
        activates_modes: Vec::new(),
        deactivates_modes: Vec::new(),
        conditions: Vec::new(),
        probability: 1.0,
        cooldown_secs: 0.0,
        cooldown_group: None,
        group_cooldown_secs: 0.0,
        dedup: DedupPolicy::None,
        priority: 0,
        exclusive: false,
        enabled: true,
        seed_on_first_feed: true,
        actions: vec![ActionTemplate::Danmaku(DanmakuAction {
            text: text.to_owned(),
            mode: DanmakuMode::Scroll,
            color: RgbaColor::WHITE,
            font_size: 28.0,
            delay_secs: 0.0,
            duration_secs: None,
        })],
    }
}

#[test]
fn event_jsonl_roundtrip_and_comments() {
    let input = r#"
# comment line
{"game":"arknights","kind":"death","fields":{"cause":"boss","hp":0,"ratio":0.0,"crit":true},"t":1.5}
// another comment
{"source":"capture_ocr","game":"arknights","kind":"story_line","fields":{"story_id":"ep01","line_index":3},"t":2.0}
"#;
    let events = parse_event_jsonl(input).expect("parse jsonl");
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].source, EventSource::Replay);
    assert_eq!(events[0].field("hp"), Some(&FieldValue::Int(0)));
    assert_eq!(events[0].field("crit"), Some(&FieldValue::Bool(true)));
    assert_eq!(events[1].source, EventSource::CaptureOcr);

    let serialized = write_event_jsonl(&events).expect("serialize jsonl");
    let reparsed = parse_event_jsonl(&serialized).expect("reparse jsonl");
    assert_eq!(events, reparsed);
}

#[test]
fn state_history_and_streaks_with_break_on() {
    let mut engine = TriggerEngine::new();
    let mut streak_rule = make_rule("refresh_streak", "shop_refresh", "连续刷新第{shop_refresh_count}次");
    streak_rule.conditions.push(Condition::ConsecutiveEvents {
        kind: "shop_refresh".into(),
        min_streak: 3,
        break_on: vec!["battle_start".into()],
    });
    engine.add_rule(streak_rule);

    // 1st refresh
    assert!(engine
        .process(&Event::new(EventSource::Replay, "starrail", "shop_refresh", 1.0))
        .is_empty());
    // Unrelated background event should NOT break streak because break_on is explicit
    assert!(engine
        .process(&Event::new(EventSource::Replay, "starrail", "fps_ping", 1.5))
        .is_empty());
    // 2nd refresh
    assert!(engine
        .process(&Event::new(EventSource::Replay, "starrail", "shop_refresh", 2.0))
        .is_empty());
    // 3rd refresh -> fires!
    let actions = engine.process(&Event::new(EventSource::Replay, "starrail", "shop_refresh", 3.0));
    assert_eq!(actions.len(), 1);
    match &actions[0].action {
        ResolvedAction::Danmaku(d) => assert_eq!(d.text, "连续刷新第3次"),
        other => panic!("unexpected action: {other:?}"),
    }

    // battle_start breaks the streak
    assert!(engine
        .process(&Event::new(EventSource::Replay, "starrail", "battle_start", 4.0))
        .is_empty());
    // next refresh starts from streak=1 -> does not fire
    assert!(engine
        .process(&Event::new(EventSource::Replay, "starrail", "shop_refresh", 5.0))
        .is_empty());
}

#[test]
fn recent_event_count_window() {
    let mut engine = TriggerEngine::new();
    let mut rule = make_rule("multi_death", "death", "一分钟内死三次了！");
    rule.conditions.push(Condition::RecentEventCount {
        kind: "death".into(),
        within_secs: 60.0,
        min_count: 3,
    });
    engine.add_rule(rule);

    assert!(engine
        .process(&Event::new(EventSource::Replay, "arknights", "death", 10.0))
        .is_empty());
    assert!(engine
        .process(&Event::new(EventSource::Replay, "arknights", "death", 40.0))
        .is_empty());
    // At t=80.0, t=10.0 is outside 60s window -> only 2 recent deaths
    assert!(engine
        .process(&Event::new(EventSource::Replay, "arknights", "death", 80.0))
        .is_empty());
    // At t=90.0, t=40, 80, 90 are all within 60s -> fires!
    let out = engine.process(&Event::new(EventSource::Replay, "arknights", "death", 90.0));
    assert_eq!(out.len(), 1);
}

#[test]
fn threshold_crossed_and_seed_on_first_feed() {
    let mut engine = TriggerEngine::new();
    let mut low_hp = make_rule("low_hp", "hp_sync", "残血警告");
    low_hp.event_kinds.clear();
    low_hp.seed_on_first_feed = true;
    low_hp.conditions.push(Condition::ThresholdCrossed {
        field: "hp_ratio".into(),
        direction: CrossDirection::Below,
        threshold: 0.25,
    });
    engine.add_rule(low_hp);

    // Mid-session attach already at 0.10 HP: first feed seeds baseline, MUST NOT fire!
    let seed = Event::new(EventSource::CaptureOcr, "arknights", "hp_sync", 0.0)
        .with_field("hp_ratio", 0.10);
    assert!(engine.process(&seed).is_empty());

    // Recover above threshold (0.80)
    let heal = Event::new(EventSource::CaptureOcr, "arknights", "hp_sync", 1.0)
        .with_field("hp_ratio", 0.80);
    assert!(engine.process(&heal).is_empty());

    // Drop across 0.25 -> 0.20: MUST fire!
    let drop = Event::new(EventSource::CaptureOcr, "arknights", "hp_sync", 2.0)
        .with_field("hp_ratio", 0.20);
    assert_eq!(engine.process(&drop).len(), 1);

    // Unrelated event while hp_ratio is still 0.20: MUST NOT re-fire!
    let unrelated = Event::new(EventSource::CaptureOcr, "arknights", "tick", 3.0);
    assert!(engine.process(&unrelated).is_empty());
}

#[test]
fn threshold_levels_multi_gradient_and_reset() {
    let mut engine = TriggerEngine::new();
    let mut bond_rule = make_rule("bond_tiers", "bond_update", "羁绊达到{bond}层");
    bond_rule.seed_on_first_feed = true;
    bond_rule.conditions.push(Condition::ThresholdLevels {
        field: "bond".into(),
        direction: CrossDirection::Above,
        levels: vec![3.0, 5.0, 8.0],
    });
    engine.add_rule(bond_rule);

    // First feed at bond=4 seeds level 3.0 without firing
    assert!(engine
        .process(&Event::new(EventSource::Replay, "arknights", "bond_update", 0.0).with_field("bond", 4i64))
        .is_empty());
    // Bond=4 again -> no new level
    assert!(engine
        .process(&Event::new(EventSource::Replay, "arknights", "bond_update", 1.0).with_field("bond", 4i64))
        .is_empty());
    // Bond=5 -> fires for level 5.0
    assert_eq!(
        engine
            .process(&Event::new(EventSource::Replay, "arknights", "bond_update", 2.0).with_field("bond", 5i64))
            .len(),
        1
    );
    // Bond=6 -> already fired 5.0, below 8.0 -> silent
    assert!(engine
        .process(&Event::new(EventSource::Replay, "arknights", "bond_update", 3.0).with_field("bond", 6i64))
        .is_empty());
    // Bond=8 -> fires for level 8.0
    assert_eq!(
        engine
            .process(&Event::new(EventSource::Replay, "arknights", "bond_update", 4.0).with_field("bond", 8i64))
            .len(),
        1
    );

    // Session reset clears fired levels
    engine.reset_session(Some("arknights"));
    assert!(engine
        .process(&Event::new(EventSource::Replay, "arknights", "bond_update", 5.0).with_field("bond", 0i64))
        .is_empty());
    assert_eq!(
        engine
            .process(&Event::new(EventSource::Replay, "arknights", "bond_update", 6.0).with_field("bond", 3i64))
            .len(),
        1
    );
}

#[test]
fn cooldown_and_shared_cooldown_group() {
    let mut engine = TriggerEngine::new();
    let mut r1 = make_rule("r1", "hit", "痛");
    r1.cooldown_secs = 5.0;
    r1.cooldown_group = Some("combat_chat".into());
    r1.group_cooldown_secs = 3.0;
    r1.priority = 10;

    let mut r2 = make_rule("r2", "hit", "好痛");
    r2.cooldown_group = Some("combat_chat".into());
    r2.group_cooldown_secs = 3.0;
    r2.priority = 5;

    engine.add_rules([r1, r2]);

    // t=0: r1 fires and starts both r1(5s) and group(3s), blocking r2 on same event!
    let a0 = engine.process(&Event::new(EventSource::Replay, "zzz", "hit", 0.0));
    assert_eq!(a0.len(), 1);
    assert_eq!(a0[0].rule_id, "r1");

    // t=2: group cooldown still active -> neither fires
    assert!(engine
        .process(&Event::new(EventSource::Replay, "zzz", "hit", 2.0))
        .is_empty());

    // t=3.5: group cooldown expired, r1 still on 5s cooldown -> r2 fires!
    let a3 = engine.process(&Event::new(EventSource::Replay, "zzz", "hit", 3.5));
    assert_eq!(a3.len(), 1);
    assert_eq!(a3[0].rule_id, "r2");

    // t=7.0: both r1 and group expired -> r1 fires again
    let a7 = engine.process(&Event::new(EventSource::Replay, "zzz", "hit", 7.0));
    assert_eq!(a7.len(), 1);
    assert_eq!(a7[0].rule_id, "r1");
}

#[test]
fn dedup_policies_and_per_rule_toggle() {
    let mut engine = TriggerEngine::new();
    let mut once_rule = make_rule("once_boss", "boss_enter", "boss来了");
    once_rule.dedup = DedupPolicy::OncePerSession;

    let mut key_rule = make_rule("per_boss", "boss_enter", "初次见面{boss}");
    key_rule.dedup = DedupPolicy::OncePerKey {
        field: "boss".into(),
    };

    let mut win_rule = make_rule("win_rule", "ping", "pong");
    win_rule.dedup = DedupPolicy::Window {
        secs: 10.0,
        key_field: Some("tag".into()),
    };

    engine.add_rules([once_rule, key_rule, win_rule]);

    // Boss A: both once_boss and per_boss fire
    let e1 = Event::new(EventSource::Replay, "limbus", "boss_enter", 1.0).with_field("boss", "A");
    assert_eq!(engine.process(&e1).len(), 2);

    // Boss A again: both suppressed
    let e2 = Event::new(EventSource::Replay, "limbus", "boss_enter", 2.0).with_field("boss", "A");
    assert!(engine.process(&e2).is_empty());

    // Boss B: once_boss suppressed, per_boss fires for new key B
    let e3 = Event::new(EventSource::Replay, "limbus", "boss_enter", 3.0).with_field("boss", "B");
    let out3 = engine.process(&e3);
    assert_eq!(out3.len(), 1);
    assert_eq!(out3[0].rule_id, "per_boss");

    // Disable win_rule at runtime
    assert!(engine.set_rule_enabled("win_rule", false));
    assert_eq!(engine.is_rule_enabled("win_rule"), Some(false));
    let p1 = Event::new(EventSource::Replay, "limbus", "ping", 1.0).with_field("tag", "x");
    assert!(engine.process(&p1).is_empty());

    // Re-enable win_rule and verify window dedup
    assert!(engine.set_rule_enabled("win_rule", true));
    assert_eq!(engine.process(&p1).len(), 1);
    let p2 = Event::new(EventSource::Replay, "limbus", "ping", 5.0).with_field("tag", "x");
    assert!(engine.process(&p2).is_empty());
    let p3 = Event::new(EventSource::Replay, "limbus", "ping", 5.0).with_field("tag", "y");
    assert_eq!(engine.process(&p3).len(), 1);
    let p4 = Event::new(EventSource::Replay, "limbus", "ping", 12.0).with_field("tag", "x");
    assert_eq!(engine.process(&p4).len(), 1);
}

#[test]
fn probability_and_priority_exclusivity() {
    let mut engine = TriggerEngine::with_seed(42);
    let mut never = make_rule("never", "roll", "nope");
    never.probability = 0.0;
    let mut half = make_rule("half", "roll", "maybe");
    half.probability = 0.5;
    engine.add_rules([never, half]);

    let mut fired = 0usize;
    for i in 0..200 {
        let out = engine.process(&Event::new(EventSource::Replay, "g", "roll", i as f64));
        for a in &out {
            assert_eq!(a.rule_id, "half");
        }
        fired += out.len();
    }
    assert!(
        (70..=130).contains(&fired),
        "expected ~100 fires out of 200 for p=0.5, got {fired}"
    );

    // Priority + exclusive stops lower-priority rules
    let mut p_engine = TriggerEngine::new();
    let mut low = make_rule("low", "ev", "low");
    low.priority = 1;
    let mut high = make_rule("high", "ev", "high");
    high.priority = 100;
    high.exclusive = true;
    p_engine.add_rules([low, high]);

    let out = p_engine.process(&Event::new(EventSource::Replay, "g", "ev", 1.0));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].rule_id, "high");
}

#[test]
fn weighted_pool_skips_zero_weight_and_interpolates() {
    let mut engine = TriggerEngine::with_seed(7);
    let rule = TriggerRule {
        id: "pool".into(),
        name: "pool".into(),
        description: String::new(),
        tags: Vec::new(),
        provenance: None,
        game: None,
        event_kinds: vec!["death".into()],
        required_modes: Vec::new(),
        activates_modes: Vec::new(),
        deactivates_modes: Vec::new(),
        conditions: Vec::new(),
        probability: 1.0,
        cooldown_secs: 0.0,
        cooldown_group: None,
        group_cooldown_secs: 0.0,
        dedup: DedupPolicy::None,
        priority: 0,
        exclusive: false,
        enabled: true,
        seed_on_first_feed: true,
        actions: vec![ActionTemplate::DanmakuPool {
            count: 2,
            max_count: None,
            stagger_secs: 0.25,
            delay_min_secs: None,
            delay_max_secs: None,
            choices: vec![
                WeightedDanmaku {
                    text: "DISABLED".into(),
                    weight: 0.0,
                    mode: DanmakuMode::Scroll,
                    color: RgbaColor::WHITE,
                    font_size: 28.0,
                    delay_secs: 0.0,
                    duration_secs: None,
                },
                WeightedDanmaku {
                    text: "A:{cause}".into(),
                    weight: 1.0,
                    mode: DanmakuMode::Scroll,
                    color: RgbaColor::GOLD,
                    font_size: 28.0,
                    delay_secs: 0.0,
                    duration_secs: None,
                },
                WeightedDanmaku {
                    text: "B:{death_count}".into(),
                    weight: 2.0,
                    mode: DanmakuMode::Top,
                    color: RgbaColor::CYAN,
                    font_size: 30.0,
                    delay_secs: 0.0,
                    duration_secs: None,
                },
            ],
        }],
    };
    engine.add_rule(rule);

    let ev = Event::new(EventSource::Replay, "arknights", "death", 10.0).with_field("cause", "毒雾");
    let out = engine.process(&ev);
    assert_eq!(out.len(), 2);
    assert!((out[0].delay_secs - 0.0).abs() < 1e-9);
    assert!((out[1].delay_secs - 0.25).abs() < 1e-9);
    let texts: Vec<&str> = out
        .iter()
        .map(|s| match &s.action {
            ResolvedAction::Danmaku(d) => d.text.as_str(),
            _ => "",
        })
        .collect();
    assert!(!texts.contains(&"DISABLED"));
    assert!(texts.contains(&"A:毒雾"));
    assert!(texts.contains(&"B:1"));
}

#[test]
fn content_pack_roundtrip_fixed_danmaku_voice_and_path_safety() {
    let tmp_dir: PathBuf = std::env::temp_dir().join(format!(
        "dmc_core_pack_test_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp_dir);

    let mut pack = ContentPack::new(PackManifest {
        schema_version: 1,
        id: "test-pack".into(),
        name: "测试包".into(),
        version: "0.1.0".into(),
        game: "arknights".into(),
        description: "单测内容包".into(),
        authors: vec!["tester".into()],
        license: "MIT".into(),
        sources: vec![PackSourceRef {
            title: "demo".into(),
            url: None,
            author: Some("up".into()),
            note: None,
        }],
        tracks: PackTracks::default(),
    });
    pack.rules.push(make_rule("on_death", "death", "哈哈哈"));
    pack.fixed_danmaku.push(FixedDanmakuEntry {
        story_id: "ep01".into(),
        line_index: 5,
        offset_secs: 0.4,
        text: "前方名场面！".into(),
        mode: DanmakuMode::Scroll,
        color: RgbaColor::GOLD,
        font_size: 30.0,
        source: Some("up_a".into()),
    });
    pack.voice_lines.push(VoiceLineEntry {
        story_id: "ep01".into(),
        line_index: 5,
        offset_secs: 0.0,
        asset: "assets/line5.wav".into(),
        speaker: Some("Amiya".into()),
        text: Some("博士！".into()),
        volume_db: -2.0,
        duck_bgm_db: Some(-12.0),
    });

    pack.save_dir(&tmp_dir).expect("save pack");
    let loaded = ContentPack::load_dir(&tmp_dir).expect("load pack");
    assert_eq!(loaded.manifest.id, "test-pack");
    assert_eq!(loaded.rules.len(), 1);
    assert_eq!(loaded.fixed_danmaku.len(), 1);
    assert_eq!(loaded.voice_lines.len(), 1);

    // Path traversal must be rejected
    assert!(loaded.resolve_asset("../secret.txt").is_err());
    assert!(loaded.resolve_asset("C:\\Windows\\win.ini").is_err());
    assert!(loaded.resolve_asset("assets/line5.wav").is_ok());

    // Missing asset validation catches nonexistent audio file
    assert!(loaded.validate_assets().is_err());

    // Load into TriggerEngine and fire story anchor
    let mut engine = TriggerEngine::new();
    engine.load_pack(&loaded);
    let anchor_ev = Event::new(EventSource::CaptureOcr, "arknights", "story_line", 10.0)
        .with_field("story_id", "ep01")
        .with_field("line_index", 5u32);
    let actions = engine.process(&anchor_ev);
    assert_eq!(actions.len(), 2);
    assert!(matches!(
        &actions[0].action,
        ResolvedAction::Audio(a) if a.track == AudioTrackKind::Voice && a.asset == "assets/line5.wav"
    ));
    assert!(matches!(
        &actions[1].action,
        ResolvedAction::Danmaku(d) if d.text == "前方名场面！" && (d.delay_secs - 0.4).abs() < 1e-9
    ));

    // Re-receiving the same story anchor frame must be deduplicated
    assert!(engine.process(&anchor_ev).is_empty());

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn boolean_combinators_field_ops_and_max_rules_cap() {
    let mut engine = TriggerEngine::new();
    engine.set_max_rules_per_event(Some(1));

    let mut r_high = make_rule("high", "battle", "高优:{boss}");
    r_high.priority = 20;
    r_high.conditions.push(Condition::All {
        conditions: vec![
            Condition::Field {
                field: "boss".into(),
                source: ValueSource::Event,
                op: CompareOp::Contains,
                value: FieldValue::from("爱国者"),
            },
            Condition::Not {
                condition: Box::new(Condition::Field {
                    field: "practice".into(),
                    source: ValueSource::EventOrState,
                    op: CompareOp::Eq,
                    value: FieldValue::Bool(true),
                }),
            },
        ],
    });

    let mut r_low = make_rule("low", "battle", "低优");
    r_low.priority = 1;
    engine.add_rules([r_low, r_high]);

    // Practice mode blocks r_high -> falls through to r_low
    let ev1 = Event::new(EventSource::CaptureOcr, "arknights", "battle", 1.0)
        .with_field("boss", "爱国者二阶段")
        .with_field("practice", true);
    let out1 = engine.process(&ev1);
    assert_eq!(out1.len(), 1);
    assert_eq!(out1[0].rule_id, "low");

    // Non-practice matches r_high, and max_rules_per_event(1) prevents r_low
    let ev2 = Event::new(EventSource::CaptureOcr, "arknights", "battle", 2.0)
        .with_field("boss", "爱国者二阶段")
        .with_field("practice", false);
    let out2 = engine.process(&ev2);
    assert_eq!(out2.len(), 1);
    assert_eq!(out2[0].rule_id, "high");
}

#[test]
fn rgba_color_serde_and_bounded_history() {
    let c1: RgbaColor = serde_json::from_str("\"#FFD700\"").unwrap();
    assert_eq!(c1, RgbaColor::GOLD);
    let c2: RgbaColor = serde_json::from_str("[10, 20, 30, 128]").unwrap();
    assert_eq!(c2, RgbaColor::rgba(10, 20, 30, 128));
    assert_eq!(serde_json::to_string(&c1).unwrap(), "\"#FFD700\"");
    assert_eq!(serde_json::to_string(&c2).unwrap(), "\"#0A141E80\"");

    let mut st = GameState::with_capacity("arknights", 3);
    for i in 0..5 {
        st.apply_event(&Event::new(EventSource::Replay, "arknights", "tick", i as f64));
    }
    assert_eq!(st.history().len(), 3);
    assert_eq!(st.history().front().unwrap().t, 2.0);
    assert_eq!(st.event_count("tick"), 5);
}

#[test]
fn contains_any_and_contains_all_case_insensitive_ocr() {
    let mut engine = TriggerEngine::new();
    let mut fail_rule = make_rule("mission_fail", "ocr_hit", "寄了！");
    fail_rule.conditions.push(Condition::Field {
        field: "text".into(),
        source: ValueSource::Event,
        op: CompareOp::ContainsAny,
        value: FieldValue::List(vec![
            FieldValue::from("MISSION FAILED"),
            FieldValue::from("行动失败"),
            FieldValue::from("作战失败"),
        ]),
    });

    let mut both_rule = make_rule("emergency_boss", "ocr_hit", "紧急险路恶敌！");
    both_rule.conditions.push(Condition::Field {
        field: "text".into(),
        source: ValueSource::Event,
        op: CompareOp::ContainsAll,
        value: FieldValue::List(vec![
            FieldValue::from("紧急"),
            FieldValue::from("作战"),
        ]),
    });

    engine.add_rules([fail_rule, both_rule]);

    // Case-insensitive match on English OCR text
    let ev1 = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 1.0)
        .with_field("text", "Mission Failed 确认");
    let out1 = engine.process(&ev1);
    assert_eq!(out1.len(), 1);
    assert_eq!(out1[0].rule_id, "mission_fail");

    // ContainsAll requires all needles
    let ev2 = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 2.0)
        .with_field("text", "普通作战");
    assert!(engine.process(&ev2).is_empty());

    let ev3 = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 3.0)
        .with_field("text", "紧急作战：险路恶敌");
    let out3 = engine.process(&ev3);
    assert_eq!(out3.len(), 1);
    assert_eq!(out3[0].rule_id, "emergency_boss");
}

#[test]
fn field_delta_detects_leak_and_nuke_wave_without_false_seed_fire() {
    let mut engine = TriggerEngine::new();

    let mut leak = make_rule("life_leak", "ocr_hud", "漏怪了！");
    leak.conditions.push(Condition::FieldDelta {
        field: "life_points".into(),
        min_delta: None,
        max_delta: Some(-1.0),
    });

    let mut nuke = make_rule("multi_kill", "ocr_hud", "一波清屏！");
    nuke.conditions.push(Condition::FieldDelta {
        field: "enemy_defeated".into(),
        min_delta: Some(4.0),
        max_delta: None,
    });

    engine.add_rules([leak, nuke]);

    // First feed seeds baseline: must NOT fire either rule
    let seed = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 0.0)
        .with_field("life_points", 3i64)
        .with_field("enemy_defeated", 0i64);
    assert!(engine.process(&seed).is_empty());

    // Normal 1 kill, life unchanged -> no fire
    let normal = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 1.0)
        .with_field("life_points", 3i64)
        .with_field("enemy_defeated", 1i64);
    assert!(engine.process(&normal).is_empty());

    // Leak: life drops 3 -> 2 -> fires life_leak!
    let leaked = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 2.0)
        .with_field("life_points", 2i64)
        .with_field("enemy_defeated", 2i64);
    let out_leak = engine.process(&leaked);
    assert_eq!(out_leak.len(), 1);
    assert_eq!(out_leak[0].rule_id, "life_leak");

    // Unrelated event without life_points field -> must NOT re-fire!
    let tick = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 3.0)
        .with_field("dp_cost", 42i64);
    assert!(engine.process(&tick).is_empty());

    // Nuke wave: enemy_defeated jumps 2 -> 7 (+5 >= 4) -> fires multi_kill!
    let nuked = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 4.0)
        .with_field("enemy_defeated", 7i64);
    let out_nuke = engine.process(&nuked);
    assert_eq!(out_nuke.len(), 1);
    assert_eq!(out_nuke[0].rule_id, "multi_kill");
}

#[test]
fn recent_field_count_and_rule_provenance_roundtrip() {
    let mut engine = TriggerEngine::new();
    let mut rule = make_rule("burst_flash", "roi_change", "全屏大招高能！");
    rule.tags = vec!["battle_general".into()];
    rule.provenance = Some(RuleProvenance {
        videos: vec!["BV1TEST00001".into()],
        segments: vec!["01:12-01:20".into()],
        rationale: "画面连续剧烈变化伴随弹幕高频刷屏".into(),
        peak_danmaku_count: Some(42),
    });
    rule.conditions.push(Condition::RecentFieldCount {
        kind: Some("roi_change".into()),
        field: "diff_ratio".into(),
        op: CompareOp::Ge,
        value: FieldValue::Float(0.20),
        within_secs: 6.0,
        min_count: 3,
    });

    // Verify JSON serde roundtrip preserves tags and provenance
    let serialized = serde_json::to_string(&rule).expect("serialize rule");
    let reparsed: TriggerRule = serde_json::from_str(&serialized).expect("deserialize rule");
    assert_eq!(rule, reparsed);

    engine.add_rule(reparsed);

    // Low diff does not count
    assert!(engine
        .process(
            &Event::new(EventSource::CaptureOcr, "arknights", "roi_change", 1.0)
                .with_field("diff_ratio", 0.05)
        )
        .is_empty());
    // 1st and 2nd high diffs
    assert!(engine
        .process(
            &Event::new(EventSource::CaptureOcr, "arknights", "roi_change", 2.0)
                .with_field("diff_ratio", 0.25)
        )
        .is_empty());
    assert!(engine
        .process(
            &Event::new(EventSource::CaptureOcr, "arknights", "roi_change", 4.0)
                .with_field("diff_ratio", 0.30)
        )
        .is_empty());
    // 3rd high diff within 6s -> fires!
    let out = engine.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "roi_change", 6.5)
            .with_field("diff_ratio", 0.22),
    );
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].rule_id, "burst_flash");
}

#[test]
fn field_age_blocks_pre_battle_and_stale_post_battle_roi_change() {
    let mut engine = TriggerEngine::new();
    let mut nuke = make_rule("screen_nuke", "roi_change", "全屏大招！");
    nuke.conditions = vec![
        Condition::Field {
            field: "enemy_total".into(),
            source: ValueSource::State,
            op: CompareOp::Gt,
            value: FieldValue::Int(0),
        },
        Condition::FieldAge {
            field: "enemy_total".into(),
            min_age_secs: Some(5.0),
            max_stale_secs: Some(10.0),
        },
        Condition::Field {
            field: "diff_ratio".into(),
            source: ValueSource::Event,
            op: CompareOp::Ge,
            value: FieldValue::Float(0.90),
        },
    ];
    engine.add_rule(nuke);

    // Pre-battle squad/loading transition at t=5s -> MUST NOT fire!
    let pre = Event::new(EventSource::CaptureOcr, "arknights", "roi_change", 5.0)
        .with_field("diff_ratio", 0.98);
    assert!(engine.process(&pre).is_empty());

    // Battle enters at t=10s (first enemy_total)
    let enter = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 10.0)
        .with_field("enemy_total", 40i64);
    assert!(engine.process(&enter).is_empty());

    // Fade-in flash at t=12s (age=2s < 5s) -> MUST NOT fire!
    let fade = Event::new(EventSource::CaptureOcr, "arknights", "roi_change", 12.0)
        .with_field("diff_ratio", 0.96);
    assert!(engine.process(&fade).is_empty());

    // Ongoing battle HUD at t=15s, then nuke flash at t=16s (age=6s >= 5s, stale=1s <= 10s) -> FIRES!
    let hud15 = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 15.0)
        .with_field("enemy_total", 40i64);
    assert!(engine.process(&hud15).is_empty());
    let nuke_ev = Event::new(EventSource::CaptureOcr, "arknights", "roi_change", 16.0)
        .with_field("diff_ratio", 0.95);
    assert_eq!(engine.process(&nuke_ev).len(), 1);

    // Post-battle settlement screen transition at t=30s (stale=15s > 10s) -> MUST NOT fire!
    let post = Event::new(EventSource::CaptureOcr, "arknights", "roi_change", 30.0)
        .with_field("diff_ratio", 0.99);
    assert!(engine.process(&post).is_empty());

    // Next battle starts after >30s gap (t=60s) -> streak resets, t=61s fade-in blocked again!
    let next_enter = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 60.0)
        .with_field("enemy_total", 40i64);
    assert!(engine.process(&next_enter).is_empty());
    let next_fade = Event::new(EventSource::CaptureOcr, "arknights", "roi_change", 61.0)
        .with_field("diff_ratio", 0.97);
    assert!(engine.process(&next_fade).is_empty());
}

#[test]
fn mode_gate_blocks_rogue_rules_until_ui_signal_activates_mode() {
    let mut engine = TriggerEngine::new();

    // Silent high-priority mode detector rule
    let mut detector = make_rule("detect_rogue", "ocr_hit", "");
    detector.priority = 100;
    detector.actions.clear();
    detector.activates_modes = vec!["rogue_is".into()];
    detector.conditions = vec![Condition::Field {
        field: "text".into(),
        source: ValueSource::Event,
        op: CompareOp::ContainsAny,
        value: FieldValue::List(vec![
            FieldValue::from("收藏品"),
            FieldValue::from("ISW-DF"),
        ]),
    }];

    // Rogue-gated rule (high DP + kills)
    let mut rogue_nuke = make_rule("rogue_dp_nuke", "ocr_hud", "肉鸽高费藏品清场！");
    rogue_nuke.required_modes = vec!["rogue_is".into()];
    rogue_nuke.conditions = vec![
        Condition::Field {
            field: "dp_cost".into(),
            source: ValueSource::EventOrState,
            op: CompareOp::Ge,
            value: FieldValue::Int(90),
        },
        Condition::FieldDelta {
            field: "enemy_defeated".into(),
            min_delta: Some(2.0),
            max_delta: None,
        },
    ];

    // Rogue-gated rule firing on the SAME event as detector (priority 80 < 100)
    let mut rogue_boss = make_rule("rogue_boss", "ocr_hit", "险路恶敌！");
    rogue_boss.priority = 80;
    rogue_boss.required_modes = vec!["rogue_is".into()];
    rogue_boss.conditions = vec![Condition::Field {
        field: "text".into(),
        source: ValueSource::Event,
        op: CompareOp::Contains,
        value: FieldValue::from("ISW-DF"),
    }];

    engine.add_rules([rogue_nuke, rogue_boss, detector]);

    // Normal main-story stage with 99 DP and multi-kill -> rogue_is inactive -> MUST NOT fire!
    let seed = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 1.0)
        .with_field("dp_cost", 99i64)
        .with_field("enemy_defeated", 10i64);
    assert!(engine.process(&seed).is_empty());
    let kill = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 2.0)
        .with_field("dp_cost", 99i64)
        .with_field("enemy_defeated", 13i64);
    assert!(engine.process(&kill).is_empty());
    assert!(!engine.is_mode_active("arknights", "rogue_is"));

    // Now enter rogue IS (ISW-DF appears) -> detector activates rogue_is silently AND rogue_boss fires on same event!
    let enter_is = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 10.0)
        .with_field("text", "OPERATION ISW-DF 不容拒绝");
    let out_enter = engine.process(&enter_is);
    assert!(engine.is_mode_active("arknights", "rogue_is"));
    assert_eq!(out_enter.len(), 1);
    assert_eq!(out_enter[0].rule_id, "rogue_boss");

    // Subsequent high DP multi-kill inside rogue -> now fires!
    let kill_is = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 12.0)
        .with_field("dp_cost", 99i64)
        .with_field("enemy_defeated", 16i64);
    let out_kill = engine.process(&kill_is);
    assert_eq!(out_kill.len(), 1);
    assert_eq!(out_kill[0].rule_id, "rogue_dp_nuke");

    // Reset session clears active mode
    engine.reset_session(Some("arknights"));
    assert!(!engine.is_mode_active("arknights", "rogue_is"));
}

#[test]
fn rising_edge_triggers_only_on_2x_to_1x_transition_even_across_cooldown() {
    let mut engine = TriggerEngine::new();
    let mut speed_1x = make_rule("speed_1x", "ocr_hit", "注意这是一倍速");
    speed_1x.cooldown_secs = 30.0;
    speed_1x.conditions = vec![
        Condition::Field {
            field: "roi_name".into(),
            source: ValueSource::Event,
            op: CompareOp::Eq,
            value: FieldValue::from("top_right"),
        },
        Condition::RisingEdge {
            key: "speed_1x".into(),
            require_prior_false: true,
            condition: Box::new(Condition::Field {
                field: "text".into(),
                source: ValueSource::Event,
                op: CompareOp::ContainsAny,
                value: FieldValue::List(vec![
                    FieldValue::from("1X"),
                    FieldValue::from("1×"),
                ]),
            }),
            reset_when: Some(Box::new(Condition::Field {
                field: "text".into(),
                source: ValueSource::Event,
                op: CompareOp::ContainsAny,
                value: FieldValue::List(vec![
                    FieldValue::from("2X"),
                    FieldValue::from("2×"),
                ]),
            })),
        },
    ];
    engine.add_rule(speed_1x);

    let top_right = |t: f64, txt: &str| {
        Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", t)
            .with_field("roi_name", "top_right")
            .with_field("text", txt)
    };

    // Case A: Battle stays in 1X from start for 10 minutes with OCR jitter -> NEVER fires!
    assert!(engine.process(&top_right(1.0, "1X")).is_empty());
    assert!(engine.process(&top_right(50.0, "1X ||")).is_empty());
    assert!(engine.process(&top_right(533.0, "1×")).is_empty());

    // Case B: Switch to 2X (resets latch), then switch 2X -> 1X -> FIRES!
    assert!(engine.process(&top_right(540.0, "2X")).is_empty());
    assert!(engine.process(&top_right(542.0, "||")).is_empty()); // OCR noise keeps Low latch
    let out1 = engine.process(&top_right(545.0, "1X"));
    assert_eq!(out1.len(), 1);

    // Stay in 1X past cooldown (t=600s) -> latch stays High -> MUST NOT re-fire!
    assert!(engine.process(&top_right(600.0, "1X ||")).is_empty());

    // Switch back to 2X during a subsequent cooldown, then 1X -> fires cleanly once cooldown allows
    assert!(engine.process(&top_right(605.0, "2×")).is_empty());
    let out2 = engine.process(&top_right(610.0, "1×"));
    assert_eq!(out2.len(), 1);

    // Rapid 2X -> 1X during 30s cooldown (615s/620s) is suppressed by cooldown, AND staying 1X at 650s does NOT misfire!
    assert!(engine.process(&top_right(615.0, "2X")).is_empty());
    assert!(engine.process(&top_right(620.0, "1X")).is_empty());
    assert!(engine.process(&top_right(655.0, "1X ||")).is_empty());
}

#[test]
fn danmaku_pool_variable_count_and_natural_delay_scatter() {
    let mut engine = TriggerEngine::with_seed(12345);
    let mut rule = make_rule("burst", "ocr_hud", "");
    rule.actions = vec![
        ActionTemplate::DanmakuPool {
            count: 1,
            max_count: None,
            stagger_secs: 0.0,
            delay_min_secs: Some(0.2),
            delay_max_secs: Some(0.7),
            choices: vec![WeightedDanmaku {
                text: "情境梗".into(),
                weight: 1.0,
                mode: DanmakuMode::Scroll,
                color: RgbaColor::WHITE,
                font_size: 24.0,
                delay_secs: 0.0,
                duration_secs: None,
            }],
        },
        ActionTemplate::DanmakuPool {
            count: 3,
            max_count: Some(6),
            stagger_secs: 0.0,
            delay_min_secs: Some(0.25),
            delay_max_secs: Some(2.5),
            choices: ["好轴", "帅", "nb", "666", "极限", "稳", "太强了"]
                .into_iter()
                .map(|t| WeightedDanmaku {
                    text: t.into(),
                    weight: 1.0,
                    mode: DanmakuMode::Scroll,
                    color: RgbaColor::WHITE,
                    font_size: 22.0,
                    delay_secs: 0.0,
                    duration_secs: None,
                })
                .collect(),
        },
    ];
    engine.add_rule(rule);

    let mut counts = std::collections::HashSet::new();
    for i in 0..20 {
        let out = engine.process(&Event::new(EventSource::Replay, "arknights", "ocr_hud", i as f64 * 10.0));
        assert!((4..=7).contains(&out.len()), "expected 1 + 3..6 actions, got {}", out.len());
        counts.insert(out.len());
        for act in &out {
            assert!(act.delay_secs >= 0.2 - 1e-9 && act.delay_secs <= 2.5 + 1e-9);
        }
    }
    assert!(counts.len() >= 2, "expected variable pool counts across trials, got {counts:?}");
}

#[test]
fn compare_op_in_and_not_in_match_generic_state_sets() {
    let mut engine = TriggerEngine::new();
    let mut rule_in = make_rule("in_featured", "ocr_hud", "featured:{selected_operator}");
    rule_in.conditions = vec![Condition::Field {
        field: "selected_operator".into(),
        source: ValueSource::State,
        op: CompareOp::In,
        value: FieldValue::List(vec![FieldValue::from("麦哲伦"), FieldValue::from("伊内丝")]),
    }];
    let mut rule_not_in = make_rule("not_featured", "ocr_hud", "other");
    rule_not_in.conditions = vec![
        Condition::Field {
            field: "selected_operator".into(),
            source: ValueSource::State,
            op: CompareOp::Exists,
            value: FieldValue::Null,
        },
        Condition::Field {
            field: "selected_operator".into(),
            source: ValueSource::State,
            op: CompareOp::NotIn,
            value: FieldValue::List(vec![FieldValue::from("麦哲伦"), FieldValue::from("伊内丝")]),
        },
    ];
    engine.add_rules([rule_in, rule_not_in]);

    let ev1 = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 1.0)
        .with_field("selected_operator", "麦哲伦");
    let acts1 = engine.process(&ev1);
    assert_eq!(acts1.len(), 1);
    assert_eq!(acts1[0].rule_id, "in_featured");

    let ev2 = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 2.0)
        .with_field("selected_operator", "古米");
    let acts2 = engine.process(&ev2);
    assert_eq!(acts2.len(), 1);
    assert_eq!(acts2[0].rule_id, "not_featured");
}

#[test]
fn field_danmaku_pool_prioritizes_entity_pool_respects_staleness_and_rotates() {
    let mut engine = TriggerEngine::with_seed(99);
    let mut bundle = NamedPoolBundle {
        schema_version: 1,
        game: "arknights".into(),
        pools: Default::default(),
    };
    bundle.pools.entry("operator".into()).or_default().insert(
        "麦哲伦".into(),
        vec![
            WeightedDanmaku {
                text: "她是小企鹅！".into(),
                weight: 1.0,
                mode: DanmakuMode::Scroll,
                color: RgbaColor::WHITE,
                font_size: 22.0,
                delay_secs: 0.0,
                duration_secs: None,
            },
            WeightedDanmaku {
                text: "她是麦麦！".into(),
                weight: 1.0,
                mode: DanmakuMode::Scroll,
                color: RgbaColor::WHITE,
                font_size: 22.0,
                delay_secs: 0.0,
                duration_secs: None,
            },
        ],
    );
    engine.load_named_pools(&bundle);

    let mut rule = make_rule("entity_event", "ocr_hud", "");
    rule.conditions = vec![Condition::FieldHasPool {
        field: "selected_operator".into(),
        source: ValueSource::State,
        pool_namespace: "operator".into(),
        max_stale_secs: Some(20.0),
    }];
    rule.actions = vec![ActionTemplate::FieldDanmakuPool {
        key_field: "selected_operator".into(),
        key_source: ValueSource::State,
        max_key_stale_secs: Some(20.0),
        pool_namespace: "operator".into(),
        count: 1,
        max_count: None,
        stagger_secs: 0.0,
        delay_min_secs: None,
        delay_max_secs: None,
        pools: Default::default(),
        fallback_choices: vec![WeightedDanmaku {
            text: "通用兜底".into(),
            weight: 1.0,
            mode: DanmakuMode::Scroll,
            color: RgbaColor::WHITE,
            font_size: 22.0,
            delay_secs: 0.0,
            duration_secs: None,
        }],
    }];
    engine.add_rule(rule);

    // Selecting an entity with no pool -> FieldHasPool blocks rule cleanly
    let ev_missing = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 1.0)
        .with_field("selected_operator", "石英");
    assert!(engine.process(&ev_missing).is_empty());

    // Selecting 麦哲伦 -> draws from 麦哲伦 pool, and consecutive draw rotates without immediate repeat
    let ev_op1 = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 10.0)
        .with_field("selected_operator", "麦哲伦");
    let acts1 = engine.process(&ev_op1);
    assert_eq!(acts1.len(), 1);
    let txt1 = match &acts1[0].action {
        ResolvedAction::Danmaku(d) => d.text.clone(),
        other => panic!("expected danmaku, got {other:?}"),
    };
    assert!(txt1 == "她是小企鹅！" || txt1 == "她是麦麦！");

    // Another combat event 5s later (still within 20s stale window) rotates to the other text
    let ev_op2 = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 15.0)
        .with_field("enemy_defeated", 10i64);
    let acts2 = engine.process(&ev_op2);
    assert_eq!(acts2.len(), 1);
    let txt2 = match &acts2[0].action {
        ResolvedAction::Danmaku(d) => d.text.clone(),
        other => panic!("expected danmaku, got {other:?}"),
    };
    assert_ne!(txt1, txt2, "anti-repeat rotation should pick distinct text first");

    // 30s after last selected_operator observation -> stale -> FieldHasPool returns false
    let ev_stale = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 45.0)
        .with_field("enemy_defeated", 15i64);
    assert!(engine.process(&ev_stale).is_empty());
}

#[test]
fn cancel_pending_action_roundtrips_and_emits_on_screen_blackout() {
    let mut engine = TriggerEngine::new();
    let mut cutoff = make_rule("blackout_cutoff", "screen_state", "");
    cutoff.conditions = vec![Condition::Field {
        field: "is_black".into(),
        source: ValueSource::Event,
        op: CompareOp::Eq,
        value: FieldValue::Bool(true),
    }];
    cutoff.actions = vec![ActionTemplate::CancelPending(CancelPendingAction {
        rule_ids: vec![],
        delay_secs: 0.0,
        clear_on_screen: false,
    })];
    let serialized = serde_json::to_string(&cutoff).expect("serialize cancel rule");
    let roundtripped: TriggerRule = serde_json::from_str(&serialized).expect("deserialize cancel rule");
    engine.add_rule(roundtripped);

    let bright = Event::new(EventSource::CaptureOcr, "arknights", "screen_state", 10.0)
        .with_field("is_black", false);
    assert!(engine.process(&bright).is_empty());

    let dark = Event::new(EventSource::CaptureOcr, "arknights", "screen_state", 12.0)
        .with_field("is_black", true);
    let acts = engine.process(&dark);
    assert_eq!(acts.len(), 1);
    assert!(matches!(acts[0].action, ResolvedAction::CancelPending(_)));
}
