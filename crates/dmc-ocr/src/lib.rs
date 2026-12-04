pub mod ctc;
pub mod det;
pub mod engine;
pub mod manifest;
pub mod preprocess;

pub use ctc::CharDict;
pub use det::DetectedBox;
pub use engine::{OcrConfig, OcrEngine, OcrLine, OcrResult};
pub use manifest::{DEFAULT_MANIFEST_JSON, ModelFileEntry, ModelManifest, sha256_hex};
pub use preprocess::{crop_rgb, preprocess_det_rgb, preprocess_rec_rgb};
