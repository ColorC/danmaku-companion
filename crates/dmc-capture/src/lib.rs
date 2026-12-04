pub mod capture;
pub mod diff;
pub mod roi;
pub mod window_finder;

pub use capture::{
    CaptureConfig, CaptureStats, CaptureStatsSnapshot, CapturedRoiFrame, WgcCaptureSession,
};
pub use diff::{DiffConfig, DiffOutcome, FrameDiffer};
pub use roi::{NamedRoi, PixelRect, RoiError, RoiRect};
pub use window_finder::{WindowInfo, WindowSelector, find_window, list_capturable_windows};
