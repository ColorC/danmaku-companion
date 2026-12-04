//! R2 发布前必修：选中干员 4 秒过期 / 面板关闭清空、黑屏清屏。

use std::path::PathBuf;

use dmc_core::*;

fn pack() -> ContentPack {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("examples")
        .join("formulaic-arknights");
    ContentPack::load_dir(&dir).expect("load formulaic-arknights")
}

fn texts(acts: &[ScheduledAction]) -> Vec<String> {
    acts.iter()
        .filter_map(|a| match &a.action {
            ResolvedAction::Danmaku(d) => Some(d.text.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn r2_every_state_read_of_selected_operator_expires_within_4s() {
    let pack = pack();
    let mut checked = 0;
    for rule in &pack.rules {
        for act in &rule.actions {
            if let ActionTemplate::FieldDanmakuPool {
                key_field,
                key_source,
                max_key_stale_secs,
                ..
            } = act
            {
                if key_field == "selected_operator" && *key_source == ValueSource::State {
                    checked += 1;
                    assert!(
                        max_key_stale_secs.is_some_and(|s| s <= 4.0 + 1e-9),
                        "rule '{}' reads selected_operator from state with stale window {:?} (> 4s)",
                        rule.id,
                        max_key_stale_secs
                    );
                }
            }
        }
    }
    assert!(
        checked >= 5,
        "expected several entity-aware state rules, saw {checked}"
    );
}

fn ttl_probe_engine() -> TriggerEngine {
    let rule: TriggerRule = serde_json::from_str(
        r#"{
        "id": "probe", "name": "probe", "game": "arknights", "event_kinds": ["ocr_hud"],
        "conditions": [{"type": "field", "field": "enemy_defeated", "source": "event", "op": "exists"}],
        "cooldown_secs": 0.0,
        "actions": [{
            "kind": "field_danmaku_pool", "key_field": "selected_operator", "key_source": "state",
            "pool_namespace": "operator", "max_key_stale_secs": 4.0,
            "pools": {"伊内丝": [{"text": "伊内丝铺地板！", "weight": 1.0}]},
            "fallback_choices": [{"text": "FALLBACK", "weight": 1.0}]
        }]
    }"#,
    )
    .expect("probe rule");
    let mut engine = TriggerEngine::with_seed(7);
    engine.add_rule(rule);
    engine
}

fn kill(t: f64, n: i64) -> Event {
    Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", t).with_field("enemy_defeated", n)
}

#[test]
fn r2_selected_operator_is_used_within_4s_then_expires() {
    let mut engine = ttl_probe_engine();
    engine.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 10.0)
            .with_field("selected_operator", "伊内丝"),
    );
    assert_eq!(
        texts(&engine.process(&kill(13.5, 1))),
        vec!["伊内丝铺地板！"]
    );
    assert_eq!(
        texts(&engine.process(&kill(14.5, 2))),
        vec!["FALLBACK"],
        "4.5s after selection must be stale"
    );
}

#[test]
fn r2_panel_close_null_clears_selected_operator_immediately() {
    let mut engine = ttl_probe_engine();
    engine.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 10.0)
            .with_field("selected_operator", "伊内丝"),
    );
    // Panel closes 1s later (HUD tracker emits selected_operator = null) ...
    engine.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 11.0)
            .with_field("selected_operator", FieldValue::Null),
    );
    // ... so even inside the 4s window the operator is no longer quoted.
    assert_eq!(texts(&engine.process(&kill(12.0, 1))), vec!["FALLBACK"]);
}

#[test]
fn r2_panel_close_event_alone_fires_no_rule_in_real_pack() {
    let pack = pack();
    let mut engine = TriggerEngine::with_seed(20261204);
    engine.load_pack(&pack);
    engine.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 10.0)
            .with_field("enemy_total", 40i64)
            .with_field("enemy_defeated", 2i64)
            .with_field("deploy_limit", 6i64),
    );
    engine.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 15.0)
            .with_field("selected_operator", "伊内丝"),
    );
    let closed = engine.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "ocr_hud", 16.0)
            .with_field("selected_operator", FieldValue::Null),
    );
    assert!(
        closed.is_empty(),
        "panel-close clear event must not trigger danmaku: {closed:?}"
    );
}

#[test]
fn r2_blackout_cutoff_also_clears_on_screen_danmaku() {
    let pack = pack();
    let rule = pack
        .rules
        .iter()
        .find(|r| r.id == "ak_battle_blackscreen_cutoff")
        .expect("blackscreen rule");
    assert!(rule
        .actions
        .iter()
        .any(|a| matches!(a, ActionTemplate::CancelPending(c) if c.clear_on_screen)));

    let mut engine = TriggerEngine::with_seed(1);
    engine.load_pack(&pack);
    let acts = engine.process(
        &Event::new(EventSource::CaptureOcr, "arknights", "screen_state", 90.0)
            .with_field("is_black", true)
            .with_field("mean_luma", 3.5),
    );
    assert!(
        acts.iter()
            .any(|a| matches!(&a.action, ResolvedAction::CancelPending(c) if c.clear_on_screen)),
        "blackout must resolve to a clearing cancel: {acts:?}"
    );

    // Serde: default false, omitted when false, kept when true.
    let c: CancelPendingAction = serde_json::from_str(r#"{"delay_secs": 0.0}"#).unwrap();
    assert!(!c.clear_on_screen);
    assert!(!serde_json::to_string(&c)
        .unwrap()
        .contains("clear_on_screen"));
    let c2: CancelPendingAction = serde_json::from_str(r#"{"clear_on_screen": true}"#).unwrap();
    assert!(serde_json::to_string(&c2)
        .unwrap()
        .contains("\"clear_on_screen\":true"));
}
