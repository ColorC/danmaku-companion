//! Game ROI preset configuration loader (built-in `config/game_presets.json` + optional user file).

use std::collections::BTreeMap;
use std::path::Path;

use dmc_capture::{NamedRoi, RoiRect};
use serde::{Deserialize, Serialize};

pub const DEFAULT_PRESETS_JSON: &str = include_str!("../../../../config/game_presets.json");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoiRole {
    /// Dialogue/story box fed to `StreamingAligner` (and also emitted as `ocr_hit`).
    Story,
    /// HUD/banner ROI fed to `OcrEngine` -> `ocr_hit` + `HudStateTracker` (`ocr_hud`).
    Ocr,
    /// Frame-diff-only ROI (never calls OCR; emits `roi_change` directly).
    DiffOnly,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PresetRoi {
    pub name: String,
    pub role: RoiRole,
    pub rect: RoiRect,
    #[serde(default = "default_true")]
    pub detect: bool,
    #[serde(default)]
    pub speaker_max_x: f32,
    #[serde(default)]
    pub speaker_max_rel_y: f32,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GamePreset {
    pub game: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub default_processes: Vec<String>,
    #[serde(default)]
    pub default_titles: Vec<String>,
    #[serde(default = "default_interval_ms")]
    pub interval_ms: u64,
    #[serde(default = "default_diff_threshold")]
    pub diff_threshold: f32,
    #[serde(default = "default_mad_threshold")]
    pub mad_threshold: f32,
    #[serde(default = "default_pixel_delta")]
    pub pixel_delta: u8,
    /// Optional inner content sub-rect `[x, y, w, h]` in normalized `[0,1]` coords per process
    /// (e.g. strip MuMu emulator title bar `[0.0, 0.06, 1.0, 0.94]`).
    #[serde(default)]
    pub content_rect_by_process: BTreeMap<String, [f32; 4]>,
    #[serde(default)]
    pub rois: Vec<PresetRoi>,
}

fn default_interval_ms() -> u64 {
    300
}
fn default_diff_threshold() -> f32 {
    0.01
}
fn default_mad_threshold() -> f32 {
    2.2
}
fn default_pixel_delta() -> u8 {
    14
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GamePresetTable {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub presets: BTreeMap<String, GamePreset>,
}

fn default_schema_version() -> u32 {
    1
}

impl GamePresetTable {
    pub fn load_builtin() -> Result<Self, String> {
        serde_json::from_str(DEFAULT_PRESETS_JSON)
            .map_err(|e| format!("failed to parse built-in game_presets.json: {e}"))
    }

    pub fn load_with_override(path: Option<&Path>) -> Result<Self, String> {
        let mut table = Self::load_builtin()?;
        if let Some(p) = path {
            let text = std::fs::read_to_string(p)
                .map_err(|e| format!("failed to read presets file '{}': {e}", p.display()))?;
            let custom: Self = serde_json::from_str(&text)
                .map_err(|e| format!("failed to parse presets file '{}': {e}", p.display()))?;
            for (k, v) in custom.presets {
                table.presets.insert(k, v);
            }
        }
        Ok(table)
    }

    pub fn get(&self, name: &str) -> Option<&GamePreset> {
        self.presets.get(name)
    }

    pub fn available_names(&self) -> Vec<String> {
        self.presets.keys().cloned().collect()
    }
}

impl GamePreset {
    /// Look up normalized content inset `[x, y, w, h]` for a given process name (case-insensitive).
    pub fn content_rect_for_process(&self, process_name: &str) -> [f32; 4] {
        let lc = process_name.to_lowercase();
        for (k, &rect) in &self.content_rect_by_process {
            if k.to_lowercase() == lc {
                return rect;
            }
        }
        [0.0, 0.0, 1.0, 1.0]
    }

    /// Resolve preset ROIs into `dmc_capture::NamedRoi` applying process content inset mapping.
    pub fn build_capture_rois(&self, process_name: &str) -> Vec<NamedRoi> {
        let [cx, cy, cw, ch] = self.content_rect_for_process(process_name);
        self.rois
            .iter()
            .map(|r| {
                let mapped = match r.rect {
                    RoiRect::Normalized {
                        x,
                        y,
                        width,
                        height,
                    } => RoiRect::Normalized {
                        x: (cx + x * cw).clamp(0.0, 1.0),
                        y: (cy + y * ch).clamp(0.0, 1.0),
                        width: (width * cw).clamp(0.001, 1.0),
                        height: (height * ch).clamp(0.001, 1.0),
                    },
                    px @ RoiRect::Pixels { .. } => px,
                };
                NamedRoi {
                    name: r.name.clone(),
                    rect: mapped,
                }
            })
            .collect()
    }

    pub fn any_ocr_detect(&self) -> bool {
        self.rois
            .iter()
            .any(|r| r.role != RoiRole::DiffOnly && r.detect)
    }

    pub fn any_ocr_roi(&self) -> bool {
        self.rois.iter().any(|r| r.role != RoiRole::DiffOnly)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_presets_parse_and_map_mumu_content_inset() {
        let table = GamePresetTable::load_builtin().expect("builtin presets");
        let story = table.get("arknights-story").expect("arknights-story");
        assert_eq!(story.game, "arknights");
        assert_eq!(story.rois.len(), 1);
        assert_eq!(story.rois[0].role, RoiRole::Story);

        let mumu_rois = story.build_capture_rois("MuMuNxDevice.exe");
        match mumu_rois[0].rect {
            RoiRect::Normalized { y, height, .. } => {
                assert!((y - (0.06 + 0.78 * 0.94)).abs() < 1e-4);
                assert!((height - (0.215 * 0.94)).abs() < 1e-4);
            }
            _ => panic!("expected normalized roi"),
        }

        let battle = table.get("arknights-battle").expect("arknights-battle");
        assert!(battle.rois.iter().any(|r| r.role == RoiRole::DiffOnly && r.name == "battlefield"));
        let maa = table.get("endfield-maa").expect("endfield-maa");
        assert!(maa.rois.is_empty());
        assert!(!maa.any_ocr_roi());
    }
}
