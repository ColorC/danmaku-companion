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
fn w13_fix3_nospace_english_variants_and_mission_failed_retains_abandon() {
    let laugh_pack = load_pack("laugh-on-death");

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

}

