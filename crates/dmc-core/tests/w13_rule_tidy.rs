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
fn w13_fix1_stage_context_only_fires_early_and_blocks_settlement_or_blackscreen() {
    let pack = load_pack("formulaic-arknights");

    // Positive: opening/early battle on JT8-3 (BV1dMhGzWEsQ t=24..29s) triggers ak_battle_entity_stage_context
    let mut early_eng = TriggerEngine::with_seed(20261204);
    early_eng.load_pack(&pack);
    early_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "screen_state", 24.0)
            .with_field("is_black", false),
    );
    early_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 24.0)
            .with_field("roi_name", "center_banner")
            .with_field("text", "OPERATION JT8-3 昂首，足践烈焰"),
    );
    // Loading card before enemy_total exists must NOT fire yet
    let pre_battle = early_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 24.0)
            .with_field("stage_code", "JT8-3"),
    );
    assert!(
        !fired_rule(&pre_battle, "ak_battle_entity_stage_context"),
        "pre-battle loading card before enemy_total must not fire stage context"
    );

    // Battle opens (0/44, enemy_progress=0.0 < 0.3) -> FIRES!
    let open_hud = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 29.0)
        .with_field("enemy_defeated", 0i64)
        .with_field("enemy_total", 44i64)
        .with_field("enemy_remaining", 44i64)
        .with_field("enemy_progress", 0.0f64)
        .with_field("dp_cost", 15i64);
    let open_acts = early_eng.process(&open_hud);
    assert!(
        fired_rule(&open_acts, "ak_battle_entity_stage_context"),
        "opening battle on JT8-3 must trigger ak_battle_entity_stage_context, got {open_acts:?}"
    );

    // Negative 1: mid/late battle (enemy_progress >= 0.3) must NOT fire even with fresh stage_code
    let mut mid_eng = TriggerEngine::new();
    mid_eng.load_pack(&pack);
    mid_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 100.0)
            .with_field("enemy_defeated", 14i64)
            .with_field("enemy_total", 44i64)
            .with_field("enemy_remaining", 30i64)
            .with_field("enemy_progress", 0.3182f64),
    );
    let mid_stage = mid_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 102.0)
            .with_field("stage_code", "JT8-3"),
    );
    assert!(
        !fired_rule(&mid_stage, "ak_battle_entity_stage_context"),
        "mid-battle enemy_progress >= 0.3 must NOT fire ak_battle_entity_stage_context, got {mid_stage:?}"
    );

    // Negative 2: exact BV1dMhGzWEsQ E04 settlement sequence (t=282..289s: OPERATION JT8-3 -> blackscreen)
    let mut e04_eng = TriggerEngine::new();
    e04_eng.load_pack(&pack);
    e04_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 282.0)
            .with_field("enemy_defeated", 44i64)
            .with_field("enemy_total", 44i64)
            .with_field("enemy_remaining", 0i64)
            .with_field("enemy_progress", 1.0f64),
    );
    e04_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 283.0)
            .with_field("roi_name", "center_banner")
            .with_field("text", "任务 MISSION ACCOMPLISHED RHODESISLAND 完成"),
    );
    e04_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "screen_state", 285.0)
            .with_field("is_black", true),
    );
    e04_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "screen_state", 286.0)
            .with_field("is_black", false),
    );
    e04_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 286.0)
            .with_field("roi_name", "top_left")
            .with_field("text", "OPERATION JT8-3"),
    );
    e04_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 286.0)
            .with_field("roi_name", "operator_panel")
            .with_field("text", "行动结束 MISSIONRESULTS ISLAND 120 0/100000"),
    );
    let settle_stage = e04_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 286.0)
            .with_field("stage_code", "JT8-3"),
    );
    assert!(
        !fired_rule(&settle_stage, "ak_battle_entity_stage_context"),
        "settlement screen OPERATION JT8-3 must NOT fire ak_battle_entity_stage_context, got {settle_stage:?}"
    );

    // Negative 3: early 0-star retreat settlement at enemy_progress=0.0 (enemy_remaining > 0 still in state!)
    let mut retreat_eng = TriggerEngine::new();
    retreat_eng.load_pack(&pack);
    retreat_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 13.6)
            .with_field("enemy_defeated", 0i64)
            .with_field("enemy_total", 44i64)
            .with_field("enemy_remaining", 44i64)
            .with_field("enemy_progress", 0.0f64),
    );
    retreat_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 18.0)
            .with_field("roi_name", "center_banner")
            .with_field("text", "放弃行动将会恢复理智 是否放弃行动？"),
    );
    retreat_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 22.4)
            .with_field("roi_name", "center_banner")
            .with_field("text", "演习 任务失败 MISSIONFAILED"),
    );
    let retreat_settle = retreat_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 28.0)
            .with_field("stage_code", "JT8-3"),
    );
    assert!(
        !fired_rule(&retreat_settle, "ak_battle_entity_stage_context"),
        "early retreat settlement with recent failure/retreat text must NOT fire stage context, got {retreat_settle:?}"
    );

    // Negative 4: black screen blocks stage context even when enemy_progress < 0.3
    let mut black_eng = TriggerEngine::new();
    black_eng.load_pack(&pack);
    black_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 10.0)
            .with_field("enemy_defeated", 1i64)
            .with_field("enemy_total", 44i64)
            .with_field("enemy_remaining", 43i64)
            .with_field("enemy_progress", 0.0227f64),
    );
    black_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "screen_state", 11.0)
            .with_field("is_black", true),
    );
    let black_stage = black_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 11.5)
            .with_field("stage_code", "JT8-3"),
    );
    assert!(
        !fired_rule(&black_stage, "ak_battle_entity_stage_context"),
        "black screen must block ak_battle_entity_stage_context, got {black_stage:?}"
    );
}

#[test]
fn w13_fix2_action_flurry_blocks_recent_retreat_or_settlement_and_fires_in_battle() {
    let mut det_pack = load_pack("formulaic-arknights");
    for rule in &mut det_pack.rules {
        if rule.id == "ak_battle_action_flurry" {
            rule.probability = 1.0;
        }
    }

    // Negative 1: W11 events.jsonl retreat confirm -> MISSIONFAILED transition at wall_s=13.6..23.5
    let mut w11_eng = TriggerEngine::new();
    w11_eng.load_pack(&det_pack);
    w11_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 13.625)
            .with_field("enemy_defeated", 0i64)
            .with_field("enemy_total", 41i64)
            .with_field("enemy_remaining", 41i64)
            .with_field("enemy_progress", 0.0f64),
    );
    w11_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 18.028)
            .with_field("roi_name", "center_banner")
            .with_field("text", "放弃动将会恢复6理智（全部返还）： +6 是否放弃行动？"),
    );
    w11_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 22.365)
            .with_field("roi_name", "center_banner")
            .with_field("text", "演习 任务失败 可使用演习 不消耗理智模拟作战 MISSIONFAILED"),
    );
    for t in [22.4, 22.9, 23.5] {
        let roi = Event::new(EventSource::CaptureOcr, "arknights", "roi_change", t)
            .with_field("roi_name", "battlefield")
            .with_field("diff_ratio", 0.78)
            .with_field("diff_mad", 40.0);
        let acts = w11_eng.process(&roi);
        assert!(
            !fired_rule(&acts, "ak_battle_action_flurry"),
            "W11 retreat->failure transition at t={t} must NOT trigger ak_battle_action_flurry, got {acts:?}"
        );
    }

    // Negative 2: retreat confirm box alone (within 10s, even before settlement appears)
    let mut confirm_eng = TriggerEngine::new();
    confirm_eng.load_pack(&det_pack);
    confirm_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 10.0)
            .with_field("enemy_defeated", 5i64)
            .with_field("enemy_total", 41i64)
            .with_field("enemy_remaining", 36i64)
            .with_field("enemy_progress", 0.122f64),
    );
    confirm_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 22.0)
            .with_field("enemy_defeated", 6i64)
            .with_field("enemy_total", 41i64)
            .with_field("enemy_remaining", 35i64)
            .with_field("enemy_progress", 0.146f64),
    );
    confirm_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 23.0)
            .with_field("roi_name", "center_banner")
            .with_field("text", "是否放弃行动？"),
    );
    for t in [24.0, 25.0] {
        let roi = Event::new(EventSource::CaptureOcr, "arknights", "roi_change", t)
            .with_field("roi_name", "battlefield")
            .with_field("diff_ratio", 0.72)
            .with_field("diff_mad", 36.0);
        assert!(
            !fired_rule(&confirm_eng.process(&roi), "ak_battle_action_flurry"),
            "retreat confirm dialog within 10s at t={t} must block ak_battle_action_flurry"
        );
    }

    // Negative 3: no-space settlement word MISSIONACCOMPLISHED within 10s
    let mut settle_eng = TriggerEngine::new();
    settle_eng.load_pack(&det_pack);
    settle_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 10.0)
            .with_field("enemy_defeated", 0i64)
            .with_field("enemy_total", 41i64)
            .with_field("enemy_remaining", 41i64)
            .with_field("enemy_progress", 0.0f64),
    );
    settle_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 30.0)
            .with_field("enemy_defeated", 40i64)
            .with_field("enemy_total", 41i64)
            .with_field("enemy_remaining", 1i64)
            .with_field("enemy_progress", 0.9756f64),
    );
    settle_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 31.0)
            .with_field("roi_name", "center_banner")
            .with_field("text", "MISSIONACCOMPLISHED"),
    );
    for t in [32.0, 33.0] {
        let roi = Event::new(EventSource::CaptureOcr, "arknights", "roi_change", t)
            .with_field("roi_name", "battlefield")
            .with_field("diff_ratio", 0.75)
            .with_field("diff_mad", 38.0);
        assert!(
            !fired_rule(&settle_eng.process(&roi), "ak_battle_action_flurry"),
            "recent MISSIONACCOMPLISHED at t={t} must block ak_battle_action_flurry"
        );
    }

    // Positive: genuine mid-battle combat flurry (>10s clear of any confirm/settlement text) FIRES!
    let mut combat_eng = TriggerEngine::new();
    combat_eng.load_pack(&det_pack);
    combat_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 10.0)
            .with_field("enemy_defeated", 0i64)
            .with_field("enemy_total", 41i64)
            .with_field("enemy_remaining", 41i64)
            .with_field("enemy_progress", 0.0f64),
    );
    combat_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 25.0)
            .with_field("enemy_defeated", 12i64)
            .with_field("enemy_total", 41i64)
            .with_field("enemy_remaining", 29i64)
            .with_field("enemy_progress", 0.2927f64),
    );
    combat_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "roi_change", 26.0)
            .with_field("roi_name", "battlefield")
            .with_field("diff_ratio", 0.68)
            .with_field("diff_mad", 32.0),
    );
    let second_spike = Event::new(EventSource::CaptureOcr, "arknights", "roi_change", 27.5)
        .with_field("roi_name", "battlefield")
        .with_field("diff_ratio", 0.71)
        .with_field("diff_mad", 34.0);
    assert!(
        fired_rule(&combat_eng.process(&second_spike), "ak_battle_action_flurry"),
        "genuine mid-battle flurry must trigger ak_battle_action_flurry"
    );
}

#[test]
fn w13_fix3_nospace_english_variants_and_mission_failed_retains_abandon() {
    let laugh_pack = load_pack("laugh-on-death");
    let ak_pack = load_pack("formulaic-arknights");

    // 1. laugh-on-death: Positive on English-only no-space "MISSIONFAILED" and "YOUDIED"
    for (t, text) in [(10.0, "MISSIONFAILED"), (40.0, "YOUDIED")] {
        let mut eng = TriggerEngine::new();
        eng.load_pack(&laugh_pack);
        let ev = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", t)
            .with_field("roi_name", "center_banner")
            .with_field("text", text);
        assert!(
            fired_rule(&eng.process(&ev), "laugh_on_mission_failed_ocr"),
            "no-space failure text '{text}' must trigger laugh_on_mission_failed_ocr"
        );
    }

    // 2. laugh-on-death: Negative when confirm box mentions MISSIONFAILED
    let mut laugh_neg = TriggerEngine::new();
    laugh_neg.load_pack(&laugh_pack);
    let confirm_ev = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 15.0)
        .with_field("roi_name", "center_banner")
        .with_field("text", "是否放弃？现在退出将判定 MISSIONFAILED");
    assert!(
        !fired_rule(&laugh_neg.process(&confirm_ev), "laugh_on_mission_failed_ocr"),
        "confirm dialog must still NOT trigger laugh_on_mission_failed_ocr"
    );

    // 3. ak_battle_mission_failed: Positive on English-only "MISSIONFAILED" AND preserves "放弃行动"
    for text in ["MISSIONFAILED", "放弃行动将会恢复6理智 是否放弃行动？"] {
        let mut eng = TriggerEngine::new();
        eng.load_pack(&ak_pack);
        let ev = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 20.0)
            .with_field("roi_name", "center_banner")
            .with_field("text", text);
        assert!(
            fired_rule(&eng.process(&ev), "ak_battle_mission_failed"),
            "ak_battle_mission_failed must fire on '{text}'"
        );
    }

    // 4. ak_battle_mission_clear: Positive on no-space "MISSIONACCOMPLISHED" and clean "MISSIONRESULTS"
    for text in ["MISSIONACCOMPLISHED", "MISSIONRESULTS 0/100000"] {
        let mut eng = TriggerEngine::new();
        eng.load_pack(&ak_pack);
        let ev = Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 30.0)
            .with_field("roi_name", "center_banner")
            .with_field("text", text);
        assert!(
            fired_rule(&eng.process(&ev), "ak_battle_mission_clear"),
            "ak_battle_mission_clear must fire on clean '{text}'"
        );
    }

    // 5. ak_battle_mission_clear: Negative on English-only "MISSIONFAILED" followed by "MISSIONRESULTS" (0-star refund)
    let mut refund_eng = TriggerEngine::new();
    refund_eng.load_pack(&ak_pack);
    refund_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 22.0)
            .with_field("roi_name", "center_banner")
            .with_field("text", "MISSIONFAILED"),
    );
    let results_after_fail = refund_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 31.0)
            .with_field("roi_name", "center_banner")
            .with_field("text", "MISSIONRESULTS 0/100000"),
    );
    assert!(
        !fired_rule(&results_after_fail, "ak_battle_mission_clear"),
        "MISSIONRESULTS after MISSIONFAILED must NOT trigger ak_battle_mission_clear"
    );

    // 6. ak_battle_screen_nuke_flash: Negative when no-space "OPERATIONSTART" / "MISSIONACCOMPLISHED" occurred within 10s
    let mut det_pack = ak_pack.clone();
    for rule in &mut det_pack.rules {
        if rule.id == "ak_battle_screen_nuke_flash" {
            rule.probability = 1.0;
        }
    }
    let mut nuke_eng = TriggerEngine::new();
    nuke_eng.load_pack(&det_pack);
    nuke_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 10.0)
            .with_field("enemy_total", 41i64)
            .with_field("enemy_defeated", 0i64),
    );
    nuke_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 25.0)
            .with_field("enemy_total", 41i64)
            .with_field("enemy_defeated", 10i64),
    );
    nuke_eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hit", 26.0)
            .with_field("roi_name", "center_banner")
            .with_field("text", "MISSIONACCOMPLISHED"),
    );
    for t in [27.0, 28.0] {
        let ev = Event::new(EventSource::CaptureOcr, "arknights", "roi_change", t)
            .with_field("roi_name", "battlefield")
            .with_field("diff_ratio", 0.96)
            .with_field("diff_mad", 55.0);
        assert!(
            !fired_rule(&nuke_eng.process(&ev), "ak_battle_screen_nuke_flash"),
            "no-space MISSIONACCOMPLISHED within 10s must block ak_battle_screen_nuke_flash"
        );
    }
}

#[test]
fn w13_fix5_shared_entity_pool_cooldown_group_prevents_back_to_back_draws() {
    let mut pack = load_pack("formulaic-arknights");

    // 1. Structural invariant: every enabled rule drawing from the operator or stage entity pool
    //    must declare the shared cooldown group for that pool namespace.
    let mut op_pool_rules = 0usize;
    let mut stage_pool_rules = 0usize;
    for rule in &pack.rules {
        if !rule.enabled {
            continue;
        }
        let uses_op_pool = rule.actions.iter().any(|a| {
            matches!(
                a,
                ActionTemplate::FieldDanmakuPool { pool_namespace, .. } if pool_namespace == "operator"
            )
        });
        let uses_stage_pool = rule.actions.iter().any(|a| {
            matches!(
                a,
                ActionTemplate::FieldDanmakuPool { pool_namespace, .. } if pool_namespace == "stage"
            )
        });
        if uses_op_pool {
            op_pool_rules += 1;
            assert_eq!(
                rule.cooldown_group.as_deref(),
                Some("ak_entity_op"),
                "operator-pool rule '{}' must belong to cooldown_group 'ak_entity_op'",
                rule.id
            );
            assert!(
                rule.group_cooldown_secs >= 8.0,
                "operator-pool rule '{}' must have group_cooldown_secs >= 8.0, got {}",
                rule.id,
                rule.group_cooldown_secs
            );
        }
        if uses_stage_pool {
            stage_pool_rules += 1;
            assert_eq!(
                rule.cooldown_group.as_deref(),
                Some("ak_entity_stage"),
                "stage-pool rule '{}' must belong to cooldown_group 'ak_entity_stage'",
                rule.id
            );
            assert!(
                rule.group_cooldown_secs >= 10.0,
                "stage-pool rule '{}' must have group_cooldown_secs >= 10.0, got {}",
                rule.id,
                rule.group_cooldown_secs
            );
        }
    }
    assert!(
        op_pool_rules >= 10,
        "expected >= 10 enabled operator-pool rules in ak_entity_op, got {op_pool_rules}"
    );
    assert!(
        stage_pool_rules >= 2,
        "expected >= 2 enabled stage-pool rules in ak_entity_stage, got {stage_pool_rules}"
    );

    // 2. Runtime behavior (BV1kjAUeTELS E05 t=30s 伊内丝 back-to-back collision):
    //    Make deploy/retreat deterministic (probability=1.0) so only the cooldown group can block them.
    for rule in &mut pack.rules {
        if matches!(
            rule.id.as_str(),
            "ak_battle_entity_operator_focus"
                | "ak_battle_operator_deploy"
                | "ak_battle_redeploy_single"
                | "ak_battle_wave_milestone"
        ) {
            rule.probability = 1.0;
        }
    }

    let mut eng = TriggerEngine::with_seed(20261204);
    eng.load_pack(&pack);

    // Seed battle for >10s so IN_BATTLE_CALM_GUARD (min_age_secs=10) is satisfied
    eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 10.0)
            .with_field("enemy_defeated", 0i64)
            .with_field("enemy_total", 40i64)
            .with_field("enemy_remaining", 40i64)
            .with_field("enemy_progress", 0.0f64)
            .with_field("deploy_limit", 8i64)
            .with_field("redeploy_cd_count", 0i64),
    );
    eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 25.0)
            .with_field("enemy_defeated", 0i64)
            .with_field("enemy_total", 40i64)
            .with_field("enemy_remaining", 40i64)
            .with_field("enemy_progress", 0.0f64)
            .with_field("deploy_limit", 8i64),
    );

    // t=30.0: Select 伊内丝 -> ak_battle_entity_operator_focus fires and arms ak_entity_op (10s)
    let focus_acts = eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 30.0)
            .with_field("selected_operator", "伊内丝"),
    );
    assert!(
        fired_rule(&focus_acts, "ak_battle_entity_operator_focus"),
        "expected ak_battle_entity_operator_focus to fire at t=30.0"
    );

    // Negative: 0.4s later deploy_limit drops -> ak_battle_operator_deploy MUST be blocked by ak_entity_op!
    let deploy_blocked = eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 30.4)
            .with_field("deploy_limit", 7i64),
    );
    assert!(
        !fired_rule(&deploy_blocked, "ak_battle_operator_deploy"),
        "ak_battle_operator_deploy within 0.4s must NOT double-draw from 伊内丝 pool: {deploy_blocked:?}"
    );

    // Negative: 0.9s later redeploy_cd_count rises -> ak_battle_redeploy_single MUST also be blocked!
    let redeploy_blocked = eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 30.9)
            .with_field("redeploy_cd_count", 1i64),
    );
    assert!(
        !fired_rule(&redeploy_blocked, "ak_battle_redeploy_single"),
        "ak_battle_redeploy_single within 0.9s must NOT double-draw from 伊内丝 pool: {redeploy_blocked:?}"
    );

    // Positive: at t=41.5 (> 10s group cooldown), deploying another operator DOES fire ak_battle_operator_deploy!
    eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 40.5)
            .with_field("enemy_total", 40i64)
            .with_field("enemy_remaining", 34i64)
            .with_field("enemy_progress", 0.15f64),
    );
    let deploy_ok = eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 41.5)
            .with_field("deploy_limit", 6i64),
    );
    assert!(
        fired_rule(&deploy_ok, "ak_battle_operator_deploy"),
        "after 10s group cooldown expires, ak_battle_operator_deploy must fire normally, got {deploy_ok:?}"
    );

    // 3. Stage cooldown group (ak_entity_stage): stage_context at t=42.0 blocks wave_milestone 2s later,
    //    then allows wave_milestone after 12s cooldown expires.
    let stage_open = eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 42.0)
            .with_field("stage_code", "JT8-3"),
    );
    assert!(
        fired_rule(&stage_open, "ak_battle_entity_stage_context"),
        "stage context should fire at t=42.0 (enemy_progress=0.15 < 0.3)"
    );
    let wave_blocked = eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 44.0)
            .with_field("enemy_defeated", 11i64)
            .with_field("enemy_total", 40i64)
            .with_field("enemy_remaining", 29i64)
            .with_field("enemy_progress", 0.275f64),
    );
    assert!(
        !fired_rule(&wave_blocked, "ak_battle_wave_milestone"),
        "ak_battle_wave_milestone 2s after stage_context must be blocked by ak_entity_stage, got {wave_blocked:?}"
    );
    let wave_ok = eng.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 56.0)
            .with_field("enemy_defeated", 21i64)
            .with_field("enemy_total", 40i64)
            .with_field("enemy_remaining", 19i64)
            .with_field("enemy_progress", 0.525f64),
    );
    assert!(
        fired_rule(&wave_ok, "ak_battle_wave_milestone"),
        "after 12s ak_entity_stage cooldown expires, ak_battle_wave_milestone must fire, got {wave_ok:?}"
    );
}
