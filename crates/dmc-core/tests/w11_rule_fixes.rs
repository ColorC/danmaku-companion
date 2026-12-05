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

