//! Import W4 fixed danmaku track JSONL (and optional voice track JSONL) into a W2 `dmc-core` ContentPack.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use dmc_core::pack::{
    validate_relative_path, ContentPack, FixedDanmakuEntry, PackManifest, PackSourceRef,
    PackTracks, VoiceLineEntry,
};
use dmc_core::{DanmakuMode, RgbaColor, TriggerRule};
use serde::{Deserialize, Serialize};

/// Flexible input record accepting both W4 `dmc-align` output and already-normalized W2 entries.
#[derive(Debug, Deserialize)]
struct InputFixedRecord {
    story_id: String,
    line_index: u32,
    #[serde(default)]
    offset_ms: Option<u64>,
    #[serde(default)]
    offset_secs: Option<f64>,
    text: String,
    #[serde(default)]
    mode: Option<serde_json::Value>,
    #[serde(default)]
    color: Option<serde_json::Value>,
    #[serde(default)]
    fontsize: Option<f32>,
    #[serde(default)]
    font_size: Option<f32>,
    #[serde(default)]
    source_id: Option<String>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    weight: Option<u32>,
    #[serde(default)]
    merged_count: Option<u32>,
}

/// Enriched fixed-danmaku JSONL row retaining optional W4/Bilibili heat metadata
/// while remaining 100% compatible with `dmc_core::pack::FixedDanmakuEntry`.
#[derive(Debug, Serialize)]
struct EnrichedFixedEntry<'a> {
    story_id: &'a str,
    line_index: u32,
    offset_secs: f64,
    text: &'a str,
    mode: DanmakuMode,
    color: RgbaColor,
    font_size: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: &'a Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    weight: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    merged_count: Option<u32>,
}

/// Optional input voice record (compatible with `VoiceLineEntry` and Python voice pipeline JSONL).
#[derive(Debug, Deserialize)]
struct InputVoiceRecord {
    story_id: String,
    line_index: u32,
    #[serde(default)]
    offset_secs: Option<f64>,
    #[serde(default)]
    offset_ms: Option<u64>,
    asset: String,
    #[serde(default)]
    speaker: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    volume_db: Option<f32>,
    #[serde(default = "default_voice_duck")]
    duck_bgm_db: Option<f32>,
}

fn default_voice_duck() -> Option<f32> {
    Some(-10.0)
}

#[derive(Debug, Clone)]
pub struct ImportFixedOptions {
    pub input_jsonl: PathBuf,
    pub out_dir: PathBuf,
    pub id: String,
    pub name: String,
    pub version: String,
    pub game: String,
    pub description: String,
    pub authors: Vec<String>,
    pub license: String,
    pub sources: Vec<PackSourceRef>,
    pub voice_jsonl: Option<PathBuf>,
    pub voice_assets_dir: Option<PathBuf>,
    pub rules_json: Option<PathBuf>,
    pub font_size_scale: f32,
    pub max_offset_secs: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct ImportFixedSummary {
    pub out_dir: PathBuf,
    pub fixed_danmaku_count: usize,
    pub skipped_empty_count: usize,
    pub unique_stories: Vec<String>,
    pub unique_danmaku_anchors: usize,
    pub per_source_counts: BTreeMap<String, usize>,
    pub per_mode_counts: BTreeMap<String, usize>,
    pub voice_line_count: usize,
    pub copied_voice_assets: usize,
    pub rules_count: usize,
}

fn parse_mode(val: Option<&serde_json::Value>) -> DanmakuMode {
    match val {
        Some(serde_json::Value::Number(n)) => match n.as_u64() {
            Some(4) => DanmakuMode::Bottom,
            Some(5) => DanmakuMode::Top,
            _ => DanmakuMode::Scroll,
        },
        Some(serde_json::Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "bottom" | "4" => DanmakuMode::Bottom,
            "top" | "5" => DanmakuMode::Top,
            "sidebar" => DanmakuMode::Sidebar,
            _ => DanmakuMode::Scroll,
        },
        _ => DanmakuMode::Scroll,
    }
}

fn parse_color(val: Option<&serde_json::Value>) -> RgbaColor {
    match val {
        Some(serde_json::Value::Number(n)) => {
            let rgb = n.as_u64().unwrap_or(0xFF_FF_FF) as u32;
            let r = ((rgb >> 16) & 0xFF) as u8;
            let g = ((rgb >> 8) & 0xFF) as u8;
            let b = (rgb & 0xFF) as u8;
            RgbaColor::rgb(r, g, b)
        }
        Some(serde_json::Value::String(s)) => RgbaColor::parse_hex(s).unwrap_or(RgbaColor::WHITE),
        Some(serde_json::Value::Array(arr)) if arr.len() >= 3 => {
            let r = arr[0].as_u64().unwrap_or(255) as u8;
            let g = arr[1].as_u64().unwrap_or(255) as u8;
            let b = arr[2].as_u64().unwrap_or(255) as u8;
            let a = arr.get(3).and_then(|v| v.as_u64()).unwrap_or(255) as u8;
            RgbaColor::rgba(r, g, b, a)
        }
        _ => RgbaColor::WHITE,
    }
}

fn mode_label(mode: DanmakuMode) -> &'static str {
    match mode {
        DanmakuMode::Scroll => "scroll",
        DanmakuMode::Top => "top",
        DanmakuMode::Bottom => "bottom",
        DanmakuMode::Sidebar => "sidebar",
    }
}

pub fn parse_source_spec(raw: &str) -> PackSourceRef {
    // Format: "title|url|author|note" (trailing fields optional)
    let parts: Vec<&str> = raw.split('|').map(|s| s.trim()).collect();
    let title = parts.first().copied().unwrap_or("").to_owned();
    let url = parts
        .get(1)
        .copied()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let author = parts
        .get(2)
        .copied()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let note = parts
        .get(3)
        .copied()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    PackSourceRef {
        title,
        url,
        author,
        note,
    }
}

pub fn load_sources_json(path: &Path) -> Result<Vec<PackSourceRef>, String> {
    let text = fs::read_to_string(path)
        .map_err(|e| format!("failed to read sources JSON '{}': {e}", path.display()))?;
    serde_json::from_str(&text)
        .map_err(|e| format!("failed to parse sources JSON '{}': {e}", path.display()))
}

pub fn import_fixed_pack(opts: &ImportFixedOptions) -> Result<ImportFixedSummary, String> {
    let raw_text = fs::read_to_string(&opts.input_jsonl)
        .map_err(|e| format!("failed to read '{}': {e}", opts.input_jsonl.display()))?;

    let mut fixed_danmaku = Vec::new();
    let mut fixed_heat_meta: Vec<(Option<u32>, Option<u32>)> = Vec::new();
    let mut skipped_empty_count = 0usize;
    let mut story_set = BTreeSet::new();
    let mut anchor_set = BTreeSet::new();
    let mut per_source_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut per_mode_counts: BTreeMap<String, usize> = BTreeMap::new();

    for (idx, line) in raw_text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with("//") {
            continue;
        }
        let rec: InputFixedRecord = serde_json::from_str(trimmed).map_err(|e| {
            format!(
                "JSONL parse error in '{}' line {}: {e}",
                opts.input_jsonl.display(),
                idx + 1
            )
        })?;
        let text = rec.text.trim().to_owned();
        if text.is_empty() {
            skipped_empty_count += 1;
            continue;
        }

        let mut offset_secs = match (rec.offset_secs, rec.offset_ms) {
            (Some(s), _) => s.max(0.0),
            (None, Some(ms)) => (ms as f64) / 1000.0,
            (None, None) => 0.0,
        };
        if let Some(cap) = opts.max_offset_secs {
            offset_secs = offset_secs.min(cap.max(0.0));
        }
        offset_secs = (offset_secs * 1000.0).round() / 1000.0;

        let mode = parse_mode(rec.mode.as_ref());
        let color = parse_color(rec.color.as_ref());
        let base_fs = rec
            .font_size
            .or(rec.fontsize)
            .filter(|v| *v > 0.0)
            .unwrap_or(25.0);
        let font_size = (base_fs * opts.font_size_scale).clamp(16.0, 42.0);
        let source = rec
            .source
            .or(rec.source_id)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());

        story_set.insert(rec.story_id.clone());
        anchor_set.insert((rec.story_id.clone(), rec.line_index));
        *per_source_counts
            .entry(source.clone().unwrap_or_else(|| "unknown".to_owned()))
            .or_insert(0) += 1;
        *per_mode_counts
            .entry(mode_label(mode).to_owned())
            .or_insert(0) += 1;

        fixed_heat_meta.push((rec.weight, rec.merged_count));
        fixed_danmaku.push(FixedDanmakuEntry {
            story_id: rec.story_id,
            line_index: rec.line_index,
            offset_secs,
            text,
            mode,
            color,
            font_size,
            source,
        });
    }

    fs::create_dir_all(&opts.out_dir)
        .map_err(|e| format!("failed to create '{}': {e}", opts.out_dir.display()))?;

    let mut voice_lines = Vec::new();
    let mut copied_voice_assets = 0usize;
    if let Some(voice_path) = &opts.voice_jsonl {
        let vtext = fs::read_to_string(voice_path)
            .map_err(|e| format!("failed to read voice JSONL '{}': {e}", voice_path.display()))?;
        let base_src_dir = opts
            .voice_assets_dir
            .clone()
            .or_else(|| voice_path.parent().map(Path::to_path_buf));

        for (idx, line) in vtext.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with("//") {
                continue;
            }
            let vrec: InputVoiceRecord = serde_json::from_str(trimmed).map_err(|e| {
                format!(
                    "voice JSONL parse error in '{}' line {}: {e}",
                    voice_path.display(),
                    idx + 1
                )
            })?;
            let clean_rel = validate_relative_path(&vrec.asset)
                .map_err(|e| format!("unsafe voice asset path '{}': {e}", vrec.asset))?;
            let rel_str = clean_rel.to_string_lossy().replace('\\', "/");
            let dst_file = opts.out_dir.join(&clean_rel);

            if !dst_file.is_file() {
                if let Some(src_root) = &base_src_dir {
                    let src_file = src_root.join(&clean_rel);
                    if src_file.is_file() {
                        if let Some(parent) = dst_file.parent() {
                            fs::create_dir_all(parent).map_err(|e| {
                                format!("failed to create '{}': {e}", parent.display())
                            })?;
                        }
                        fs::copy(&src_file, &dst_file).map_err(|e| {
                            format!(
                                "failed to copy voice asset '{}' -> '{}': {e}",
                                src_file.display(),
                                dst_file.display()
                            )
                        })?;
                        copied_voice_assets += 1;
                    }
                }
            }

            let offset_secs = match (vrec.offset_secs, vrec.offset_ms) {
                (Some(s), _) => s.max(0.0),
                (None, Some(ms)) => (ms as f64) / 1000.0,
                (None, None) => 0.0,
            };

            voice_lines.push(VoiceLineEntry {
                story_id: vrec.story_id,
                line_index: vrec.line_index,
                offset_secs: (offset_secs * 1000.0).round() / 1000.0,
                asset: rel_str,
                speaker: vrec.speaker,
                text: vrec.text,
                volume_db: vrec.volume_db.unwrap_or(0.0),
                duck_bgm_db: vrec.duck_bgm_db,
            });
        }
    }

    let rules: Vec<TriggerRule> = if let Some(rules_path) = &opts.rules_json {
        let rtxt = fs::read_to_string(rules_path)
            .map_err(|e| format!("failed to read rules '{}': {e}", rules_path.display()))?;
        serde_json::from_str(&rtxt)
            .map_err(|e| format!("failed to parse rules '{}': {e}", rules_path.display()))?
    } else {
        Vec::new()
    };

    let mut sources = opts.sources.clone();
    if sources.is_empty() {
        for src in per_source_counts.keys() {
            sources.push(PackSourceRef {
                title: src.clone(),
                url: None,
                author: None,
                note: Some("imported from W4 fixed danmaku track".to_owned()),
            });
        }
    }

    let manifest = PackManifest {
        schema_version: 1,
        id: opts.id.clone(),
        name: opts.name.clone(),
        version: opts.version.clone(),
        game: opts.game.clone(),
        description: opts.description.clone(),
        authors: opts.authors.clone(),
        license: opts.license.clone(),
        sources,
        tracks: PackTracks {
            rules: (!rules.is_empty()).then(|| "rules.json".to_owned()),
            fixed_danmaku: (!fixed_danmaku.is_empty()).then(|| "fixed_danmaku.jsonl".to_owned()),
            voice: (!voice_lines.is_empty()).then(|| "voice.jsonl".to_owned()),
            pools: None,
        },
    };

    let pack = ContentPack {
        root_dir: Some(opts.out_dir.clone()),
        manifest,
        rules,
        fixed_danmaku,
        voice_lines,
        named_pools: Default::default(),
    };
    pack.save_dir(&opts.out_dir)
        .map_err(|e| format!("failed to save content pack: {e}"))?;

    // Preserve optional W4 `weight` and `merged_count` alongside standard FixedDanmakuEntry fields
    // so downstream heat-ranked scheduling can use them without modifying `dmc-core`.
    let has_heat_meta = fixed_heat_meta
        .iter()
        .any(|(w, mc)| w.is_some() || mc.is_some());
    if has_heat_meta {
        if let Some(rel) = &pack.manifest.tracks.fixed_danmaku {
            let p = opts
                .out_dir
                .join(validate_relative_path(rel).map_err(|e| e.to_string())?);
            let mut buf = String::new();
            for (entry, &(weight, merged_count)) in
                pack.fixed_danmaku.iter().zip(fixed_heat_meta.iter())
            {
                let row = EnrichedFixedEntry {
                    story_id: &entry.story_id,
                    line_index: entry.line_index,
                    offset_secs: entry.offset_secs,
                    text: &entry.text,
                    mode: entry.mode,
                    color: entry.color,
                    font_size: entry.font_size,
                    source: &entry.source,
                    weight,
                    merged_count,
                };
                let line = serde_json::to_string(&row)
                    .map_err(|e| format!("failed to serialize enriched fixed danmaku: {e}"))?;
                buf.push_str(&line);
                buf.push('\n');
            }
            fs::write(&p, buf).map_err(|e| format!("failed to write '{}': {e}", p.display()))?;
        }
    }

    // Roundtrip verification using dmc-core's strict loader & asset validator.
    let reloaded = ContentPack::load_dir(&opts.out_dir)
        .map_err(|e| format!("roundtrip ContentPack::load_dir failed: {e}"))?;
    reloaded
        .validate_assets()
        .map_err(|e| format!("ContentPack::validate_assets failed: {e}"))?;

    Ok(ImportFixedSummary {
        out_dir: opts.out_dir.clone(),
        fixed_danmaku_count: reloaded.fixed_danmaku.len(),
        skipped_empty_count,
        unique_stories: story_set.into_iter().collect(),
        unique_danmaku_anchors: anchor_set.len(),
        per_source_counts,
        per_mode_counts,
        voice_line_count: reloaded.voice_lines.len(),
        copied_voice_assets,
        rules_count: reloaded.rules.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dmc_audio::write_mono_wav_i16;
    use dmc_core::{Event, EventSource, TriggerEngine};

    #[test]
    fn imports_w4_fixed_danmaku_and_voice_into_valid_dmc_core_pack() {
        let dir = tempfile::tempdir().expect("tempdir");
        let w4_jsonl = dir.path().join("w4.fixed_danmaku.jsonl");
        fs::write(
            &w4_jsonl,
            concat!(
                r#"{"story_id":"level_st_14-01","line_index":38,"offset_ms":974,"text":"竖耳朵了哈哈哈","mode":1,"color":16777215,"fontsize":25,"source_id":"BV1eT421X7Nc#p1","source_progress_ms":10000,"source_dm_id":"1","mid_hash":"a","weight":5,"merged_count":1}"#,
                "\n",
                r#"{"story_id":"level_st_14-01","line_index":38,"offset_ms":1236,"text":"名场面打卡","mode":5,"color":16766720,"fontsize":25,"source_id":"BV1Zp421S739#p1","source_progress_ms":20000,"source_dm_id":"2","mid_hash":"b","weight":5,"merged_count":2}"#,
                "\n",
                r#"{"story_id":"level_st_14-01","line_index":39,"offset_ms":250,"text":"底部字幕吐槽","mode":4,"color":65535,"fontsize":18,"source_id":"BV1Zp421S739#p1","source_progress_ms":22000,"source_dm_id":"3","mid_hash":"c","weight":3,"merged_count":1}"#,
                "\n",
            ),
        )
        .unwrap();

        let voice_src = dir.path().join("voice_staging");
        let wav_path = voice_src.join("assets/voice/line_0038.wav");
        write_mono_wav_i16(&wav_path, 16000, &[0i16; 1600]).unwrap();
        let voice_jsonl = voice_src.join("voice.jsonl");
        fs::write(
            &voice_jsonl,
            r#"{"story_id":"level_st_14-01","line_index":38,"offset_ms":120,"asset":"assets/voice/line_0038.wav","speaker":"阿米娅","text":"博士，我们到了。"}"#,
        )
        .unwrap();

        let out_pack = dir.path().join("out-pack");
        let summary = import_fixed_pack(&ImportFixedOptions {
            input_jsonl: w4_jsonl,
            out_dir: out_pack.clone(),
            id: "arknights-main14-14-1".to_owned(),
            name: "明日方舟 14-1 测试包".to_owned(),
            version: "0.1.0".to_owned(),
            game: "arknights".to_owned(),
            description: "unit test".to_owned(),
            authors: vec!["test".to_owned()],
            license: "MIT".to_owned(),
            sources: vec![],
            voice_jsonl: Some(voice_jsonl),
            voice_assets_dir: Some(voice_src),
            rules_json: None,
            font_size_scale: 1.0,
            max_offset_secs: None,
        })
        .expect("import should succeed");

        assert_eq!(summary.fixed_danmaku_count, 3);
        assert_eq!(summary.unique_danmaku_anchors, 2);
        assert_eq!(summary.voice_line_count, 1);
        assert_eq!(summary.copied_voice_assets, 1);

        let pack = ContentPack::load_dir(&out_pack).unwrap();
        pack.validate_assets().unwrap();
        let mut meta_index = crate::pack_meta::FixedMetaIndex::load_from_pack(&pack);
        assert!(meta_index.has_explicit_meta());
        let m1 = meta_index.take_for_rule("fixed:level_st_14-01:38", "名场面打卡");
        assert_eq!(m1.weight, 5);
        assert_eq!(m1.merged_count, 2);
        let m2 = meta_index.take_for_rule("fixed:level_st_14-01:39", "底部字幕吐槽");
        assert_eq!(m2.weight, 3);
        assert_eq!(m2.merged_count, 1);
        assert_eq!(pack.fixed_danmaku[0].mode, DanmakuMode::Scroll);
        assert_eq!(pack.fixed_danmaku[0].color, RgbaColor::WHITE);
        assert!((pack.fixed_danmaku[0].offset_secs - 0.974).abs() < 1e-6);
        assert_eq!(pack.fixed_danmaku[1].mode, DanmakuMode::Top);
        assert_eq!(pack.fixed_danmaku[1].color, RgbaColor::GOLD);
        assert_eq!(pack.fixed_danmaku[2].mode, DanmakuMode::Bottom);
        assert_eq!(pack.fixed_danmaku[2].color, RgbaColor::rgb(0, 255, 255));

        // Verify TriggerEngine fires both fixed danmaku and voice line on story_line event
        let mut engine = TriggerEngine::new();
        engine.load_pack(&pack);
        let ev = Event::new(EventSource::VideoIpc, "arknights", "story_line", 10.0)
            .with_field("story_id", "level_st_14-01")
            .with_field("line_index", 38i64);
        let actions = engine.process(&ev);
        assert_eq!(actions.len(), 3); // 2 danmaku + 1 voice
    }
}
