use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

#[test]
fn cli_replay_supports_external_pools_and_blackscreen_tail_truncation() {
    let bin = env!("CARGO_BIN_EXE_dmc-console");
    let pack = workspace_root().join("examples").join("formulaic-arknights");
    let tmp = std::env::temp_dir().join(format!("dmc_w12_replay_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();

    // Custom external pool bundle for an operator not in the compact sample pool
    let pools_path = tmp.join("extra_pools.json");
    fs::write(
        &pools_path,
        r##"{
  "schema_version": 1,
  "game": "arknights",
  "pools": {
    "operator": {
      "麦哲伦": [
        {"text": "她是小企鹅！", "weight": 2.0, "mode": "scroll", "color": "#FFFFFF", "font_size": 22.0, "delay_secs": 0.0}
      ]
    }
  }
}"##,
    )
    .unwrap();

    // Synthetic event script: battle starts -> select 麦哲伦 -> mission clear at t=50.0s (delayed tail up to 53.0s)
    // -> black screen at t=50.5s should truncate every delayed tail with fire_at > 50.5s!
    let script_path = tmp.join("events.jsonl");
    let events = [
        r#"{"source":"capture_ocr","game":"arknights","kind":"ocr_hud","fields":{"enemy_total":40,"enemy_defeated":10,"deploy_limit":5},"t":10.0}"#,
        r#"{"source":"capture_ocr","game":"arknights","kind":"ocr_hud","fields":{"selected_operator":"麦哲伦"},"t":20.0}"#,
        r#"{"source":"capture_ocr","game":"arknights","kind":"ocr_hit","fields":{"roi_name":"center_banner","text":"MISSION ACCOMPLISHED 行动完成"},"t":50.0}"#,
        r#"{"source":"capture_ocr","game":"arknights","kind":"screen_state","fields":{"is_black":true,"mean_luma":2.1,"dark_ratio":0.99},"t":50.5}"#,
    ];
    fs::write(&script_path, events.join("\n") + "\n").unwrap();

    let out = Command::new(bin)
        .args([
            "replay",
            script_path.to_str().unwrap(),
            "--pack",
            pack.to_str().unwrap(),
            "--pools",
            pools_path.to_str().unwrap(),
            "--dry-run",
        ])
        .output()
        .expect("run dmc-console replay");
    assert!(
        out.status.success(),
        "dmc-console failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);

    // 1. External pool line for 麦哲伦 appeared
    assert!(
        stdout.contains("她是小企鹅！"),
        "expected external pool line for 麦哲伦 in stdout:\n{stdout}"
    );
    // 2. Truncation summary reports dropped delayed tail lines and NO danmaku fires after t=50.50s
    assert!(
        stdout.contains("截断延迟尾段"),
        "expected blackout truncation note in stdout:\n{stdout}"
    );
    // 3. R2: the blackout also wipes danmaku already on screen (overlay ClearAll), not only pending tails
    assert!(
        stdout.contains("[ak_battle_blackscreen_cutoff] CLEAR_SCREEN"),
        "expected blackout to clear on-screen danmaku:
{stdout}"
    );
    for line in stdout.lines() {
        if let Some(rest) = line.trim().strip_prefix("+@") {
            if let Some((sec_str, _)) = rest.split_once('s') {
                if let Ok(sec) = sec_str.trim().parse::<f64>() {
                    assert!(
                        sec <= 50.51,
                        "delayed tail action escaped blackout cutoff at t=50.5s: {line}"
                    );
                }
            }
        }
    }

    let _ = fs::remove_dir_all(&tmp);
}
