use serde::{Deserialize, Serialize};

/// Thresholds controlling when a cropped ROI frame is considered visually changed.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct DiffConfig {
    /// Per-pixel average RGB channel delta above which a pixel counts as changed (0..=255).
    pub pixel_delta_threshold: u8,
    /// Minimum fraction of sampled pixels that must differ to emit downstream (0.0..=1.0).
    pub changed_ratio_threshold: f32,
    /// Minimum mean absolute RGB delta across sampled pixels to emit downstream (0.0..=255.0).
    pub mad_threshold: f32,
    /// Pixel sampling stride during diff check (1 = every pixel, 2 = every 2nd pixel in x/y).
    pub sample_stride: u32,
}

impl Default for DiffConfig {
    fn default() -> Self {
        Self {
            pixel_delta_threshold: 12,
            changed_ratio_threshold: 0.005,
            mad_threshold: 1.8,
            sample_stride: 2,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct DiffOutcome {
    pub changed: bool,
    pub changed_ratio: f32,
    pub mad: f32,
}

/// Maintains the last emitted tightly-packed RGB ROI buffer and compares incoming BGRA frames
/// directly from GPU-mapped staging memory without allocating on unchanged frames.
#[derive(Debug, Default)]
pub struct FrameDiffer {
    prev_width: u32,
    prev_height: u32,
    prev_rgb: Vec<u8>,
}

impl FrameDiffer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn has_baseline(&self) -> bool {
        !self.prev_rgb.is_empty()
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.prev_width, self.prev_height)
    }

    /// Compares a BGRA8 buffer (with optional D3D11 `row_pitch` padding) against the previous
    /// emitted RGB frame. Returns `Some(rgb_bytes)` ONLY when the frame changed (or is first frame).
    /// When unchanged, performs ZERO heap allocations.
    pub fn compare_bgra_and_update(
        &mut self,
        bgra: &[u8],
        width: u32,
        height: u32,
        row_pitch: u32,
        cfg: &DiffConfig,
    ) -> (DiffOutcome, Option<Vec<u8>>) {
        let w = width as usize;
        let h = height as usize;
        let pitch = row_pitch as usize;
        if w == 0 || h == 0 || pitch < w * 4 || bgra.len() < pitch * (h - 1) + w * 4 {
            return (
                DiffOutcome {
                    changed: false,
                    changed_ratio: 0.0,
                    mad: 0.0,
                },
                None,
            );
        }

        let same_shape = self.prev_width == width
            && self.prev_height == height
            && self.prev_rgb.len() == w * h * 3;

        if same_shape {
            let stride = cfg.sample_stride.max(1) as usize;
            let px_thresh = (cfg.pixel_delta_threshold as u32) * 3;
            let mut total_samples: u64 = 0;
            let mut changed_samples: u64 = 0;
            let mut total_abs_diff: u64 = 0;

            let mut y = 0usize;
            while y < h {
                let src_row = &bgra[y * pitch..y * pitch + w * 4];
                let prev_row = &self.prev_rgb[y * w * 3..(y + 1) * w * 3];
                let mut x = 0usize;
                while x < w {
                    let s = x * 4;
                    let p = x * 3;
                    let dr = src_row[s + 2].abs_diff(prev_row[p]) as u32;
                    let dg = src_row[s + 1].abs_diff(prev_row[p + 1]) as u32;
                    let db = src_row[s].abs_diff(prev_row[p + 2]) as u32;
                    let sum = dr + dg + db;
                    total_abs_diff += sum as u64;
                    if sum >= px_thresh {
                        changed_samples += 1;
                    }
                    total_samples += 1;
                    x += stride;
                }
                y += stride;
            }

            let ratio = if total_samples > 0 {
                changed_samples as f32 / total_samples as f32
            } else {
                0.0
            };
            let mad = if total_samples > 0 {
                total_abs_diff as f32 / (total_samples as f32 * 3.0)
            } else {
                0.0
            };

            let changed =
                ratio >= cfg.changed_ratio_threshold || mad >= cfg.mad_threshold;
            if !changed {
                return (
                    DiffOutcome {
                        changed: false,
                        changed_ratio: ratio,
                        mad,
                    },
                    None,
                );
            }

            // Changed: update baseline RGB and return owned copy for downstream OCR.
            let rgb = bgra_to_rgb_tight(bgra, w, h, pitch);
            self.prev_rgb.copy_from_slice(&rgb);
            return (
                DiffOutcome {
                    changed: true,
                    changed_ratio: ratio,
                    mad,
                },
                Some(rgb),
            );
        }

        // First frame or resized ROI: always emit.
        let rgb = bgra_to_rgb_tight(bgra, w, h, pitch);
        self.prev_width = width;
        self.prev_height = height;
        self.prev_rgb = rgb.clone();
        (
            DiffOutcome {
                changed: true,
                changed_ratio: 1.0,
                mad: 255.0,
            },
            Some(rgb),
        )
    }
}

fn bgra_to_rgb_tight(bgra: &[u8], w: usize, h: usize, pitch: usize) -> Vec<u8> {
    let mut out = vec![0u8; w * h * 3];
    for y in 0..h {
        let src_row = &bgra[y * pitch..y * pitch + w * 4];
        let dst_row = &mut out[y * w * 3..(y + 1) * w * 3];
        for x in 0..w {
            let s = x * 4;
            let d = x * 3;
            dst_row[d] = src_row[s + 2];
            dst_row[d + 1] = src_row[s + 1];
            dst_row[d + 2] = src_row[s];
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_bgra(w: usize, h: usize, pitch: usize, r: u8, g: u8, b: u8) -> Vec<u8> {
        let mut buf = vec![0u8; h * pitch];
        for y in 0..h {
            for x in 0..w {
                let off = y * pitch + x * 4;
                buf[off] = b;
                buf[off + 1] = g;
                buf[off + 2] = r;
                buf[off + 3] = 255;
            }
        }
        buf
    }

    #[test]
    fn unchanged_and_minor_noise_frames_are_suppressed() {
        let mut differ = FrameDiffer::new();
        let cfg = DiffConfig::default();

        // Padded row_pitch (64x32 -> min 256, test with 320 byte pitch)
        let f1 = make_bgra(64, 32, 320, 20, 40, 60);
        let (o1, rgb1) = differ.compare_bgra_and_update(&f1, 64, 32, 320, &cfg);
        assert!(o1.changed);
        assert_eq!(rgb1.unwrap().len(), 64 * 32 * 3);

        // Identical frame must NOT emit
        let (o2, rgb2) = differ.compare_bgra_and_update(&f1, 64, 32, 320, &cfg);
        assert!(!o2.changed);
        assert!(rgb2.is_none());
        assert_eq!(o2.changed_ratio, 0.0);

        // Sub-threshold noise (+1 on all channels) must NOT emit
        let f_noise = make_bgra(64, 32, 320, 21, 41, 61);
        let (o3, rgb3) = differ.compare_bgra_and_update(&f_noise, 64, 32, 320, &cfg);
        assert!(!o3.changed);
        assert!(rgb3.is_none());

        // Real visual change (draw bright white text strip across 10% of ROI) MUST emit
        let mut f_text = f1.clone();
        for y in 10..16 {
            for x in 10..54 {
                let off = y * 320 + x * 4;
                f_text[off] = 250;
                f_text[off + 1] = 250;
                f_text[off + 2] = 250;
            }
        }
        let (o4, rgb4) = differ.compare_bgra_and_update(&f_text, 64, 32, 320, &cfg);
        assert!(o4.changed);
        assert!(rgb4.is_some());
        assert!(o4.changed_ratio > 0.05);
    }
}
