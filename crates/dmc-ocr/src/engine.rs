use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, anyhow, bail};
use ort::environment::Environment;
use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;
use ort::value::TensorRef;
use serde::{Deserialize, Serialize};

use crate::ctc::CharDict;
use crate::det::extract_db_boxes;
use crate::preprocess::{crop_rgb, preprocess_det_rgb, preprocess_rec_rgb};

#[derive(Debug, Clone)]
pub struct OcrConfig {
    pub rec_model_path: PathBuf,
    pub det_model_path: Option<PathBuf>,
    pub dict_path: Option<PathBuf>,
    pub intra_threads: usize,
    pub use_directml: bool,
    pub rec_height: usize,
    pub rec_max_width: usize,
    pub det_limit_side_len: usize,
    pub det_thresh: f32,
    pub det_box_thresh: f32,
    pub det_unclip_ratio: f32,
    pub min_confidence: f32,
}

impl OcrConfig {
    /// Discovers PP-OCRv5/v4/v6 ONNX models inside `model_dir`.
    pub fn from_model_dir(model_dir: &Path, enable_det: bool, intra_threads: usize) -> Result<Self> {
        let rec_candidates = [
            "ch_PP-OCRv5_rec_mobile.onnx",
            "rec.onnx",
            "ch_PP-OCRv4_rec_infer.onnx",
        ];
        let rec_model_path = rec_candidates
            .iter()
            .map(|n| model_dir.join(n))
            .find(|p| p.is_file())
            .ok_or_else(|| {
                anyhow!(
                    "no PP-OCR recognition ONNX model found in {} (run scripts/download-ocr-models.ps1)",
                    model_dir.display()
                )
            })?;

        let det_model_path = if enable_det {
            let det_candidates = [
                "ch_PP-OCRv5_det_mobile.onnx",
                "det.onnx",
                "ch_PP-OCRv4_det_infer.onnx",
            ];
            let found = det_candidates
                .iter()
                .map(|n| model_dir.join(n))
                .find(|p| p.is_file());
            if found.is_none() {
                bail!(
                    "detection requested, but no det ONNX model found in {}",
                    model_dir.display()
                );
            }
            found
        } else {
            None
        };

        let dict_candidates = ["ppocrv5_dict.txt", "keys.txt", "dict.txt", "ppocr_keys_v1.txt"];
        let dict_path = dict_candidates
            .iter()
            .map(|n| model_dir.join(n))
            .find(|p| p.is_file());

        Ok(Self {
            rec_model_path,
            det_model_path,
            dict_path,
            intra_threads: intra_threads.max(1),
            use_directml: false,
            rec_height: 48,
            rec_max_width: 1280,
            det_limit_side_len: 960,
            det_thresh: 0.3,
            det_box_thresh: 0.55,
            det_unclip_ratio: 1.5,
            min_confidence: 0.25,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrLine {
    pub text: String,
    pub confidence: f32,
    /// `[x, y, width, height]` inside the input ROI crop.
    pub box_px: [u32; 4],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrResult {
    /// `"rec_only"` | `"det_rec"`
    pub mode: String,
    pub lines: Vec<OcrLine>,
    pub combined_text: String,
    pub det_ms: f64,
    pub rec_ms: f64,
    pub total_ms: f64,
}

/// PP-OCR ONNX engine powered by `ort`.
/// Supports fast recognition-only inference on fixed ROIs and optional DBNet text detection.
pub struct OcrEngine {
    _env: Environment,
    rec_session: Session,
    det_session: Option<Session>,
    dict: CharDict,
    cfg: OcrConfig,
}

impl OcrEngine {
    pub fn new(cfg: OcrConfig) -> Result<Self> {
        let env = ort::init()
            .with_name("dmc-ocr")
            .build()
            .map_err(|e| anyhow!("failed to initialize ONNX Runtime environment: {e}"))?;

        let rec_session = build_session(&env, &cfg.rec_model_path, cfg.intra_threads, cfg.use_directml)
            .with_context(|| format!("failed to load rec model {}", cfg.rec_model_path.display()))?;

        let det_session = match &cfg.det_model_path {
            Some(path) => Some(
                build_session(&env, path, cfg.intra_threads, cfg.use_directml)
                    .with_context(|| format!("failed to load det model {}", path.display()))?,
            ),
            None => None,
        };

        let dict = if let Some(path) = &cfg.dict_path {
            CharDict::from_file(path)?
        } else if let Ok(meta) = rec_session.metadata() {
            if let Some(embedded) = meta.custom("character") {
                CharDict::parse(&embedded)
            } else {
                bail!("no dictionary file found and rec ONNX model has no `character` metadata");
            }
        } else {
            bail!("no dictionary file found and failed to read rec ONNX metadata");
        };

        if dict.is_empty() {
            bail!("loaded OCR character dictionary is empty");
        }

        Ok(Self {
            _env: env,
            rec_session,
            det_session,
            dict,
            cfg,
        })
    }

    pub fn has_detector(&self) -> bool {
        self.det_session.is_some()
    }

    pub fn dict_size(&self) -> usize {
        self.dict.len()
    }

    /// Runs recognition-only on a single cropped ROI (fastest path for fixed UI/dialogue bars).
    pub fn recognize_crop_rgb(&mut self, rgb: &[u8], width: u32, height: u32) -> Result<OcrResult> {
        let t0 = Instant::now();
        let (text, confidence) = self.run_rec_single(rgb, width, height)?;
        let rec_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let mut lines = Vec::new();
        if !text.trim().is_empty() && confidence >= self.cfg.min_confidence {
            lines.push(OcrLine {
                text: text.clone(),
                confidence,
                box_px: [0, 0, width, height],
            });
        }
        let combined_text = lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");

        Ok(OcrResult {
            mode: "rec_only".to_string(),
            lines,
            combined_text,
            det_ms: 0.0,
            rec_ms,
            total_ms: rec_ms,
        })
    }

    /// Runs DBNet detection followed by PP-OCR recognition on every detected line inside the ROI.
    pub fn detect_and_recognize_rgb(
        &mut self,
        rgb: &[u8],
        width: u32,
        height: u32,
    ) -> Result<OcrResult> {
        let total_t0 = Instant::now();
        let det_t0 = Instant::now();
        let boxes = {
            let det_session = self
                .det_session
                .as_mut()
                .ok_or_else(|| anyhow!("det model not loaded; construct OcrEngine with det enabled"))?;
            let (input, _dw, _dh) =
                preprocess_det_rgb(rgb, width, height, self.cfg.det_limit_side_len)
                    .ok_or_else(|| anyhow!("invalid RGB buffer for det ({width}x{height})"))?;
            let tensor = TensorRef::from_array_view(&input)
                .map_err(|e| anyhow!("det tensor error: {e}"))?;
            let outputs = det_session
                .run(ort::inputs![tensor])
                .map_err(|e| anyhow!("det inference failed: {e}"))?;
            let prob = outputs[0]
                .try_extract_array::<f32>()
                .map_err(|e| anyhow!("det output extraction failed: {e}"))?;
            extract_db_boxes(
                &prob,
                width,
                height,
                self.cfg.det_thresh,
                self.cfg.det_box_thresh,
                self.cfg.det_unclip_ratio,
                4,
            )
        };
        let det_ms = det_t0.elapsed().as_secs_f64() * 1000.0;

        let rec_t0 = Instant::now();
        let mut lines = Vec::with_capacity(boxes.len());
        for b in boxes {
            let Some(crop) = crop_rgb(rgb, width, height, b.x, b.y, b.width, b.height) else {
                continue;
            };
            let (text, confidence) = self.run_rec_single(&crop, b.width, b.height)?;
            if !text.trim().is_empty() && confidence >= self.cfg.min_confidence {
                lines.push(OcrLine {
                    text,
                    confidence,
                    box_px: [b.x, b.y, b.width, b.height],
                });
            }
        }
        let rec_ms = rec_t0.elapsed().as_secs_f64() * 1000.0;
        let total_ms = total_t0.elapsed().as_secs_f64() * 1000.0;
        let combined_text = lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");

        Ok(OcrResult {
            mode: "det_rec".to_string(),
            lines,
            combined_text,
            det_ms,
            rec_ms,
            total_ms,
        })
    }

    pub fn run_rgb(
        &mut self,
        rgb: &[u8],
        width: u32,
        height: u32,
        use_det: bool,
    ) -> Result<OcrResult> {
        if use_det {
            self.detect_and_recognize_rgb(rgb, width, height)
        } else {
            self.recognize_crop_rgb(rgb, width, height)
        }
    }

    fn run_rec_single(&mut self, rgb: &[u8], width: u32, height: u32) -> Result<(String, f32)> {
        let input = preprocess_rec_rgb(rgb, width, height, self.cfg.rec_height, self.cfg.rec_max_width)
            .ok_or_else(|| anyhow!("invalid RGB buffer for rec ({width}x{height})"))?;
        let tensor =
            TensorRef::from_array_view(&input).map_err(|e| anyhow!("rec tensor error: {e}"))?;
        let outputs = self
            .rec_session
            .run(ort::inputs![tensor])
            .map_err(|e| anyhow!("rec inference failed: {e}"))?;
        let arr = outputs[0]
            .try_extract_array::<f32>()
            .map_err(|e| anyhow!("rec output extraction failed: {e}"))?;
        Ok(self.dict.decode_ctc(&arr))
    }
}

fn build_session(
    env: &Environment,
    model_path: &Path,
    intra_threads: usize,
    use_directml: bool,
) -> Result<Session> {
    let mut builder = Session::builder(env)
        .map_err(|e| anyhow!("Session::builder failed: {e}"))?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| anyhow!("with_optimization_level failed: {e}"))?
        .with_intra_threads(intra_threads)
        .map_err(|e| anyhow!("with_intra_threads failed: {e}"))?;

    if use_directml {
        #[cfg(feature = "directml")]
        {
            // DirectML requires sequential execution to avoid GPU command-list races (W1 finding).
            builder = builder
                .with_parallel_execution(false)
                .map_err(|e| anyhow!("with_parallel_execution(false) failed: {e}"))?
                .with_execution_providers([ort::ep::DirectML::default().build()])
                .map_err(|e| anyhow!("DirectML EP registration failed: {e}"))?;
        }
        #[cfg(not(feature = "directml"))]
        {
            let _ = &mut builder;
        }
    }

    builder
        .commit_from_file(model_path)
        .map_err(|e| anyhow!("commit_from_file failed: {e}"))
}
