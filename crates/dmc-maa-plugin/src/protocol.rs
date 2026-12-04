use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const DEFAULT_PIPE_NAME: &str = r"\\.\pipe\dmc-maa-events";
pub const DEFAULT_SHM_NAME: &str = r"Local\dmc-maa-frames";

pub const ENV_PIPE_NAME: &str = "DMC_MAA_PIPE";
pub const ENV_SHM_NAME: &str = "DMC_MAA_SHM";
pub const ENV_FRAME_ROI: &str = "DMC_MAA_FRAME_ROI";
pub const ENV_PLUGIN_LOG: &str = "DMC_MAA_PLUGIN_LOG";

/// Optional rectangular crop inside the controller cached image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameRoi {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl FrameRoi {
    /// Parse `"x,y,w,h"` (pixel coordinates).
    pub fn parse_pixels(spec: &str) -> Option<Self> {
        let parts: Vec<&str> = spec.split(',').map(str::trim).collect();
        if parts.len() != 4 {
            return None;
        }
        let x = parts[0].parse::<u32>().ok()?;
        let y = parts[1].parse::<u32>().ok()?;
        let width = parts[2].parse::<u32>().ok()?;
        let height = parts[3].parse::<u32>().ok()?;
        if width == 0 || height == 0 {
            return None;
        }
        Some(Self { x, y, width, height })
    }

    /// Clamp ROI safely to source dimensions `(src_w, src_h)`.
    pub fn clamp(self, src_w: u32, src_h: u32) -> Option<Self> {
        if src_w == 0 || src_h == 0 || self.x >= src_w || self.y >= src_h {
            return None;
        }
        let width = self.width.min(src_w - self.x);
        let height = self.height.min(src_h - self.y);
        if width == 0 || height == 0 {
            return None;
        }
        Some(Self {
            x: self.x,
            y: self.y,
            width,
            height,
        })
    }
}

/// Detail retrieved in-process via `MaaTaskerGetRecognitionDetail`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MaaRecognitionDetail {
    pub reco_id: i64,
    pub node_name: String,
    pub algorithm: String,
    pub hit: bool,
    pub rect: [i32; 4],
    pub detail: Value,
}

/// Detail retrieved in-process via `MaaTaskerGetActionDetail`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MaaActionDetail {
    pub action_id: i64,
    pub node_name: String,
    pub action: String,
    pub success: bool,
    pub rect: [i32; 4],
    pub detail: Value,
}

/// Reference to a cached controller frame stored in lock-free shared memory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MaaFrameRef {
    pub shm_name: String,
    pub seq: u64,
    pub slot: u32,
    pub width: u32,
    pub height: u32,
    pub channels: u32,
    pub cv_type: i32,
    pub byte_len: u32,
    pub roi_x: u32,
    pub roi_y: u32,
    pub src_width: u32,
    pub src_height: u32,
    pub fingerprint: u64,
    /// True when the cached frame matched the previous fingerprint and no new shm memcpy was performed.
    pub reused: bool,
}

/// Raw signal event emitted by `dmc_maa_plugin.dll` over Named Pipe (JSONL).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MaaPluginEvent {
    pub seq: u64,
    pub timestamp_ms: u64,
    pub pid: u32,
    /// `"resource"` | `"controller"` | `"tasker"` | `"context"` | `"plugin"`
    pub scope: String,
    pub message: String,
    pub details: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recognition: Option<MaaRecognitionDetail>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<MaaActionDetail>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame: Option<MaaFrameRef>,
    /// Microseconds spent inside the host callback before returning control to MaaFramework.
    pub callback_us: u64,
    /// Cumulative number of events dropped because the consumer was disconnected or slow.
    pub dropped_total: u64,
}

pub fn now_unix_ms() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
