use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

use clap::{Parser, Subcommand, ValueEnum};
use serde::de::DeserializeOwned;
use serde::Serialize;

use dmc_align::{
    align_ocr_to_story, map_video_danmaku, merge_danmaku_tracks, AlignConfig, AlignedAnchor,
    BiliDanmaku, FixedDanmakuRecord, MapConfig, MergeConfig, OcrFrame, PauseTailPolicy, StoryIndex,
    StoryLine,
};

#[derive(Parser)]
#[command(name = "dmc-align", about = "剧情视频 OCR 台词锚点对齐与多视频固定弹幕轨构建器")]
struct Cli {
    #[command(subcommand)]
    cmd: Command,
}

#[derive(Clone, Copy, ValueEnum)]
enum PausePolicyArg {
    Drop,
    Clamp,
}

#[derive(Subcommand)]
enum Command {
    /// 将视频 OCR 序列对齐到剧情台词库，输出视频时间 -> (story_id, line_index) 锚点
    Align {
        #[arg(long)]
        story: PathBuf,
        #[arg(long)]
        ocr: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        span_debug: Option<PathBuf>,
        #[arg(long)]
        stats: Option<PathBuf>,
        #[arg(long, default_value_t = 0.35)]
        min_frame_conf: f64,
        #[arg(long, default_value_t = 0.45)]
        null_threshold: f64,
        #[arg(long, default_value_t = 0.85)]
        split_penalty: f64,
        #[arg(long, default_value_t = 0.95)]
        rewind_penalty: f64,
        #[arg(long)]
        allow_non_box: bool,
    },
    /// 将单个视频的原始弹幕换算成「台词锚点 + 相对偏移」固定弹幕轨
    Map {
        #[arg(long)]
        anchors: PathBuf,
        #[arg(long)]
        danmaku: PathBuf,
        #[arg(long)]
        source_id: String,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        stats: Option<PathBuf>,
        #[arg(long, default_value_t = 6000)]
        post_anchor_tail_ms: u64,
        #[arg(long, default_value_t = 15000)]
        max_anchor_offset_ms: u64,
        #[arg(long, value_enum, default_value_t = PausePolicyArg::Drop)]
        pause_policy: PausePolicyArg,
        #[arg(long)]
        first_visit_only: bool,
    },
    /// 将多个视频换算后的固定弹幕轨按剧情顺序合并去重
    Merge {
        #[arg(long)]
        story: PathBuf,
        #[arg(long, required = true, num_args = 1..)]
        inputs: Vec<PathBuf>,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        stats: Option<PathBuf>,
        #[arg(long, default_value_t = 2000)]
        dedup_window_ms: u64,
        #[arg(long, default_value_t = 1)]
        max_same_text_in_window: usize,
        #[arg(long)]
        dedup_within_same_source: bool,
    },
}

fn read_jsonl<T: DeserializeOwned>(path: &Path) -> Result<Vec<T>, String> {
    let f = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let reader = BufReader::new(f);
    let mut items = Vec::new();
    for (idx, line) in reader.lines().enumerate() {
        let line = line.map_err(|e| format!("read {}:{}: {e}", path.display(), idx + 1))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let val: T = serde_json::from_str(trimmed)
            .map_err(|e| format!("parse {}:{}: {e}", path.display(), idx + 1))?;
        items.push(val);
    }
    Ok(items)
}

fn write_jsonl<T: Serialize>(path: &Path, items: &[T]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        }
    }
    let f = File::create(path).map_err(|e| format!("create {}: {e}", path.display()))?;
    let mut w = BufWriter::new(f);
    for item in items {
        serde_json::to_writer(&mut w, item).map_err(|e| format!("serialize: {e}"))?;
        w.write_all(b"\n").map_err(|e| format!("write: {e}"))?;
    }
    w.flush().map_err(|e| format!("flush: {e}"))?;
    Ok(())
}

fn write_json<T: Serialize>(path: &Path, val: &T) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        }
    }
    let text = serde_json::to_string_pretty(val).map_err(|e| format!("serialize: {e}"))?;
    std::fs::write(path, text).map_err(|e| format!("write {}: {e}", path.display()))?;
    Ok(())
}

fn run() -> Result<(), String> {
    let cli = Cli::parse();
    match cli.cmd {
        Command::Align {
            story,
            ocr,
            output,
            span_debug,
            stats,
            min_frame_conf,
            null_threshold,
            split_penalty,
            rewind_penalty,
            allow_non_box,
        } => {
            let story_lines: Vec<StoryLine> = read_jsonl(&story)?;
            let ocr_frames: Vec<OcrFrame> = read_jsonl(&ocr)?;
            let index = StoryIndex::build(story_lines);
            let mut cfg = AlignConfig::default();
            cfg.min_frame_conf = min_frame_conf;
            cfg.null_threshold = null_threshold;
            cfg.split_penalty = split_penalty;
            cfg.rewind_penalty = rewind_penalty;
            cfg.prefer_box_lines = !allow_non_box;

            let out = align_ocr_to_story(&index, &ocr_frames, &cfg);
            write_jsonl(&output, &out.anchors)?;
            if let Some(dbg_path) = span_debug {
                write_jsonl(&dbg_path, &out.span_alignments)?;
            }
            if let Some(st_path) = stats {
                write_json(&st_path, &out.stats)?;
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&out.stats).unwrap_or_default()
            );
        }
        Command::Map {
            anchors,
            danmaku,
            source_id,
            output,
            stats,
            post_anchor_tail_ms,
            max_anchor_offset_ms,
            pause_policy,
            first_visit_only,
        } => {
            let anchors_vec: Vec<AlignedAnchor> = read_jsonl(&anchors)?;
            let dm_vec: Vec<BiliDanmaku> = read_jsonl(&danmaku)?;
            let mut cfg = MapConfig::default();
            cfg.post_anchor_tail_ms = post_anchor_tail_ms;
            cfg.max_anchor_offset_ms = max_anchor_offset_ms;
            cfg.pause_policy = match pause_policy {
                PausePolicyArg::Drop => PauseTailPolicy::Drop,
                PausePolicyArg::Clamp => PauseTailPolicy::Clamp,
            };
            cfg.first_visit_only = first_visit_only;

            let (mapped, st) = map_video_danmaku(&anchors_vec, &dm_vec, &source_id, &cfg);
            write_jsonl(&output, &mapped)?;
            if let Some(st_path) = stats {
                write_json(&st_path, &st)?;
            }
            println!("{}", serde_json::to_string_pretty(&st).unwrap_or_default());
        }
        Command::Merge {
            story,
            inputs,
            output,
            stats,
            dedup_window_ms,
            max_same_text_in_window,
            dedup_within_same_source,
        } => {
            let story_lines: Vec<StoryLine> = read_jsonl(&story)?;
            let index = StoryIndex::build(story_lines);
            let mut tracks: Vec<Vec<FixedDanmakuRecord>> = Vec::with_capacity(inputs.len());
            for p in &inputs {
                tracks.push(read_jsonl(p)?);
            }
            let cfg = MergeConfig {
                dedup_window_ms,
                max_same_text_in_window,
                dedup_within_same_source,
            };
            let (merged, st) = merge_danmaku_tracks(&index, &tracks, &cfg);
            write_jsonl(&output, &merged)?;
            if let Some(st_path) = stats {
                write_json(&st_path, &st)?;
            }
            println!("{}", serde_json::to_string_pretty(&st).unwrap_or_default());
        }
    }
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
