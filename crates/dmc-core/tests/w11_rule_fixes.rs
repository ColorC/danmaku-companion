use std::path::PathBuf;

use dmc_core::*;

fn examples_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("examples")
}

fn load_pack(name: &str) -> ContentPack {
    ContentPack::load_dir(&examples_dir().join(name)).expect("load example pack")
}

fn fired_rule(actions: &[ScheduledAction], rule_id: &str) -> bool {
    actions.iter().any(|a| a.rule_id == rule_id)
}

#[test]
fn w11_fix1_laugh_on_death_ignores_abandon_confirm_and_fires_on_settlement() {
    let pack = load_pack("laugh-on-death");
    let mut engine = TriggerEngine::new();
    engine.load_pack(&pack);

    // Negative: W7b 3b/events.jsonl lines 39-47 ("是否放弃行动？" confirm dialog)
    let confirm_events = [
        (
            21.391,
            "center_banner",
            "放弃行动将会恢复6理智（全部返还）： +6 是否放弃行动？",
        ),
        (
            21.514,
            "bottom_bar",
            "返回 放弃 接管作战 A 战正常运行中 代理指挥作战正常运行中",
        ),
        (21.612, "bottom_right", "行动"),
        (
            21.819,
            "center_banner",
            "放弃动将会恢复6理智（全部返还）： +6 是否放弃行动？",
        ),
        (21.937, "bottom_bar", "返回 放弃"),
        // IS pause/retreat confirmation dialogs from real Arknights OCR
        (
            22.500,
            "center_banner",
            "确认放弃本次战斗吗？放弃决斗不会结束探索 返回 放弃行动",
        ),
        (22.900, "center_banner", "已暂停 IOUIT 继续 放弃行动"),
        // Hypothetical confirm dialog mentioning failure text
        (23.200, "center_banner", "现在退出将视作行动失败，是否放弃？"),
    ];
    for (t, roi, text) in confirm_events {
        let ev = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", t)
            .with_field("roi_name", roi)
            .with_field("text", text);
        let acts = engine.process(&ev);
        assert!(
            !fired_rule(&acts, "laugh_on_mission_failed_ocr"),
            "confirm dialog at t={t} ({text}) must NOT trigger laugh_on_mission_failed_ocr, got {acts:?}"
        );
    }

    // Positive 1: W7b 3b/events.jsonl line 53 (actual settlement screen)
    let settle_w7b = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 24.785)
        .with_field("roi_name", "center_banner")
        .with_field(
            "text",
            "演习 任务失败 可使用演习 不消耗理智模拟作战 MISSION FAILED 起飞的干员不会被地面敌人攻击， 可阻挡飞行乱 且不再阻挡地面敌人",
        );
    let acts = engine.process(&settle_w7b);
    assert!(
        fired_rule(&acts, "laugh_on_mission_failed_ocr"),
        "real MISSION FAILED settlement must trigger laugh_on_mission_failed_ocr"
    );
    assert!(
        acts.iter()
            .any(|a| matches!(a.action, ResolvedAction::Audio(_))),
        "laugh rule must emit laugh audio"
    );
    assert_eq!(
        acts.iter()
            .filter(|a| matches!(a.action, ResolvedAction::Image(_)))
            .count(),
        2,
        "laugh rule must emit 2 sticker images"
    );

    // Positive 2: Chinese-only "任务失败" / "行动失败" and English-only "MISSION FAILED"
    for (t, text) in [
        (50.0, "任务失败"),
        (75.0, "行动失败"),
        (100.0, "MISSION FAILED"),
    ] {
        let ev = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", t)
            .with_field("roi_name", "center_banner")
            .with_field("text", text);
        let res = engine.process(&ev);
        assert!(
            fired_rule(&res, "laugh_on_mission_failed_ocr"),
            "settlement text '{text}' at t={t} must trigger laugh_on_mission_failed_ocr"
        );
    }
}

#[test]
fn w11_fix2_mission_clear_excludes_sanity_refund_and_fires_on_real_clear() {
    let pack = load_pack("formulaic-arknights");

    // 1. Exact W7b 3b/events.jsonl 0-star retreat sequence -> MUST NOT trigger ak_battle_mission_clear
    let mut engine = TriggerEngine::new();
    engine.load_pack(&pack);

    let hud0 = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 17.476)
        .with_field("enemy_defeated", 0i64)
        .with_field("enemy_total", 41i64)
        .with_field("enemy_remaining", 41i64)
        .with_field("enemy_progress", 0.0f64);
    engine.process(&hud0);

    let w7b_retreat_seq = [
        (
            21.391,
            "center_banner",
            "放弃行动将会恢复6理智（全部返还）： +6 是否放弃行动？",
        ),
        (
            24.785,
            "center_banner",
            "演习 任务失败 可使用演习 不消耗理智模拟作战 MISSION FAILED",
        ),
        (25.111, "bottom_bar", "点击画面以继续"),
        (35.845, "top_left", "OPERATION 1-7"),
        (35.874, "top_hud", "PRESENTS"),
        (
            35.905,
            "center_banner",
            "行动结束 TIME 白 5 MISSION RESULTS 1:91:75 059:27 33:58 DIC 你先走！ 0/100000",
        ),
        (36.136, "bottom_right", "8:88"),
        (36.312, "bottom_bar", "理智返还"),
        (
            37.000,
            "center_banner",
            "行动结束 TIME 白 5 MISSION RESULTS 0/100000",
        ),
    ];
    for (t, roi, text) in w7b_retreat_seq {
        let ev = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", t)
            .with_field("roi_name", roi)
            .with_field("text", text);
        let acts = engine.process(&ev);
        assert!(
            !fired_rule(&acts, "ak_battle_mission_clear"),
            "0-star retreat event at t={t} ({roi}: {text}) must NOT trigger ak_battle_mission_clear"
        );
    }

    // Positive in same session: next battle actually clears with MISSION ACCOMPLISHED -> MUST fire!
    let real_clear_after_retreat =
        Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 95.0)
            .with_field("roi_name", "center_banner")
            .with_field("text", "任务 MISSION ACCOMPLISHED 完成 RHODESISLAND");
    let clear_acts = engine.process(&real_clear_after_retreat);
    assert!(
        fired_rule(&clear_acts, "ak_battle_mission_clear"),
        "real MISSION ACCOMPLISHED clear after an earlier retreat must trigger ak_battle_mission_clear"
    );

    // 2. Negative: single event containing both "行动结束" and "理智返还"
    let mut single_eng = TriggerEngine::new();
    single_eng.load_pack(&pack);
    let same_ev = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 10.0)
        .with_field("roi_name", "center_banner")
        .with_field("text", "行动结束 MISSION RESULTS 理智返还");
    assert!(
        !fired_rule(&single_eng.process(&same_ev), "ak_battle_mission_clear"),
        "single-event '行动结束 + 理智返还' must NOT trigger ak_battle_mission_clear"
    );

    // 3. Negative: cross-ROI bottom_bar "理智返还" before center_banner "行动结束" (no prior 任务失败)
    let mut cross_eng = TriggerEngine::new();
    cross_eng.load_pack(&pack);
    cross_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 10.0)
            .with_field("roi_name", "bottom_bar")
            .with_field("text", "理智返还"),
    );
    let cross_res = cross_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 10.4)
            .with_field("roi_name", "center_banner")
            .with_field("text", "行动结束 MISSION RESULTS 0/100000"),
    );
    assert!(
        !fired_rule(&cross_res, "ak_battle_mission_clear"),
        "cross-ROI '理智返还' followed by '行动结束' must NOT trigger ak_battle_mission_clear"
    );

    // 4. Positive: clean victory settlement "行动结束" (no prior failure, no 理智返还)
    let mut win_eng = TriggerEngine::new();
    win_eng.load_pack(&pack);
    let win_results = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 120.0)
        .with_field("roi_name", "center_banner")
        .with_field(
            "text",
            "行动结束 可以使用代理指挥了 VOICE 一切必须回归既有的秩序 0/100000",
        );
    assert!(
        fired_rule(&win_eng.process(&win_results), "ak_battle_mission_clear"),
        "clean win settlement '行动结束' must trigger ak_battle_mission_clear"
    );

    // 5. Positive: "行动完成" / "任务完成"
    for phrase in ["行动完成", "任务完成"] {
        let mut p_eng = TriggerEngine::new();
        p_eng.load_pack(&pack);
        let ev = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 30.0)
            .with_field("roi_name", "center_banner")
            .with_field("text", phrase);
        assert!(
            fired_rule(&p_eng.process(&ev), "ak_battle_mission_clear"),
            "clear phrase '{phrase}' must trigger ak_battle_mission_clear"
        );
    }
}

#[test]
fn w11_fix3_nuke_flash_blocks_loading_and_transition_black_screens_but_fires_in_battle() {
    let mut det_pack = load_pack("formulaic-arknights");
    for rule in &mut det_pack.rules {
        if rule.id == "ak_battle_screen_nuke_flash" {
            rule.probability = 1.0;
        }
    }

    // 1. Negative: W7b 3b_clear pre-battle black loading screen (clear_01_06s.jpg)
    let mut eng = TriggerEngine::new();
    eng.load_pack(&det_pack);
    eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 2.0)
            .with_field("roi_name", "bottom_right")
            .with_field("text", "开始 行动 OPERATION START"),
    );
    for t in [4.8, 5.4, 6.0] {
        let flash = Event::new(EventSource::CaptureOcr, "arknights", "roi_change", t)
            .with_field("roi_name", "battlefield")
            .with_field("diff_ratio", 0.98)
            .with_field("diff_mad", 68.0);
        assert!(
            !fired_rule(&eng.process(&flash), "ak_battle_screen_nuke_flash"),
            "pre-battle loading black screen at t={t} must NOT trigger ak_battle_screen_nuke_flash"
        );
    }

    // 2. Negative: battle just loaded (< 6s after first enemy_total) -> still silent
    eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 10.0)
            .with_field("enemy_total", 41i64)
            .with_field("enemy_defeated", 0i64),
    );
    for t in [11.5, 13.5, 15.0] {
        let fade_in = Event::new(EventSource::CaptureOcr, "arknights", "roi_change", t)
            .with_field("roi_name", "battlefield")
            .with_field("diff_ratio", 0.96)
            .with_field("diff_mad", 58.0);
        assert!(
            !fired_rule(&eng.process(&fade_in), "ak_battle_screen_nuke_flash"),
            "early battle fade-in at t={t} (< 6s since enemy_total) must NOT trigger"
        );
    }

    // 3. Positive: real mid-battle Boss screen nuke flash (age >= 6s, fresh HUD, no menu/settlement)
    eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 25.0)
            .with_field("enemy_total", 41i64)
            .with_field("enemy_defeated", 12i64),
    );
    eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "roi_change", 27.0)
            .with_field("roi_name", "battlefield")
            .with_field("diff_ratio", 0.95)
            .with_field("diff_mad", 55.0),
    );
    let second_flash = Event::new(EventSource::CaptureOcr, "arknights", "roi_change", 28.5)
        .with_field("roi_name", "battlefield")
        .with_field("diff_ratio", 0.94)
        .with_field("diff_mad", 52.0);
    assert!(
        fired_rule(&eng.process(&second_flash), "ak_battle_screen_nuke_flash"),
        "genuine mid-battle double screen nuke flash must trigger ak_battle_screen_nuke_flash"
    );

    // 4. Negative: post-battle fade-to-black right after MISSION ACCOMPLISHED (even within 10s of enemy_total)
    let mut end_eng = TriggerEngine::new();
    end_eng.load_pack(&det_pack);
    end_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 10.0)
            .with_field("enemy_total", 41i64)
            .with_field("enemy_defeated", 0i64),
    );
    end_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 70.0)
            .with_field("enemy_total", 41i64)
            .with_field("enemy_defeated", 41i64),
    );
    end_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 71.0)
            .with_field("roi_name", "center_banner")
            .with_field("text", "任务 MISSION ACCOMPLISHED 完成"),
    );
    for t in [73.0, 74.5] {
        let end_black = Event::new(EventSource::CaptureOcr, "arknights", "roi_change", t)
            .with_field("roi_name", "battlefield")
            .with_field("diff_ratio", 0.98)
            .with_field("diff_mad", 64.0);
        assert!(
            !fired_rule(&end_eng.process(&end_black), "ak_battle_screen_nuke_flash"),
            "post-battle fade-to-black at t={t} must NOT trigger ak_battle_screen_nuke_flash"
        );
    }

    // 5. Negative: rapid Battle 1 -> Battle 2 re-entry loading black screen within 10s of Battle 1 HUD
    let mut reentry_eng = TriggerEngine::new();
    reentry_eng.load_pack(&det_pack);
    reentry_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 10.0)
            .with_field("enemy_total", 41i64)
            .with_field("enemy_defeated", 0i64),
    );
    reentry_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 35.0)
            .with_field("enemy_total", 41i64)
            .with_field("enemy_defeated", 5i64),
    );
    reentry_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 41.0)
            .with_field("roi_name", "bottom_right")
            .with_field("text", "开始 行动 OPERATION START"),
    );
    for t in [42.5, 43.5] {
        let load_black = Event::new(EventSource::CaptureOcr, "arknights", "roi_change", t)
            .with_field("roi_name", "battlefield")
            .with_field("diff_ratio", 0.98)
            .with_field("diff_mad", 66.0);
        assert!(
            !fired_rule(&reentry_eng.process(&load_black), "ak_battle_screen_nuke_flash"),
            "Battle 2 re-entry loading black screen at t={t} must NOT trigger ak_battle_screen_nuke_flash"
        );
    }
}
