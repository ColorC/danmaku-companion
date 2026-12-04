//! End-to-end CLI tests for `dmc pack import-fixed` and `dmc video --dry-run-range`.

use std::fs;
use std::process::Command;

use dmc_audio::write_mono_wav_i16;
use dmc_core::ContentPack;

fn dmc_bin() -> &'static str {
    env!("CARGO_BIN_EXE_dmc")
}

#[test]
fn cli_import_fixed_and_video_dry_run_end_to_end() {
    let dir = tempfile::tempdir().expect("tempdir");

    let w4_fixed = dir.path().join("fixed.jsonl");
    fs::write(
        &w4_fixed,
        concat!(
            r#"{"story_id":"level_st_14-01","line_index":38,"offset_ms":450,"text":"兔兔竖耳朵了好可爱","mode":1,"color":16777215,"fontsize":25,"source_id":"BV1eT421X7Nc#p1","source_progress_ms":10000,"source_dm_id":"1","mid_hash":"a","weight":5,"merged_count":1}"#,
            "\n",
            r#"{"story_id":"level_st_14-01","line_index":39,"offset_ms":800,"text":"大小特泪目","mode":5,"color":16766720,"fontsize":25,"source_id":"BV1Zp421S739#p1","source_progress_ms":20000,"source_dm_id":"2","mid_hash":"b","weight":5,"merged_count":1}"#,
            "\n",
        ),
    )
    .unwrap();

    let voice_stage = dir.path().join("voice_stage");
    write_mono_wav_i16(
        &voice_stage.join("assets/voice/level_st_14-01_0038.wav"),
        16000,
        &[0i16; 1600],
    )
    .unwrap();
    let voice_jsonl = voice_stage.join("voice.jsonl");
    fs::write(
        &voice_jsonl,
        r#"{"story_id":"level_st_14-01","line_index":38,"offset_secs":0.0,"asset":"assets/voice/level_st_14-01_0038.wav","speaker":"阿米娅","text":"博士！"}"#,
    )
    .unwrap();

    let out_pack = dir.path().join("pack-14-1");
    let out = Command::new(dmc_bin())
        .args([
            "pack",
            "import-fixed",
            w4_fixed.to_str().unwrap(),
            "--out",
            out_pack.to_str().unwrap(),
            "--id",
            "arknights-main14-14-1",
            "--name",
            "明日方舟 14-1 剧情伴玩包",
            "--game",
            "arknights",
            "--source",
            "杨颜同学 14-1|https://www.bilibili.com/video/BV1eT421X7Nc|杨颜同学|固定弹幕源",
            "--voice",
            voice_jsonl.to_str().unwrap(),
            "--voice-assets-dir",
            voice_stage.to_str().unwrap(),
        ])
        .output()
        .expect("run dmc pack import-fixed");
    assert!(
        out.status.success(),
        "import-fixed failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let pack = ContentPack::load_dir(&out_pack).expect("load imported pack");
    pack.validate_assets().expect("validate imported pack assets");
    assert_eq!(pack.fixed_danmaku.len(), 2);
    assert_eq!(pack.voice_lines.len(), 1);

    // Offline anchors matching video playback timestamps
    let anchors_file = dir.path().join("anchors.jsonl");
    fs::write(
        &anchors_file,
        concat!(
            r#"{"story_id":"level_st_14-01","line_index":37,"t_start_ms":100000,"t_end_ms":105000,"speaker":"博士","ref_text":"上一句"}"#,
            "\n",
            r#"{"story_id":"level_st_14-01","line_index":38,"t_start_ms":120000,"t_end_ms":126000,"speaker":"阿米娅","ref_text":"博士！"}"#,
            "\n",
            r#"{"story_id":"level_st_14-01","line_index":39,"t_start_ms":127000,"t_end_ms":133000,"speaker":"特蕾西娅","ref_text":"欢迎回来。"}"#,
            "\n",
        ),
    )
    .unwrap();

    let vid_out = Command::new(dmc_bin())
        .args([
            "video",
            "--pack",
            out_pack.to_str().unwrap(),
            "--anchors",
            anchors_file.to_str().unwrap(),
            "--dry-run-range",
            "119.0,130.0",
        ])
        .output()
        .expect("run dmc video --dry-run-range");
    assert!(
        vid_out.status.success(),
        "video dry-run failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&vid_out.stdout),
        String::from_utf8_lossy(&vid_out.stderr)
    );
    let stdout = String::from_utf8_lossy(&vid_out.stdout);
    assert!(stdout.contains("命中 2 锚点"), "stdout:\n{stdout}");
    assert!(stdout.contains("产出 2 条弹幕、1 条台词配音"), "stdout:\n{stdout}");
}
