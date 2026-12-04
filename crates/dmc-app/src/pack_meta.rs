//! Lightweight side-channel loader for optional W4/Bilibili heat metadata (`weight`,
//! `merged_count`) stored in a pack's `fixed_danmaku.jsonl` without altering `dmc-core` types.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::Path;

use dmc_core::ContentPack;
use serde::Deserialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FixedHeatMeta {
    pub weight: u32,
    pub merged_count: u32,
}

impl Default for FixedHeatMeta {
    fn default() -> Self {
        Self {
            weight: 5,
            merged_count: 1,
        }
    }
}

#[derive(Debug, Deserialize)]
struct RawMetaRecord {
    story_id: String,
    line_index: u32,
    text: String,
    #[serde(default)]
    weight: Option<u32>,
    #[serde(default)]
    merged_count: Option<u32>,
}

/// Lookup table mapping `(story_id, line_index, text)` to W4/Bilibili heat metadata.
#[derive(Debug, Default)]
pub struct FixedMetaIndex {
    entries: HashMap<(String, u32, String), VecDeque<FixedHeatMeta>>,
    has_explicit_meta: bool,
}

impl FixedMetaIndex {
    /// Load optional `weight` / `merged_count` fields from the pack's `fixed_danmaku.jsonl`
    /// if present. Missing files or missing fields degrade gracefully to defaults.
    pub fn load_from_pack(pack: &ContentPack) -> Self {
        let mut idx = Self::default();
        idx.merge_from_pack(pack);
        idx
    }

    pub fn merge_from_pack(&mut self, pack: &ContentPack) {
        let (Some(root), Some(rel)) = (&pack.root_dir, &pack.manifest.tracks.fixed_danmaku) else {
            return;
        };
        let path = root.join(rel);
        let Ok(content) = fs::read_to_string(&path) else {
            return;
        };
        for raw in content.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
                continue;
            }
            let Ok(rec) = serde_json::from_str::<RawMetaRecord>(line) else {
                continue;
            };
            if rec.weight.is_some() || rec.merged_count.is_some() {
                self.has_explicit_meta = true;
            }
            let meta = FixedHeatMeta {
                weight: rec.weight.filter(|&w| w > 0).unwrap_or(5),
                merged_count: rec.merged_count.filter(|&c| c > 0).unwrap_or(1),
            };
            self.entries
                .entry((rec.story_id, rec.line_index, rec.text))
                .or_default()
                .push_back(meta);
        }
    }

    pub fn load_from_jsonl(path: &Path) -> Self {
        let Ok(content) = fs::read_to_string(path) else {
            return Self::default();
        };
        let mut index = Self::default();
        for raw in content.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
                continue;
            }
            let Ok(rec) = serde_json::from_str::<RawMetaRecord>(line) else {
                continue;
            };
            if rec.weight.is_some() || rec.merged_count.is_some() {
                index.has_explicit_meta = true;
            }
            let meta = FixedHeatMeta {
                weight: rec.weight.filter(|&w| w > 0).unwrap_or(5),
                merged_count: rec.merged_count.filter(|&c| c > 0).unwrap_or(1),
            };
            index
                .entries
                .entry((rec.story_id, rec.line_index, rec.text))
                .or_default()
                .push_back(meta);
        }
        index
    }

    pub fn has_explicit_meta(&self) -> bool {
        self.has_explicit_meta
    }

    /// Look up heat metadata for a scheduled action emitted by `TriggerEngine`
    /// (rule_id format: `"fixed:<story_id>:<line_index>"`).
    pub fn take_for_rule(&mut self, rule_id: &str, text: &str) -> FixedHeatMeta {
        let Some(rest) = rule_id.strip_prefix("fixed:") else {
            return FixedHeatMeta::default();
        };
        let Some((story_id, line_str)) = rest.rsplit_once(':') else {
            return FixedHeatMeta::default();
        };
        let Ok(line_index) = line_str.parse::<u32>() else {
            return FixedHeatMeta::default();
        };
        let key = (story_id.to_owned(), line_index, text.to_owned());
        if let Some(queue) = self.entries.get_mut(&key) {
            if queue.len() > 1 {
                return queue.pop_front().unwrap_or_default();
            }
            if let Some(&front) = queue.front() {
                return front;
            }
        }
        FixedHeatMeta::default()
    }
}
