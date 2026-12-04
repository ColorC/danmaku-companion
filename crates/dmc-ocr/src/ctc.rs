use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use ndarray::ArrayViewD;

/// Character dictionary for PP-OCR CTC greedy decoding.
/// Index 0 is always CTC blank; characters occupy indices `1..=chars.len()`,
/// with an implicit trailing space token at `chars.len() + 1` (PaddleOCR `use_space_char=true`).
#[derive(Debug, Clone)]
pub struct CharDict {
    chars: Vec<String>,
}

impl CharDict {
    pub fn from_file(path: &Path) -> Result<Self> {
        let content = fs::read_to_string(path)
            .with_context(|| format!("failed to read OCR dictionary {}", path.display()))?;
        Ok(Self::parse(&content))
    }

    pub fn parse(content: &str) -> Self {
        // Preserve lines containing spaces; strip only trailing `\r` and `\n`.
        let mut chars: Vec<String> = content
            .split('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line).to_string())
            .collect();
        // Drop a single empty element produced by a trailing newline at EOF.
        if chars.last().is_some_and(String::is_empty) {
            chars.pop();
        }
        Self { chars }
    }

    pub fn len(&self) -> usize {
        self.chars.len()
    }

    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }

    #[inline]
    fn token_str(&self, idx: usize, num_classes: usize) -> Option<&str> {
        if idx == 0 {
            return None; // CTC blank
        }
        if idx <= self.chars.len() {
            return Some(&self.chars[idx - 1]);
        }
        if idx == self.chars.len() + 1 && num_classes >= self.chars.len() + 2 {
            return Some(" ");
        }
        None
    }

    /// Runs greedy CTC decoding over `[1, T, C]` (or `[T, C]`) recognition outputs.
    pub fn decode_ctc(&self, output: &ArrayViewD<'_, f32>) -> (String, f32) {
        let shape = output.shape();
        let (timesteps, classes, slice_opt) = match shape {
            [1, t, c] => (*t, *c, output.as_slice()),
            [t, c] => (*t, *c, output.as_slice()),
            _ => return (String::new(), 0.0),
        };
        if timesteps == 0 || classes == 0 {
            return (String::new(), 0.0);
        }

        let mut text = String::new();
        let mut score_sum = 0.0f64;
        let mut count = 0usize;
        let mut prev_idx: usize = 0;

        for t in 0..timesteps {
            let mut best_idx = 0usize;
            let mut best_val = f32::NEG_INFINITY;
            let mut sum_val = 0.0f32;
            let mut min_val = f32::INFINITY;

            if let Some(slice) = slice_opt {
                let row = &slice[t * classes..(t + 1) * classes];
                for (c, &v) in row.iter().enumerate() {
                    if v > best_val {
                        best_val = v;
                        best_idx = c;
                    }
                    if v < min_val {
                        min_val = v;
                    }
                    sum_val += v;
                }
            } else {
                for c in 0..classes {
                    let v = if shape.len() == 3 {
                        output[[0, t, c]]
                    } else {
                        output[[t, c]]
                    };
                    if v > best_val {
                        best_val = v;
                        best_idx = c;
                    }
                    if v < min_val {
                        min_val = v;
                    }
                    sum_val += v;
                }
            }

            if best_idx != 0 && best_idx != prev_idx
                && let Some(tok) = self.token_str(best_idx, classes) {
                    // RapidOCR PP-OCRv5 ONNX applies Softmax inside the graph (values in [0,1], sum≈1).
                    // If raw logits are fed instead, compute softmax probability for the argmax class.
                    let prob = if min_val >= -1e-4 && best_val <= 1.001 && (sum_val - 1.0).abs() < 0.05 {
                        best_val.clamp(0.0, 1.0)
                    } else {
                        let mut denom = 0.0f64;
                        if let Some(slice) = slice_opt {
                            for &v in &slice[t * classes..(t + 1) * classes] {
                                denom += ((v - best_val) as f64).exp();
                            }
                        } else {
                            for c in 0..classes {
                                let v = if shape.len() == 3 {
                                    output[[0, t, c]]
                                } else {
                                    output[[t, c]]
                                };
                                denom += ((v - best_val) as f64).exp();
                            }
                        }
                        (1.0 / denom.max(1e-12)) as f32
                    };
                    text.push_str(tok);
                    score_sum += prob as f64;
                    count += 1;
                }
            prev_idx = best_idx;
        }

        let avg = if count > 0 {
            (score_sum / count as f64) as f32
        } else {
            0.0
        };
        (text, avg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ndarray::Array3;

    #[test]
    fn ctc_greedy_decodes_blanks_repeats_and_space() {
        let dict = CharDict::parse("你\n好\n世\n界\n");
        // Classes: 0=blank, 1=你, 2=好, 3=世, 4=界, 5=' '
        let mut probs = Array3::<f32>::zeros((1, 7, 6));
        let seq = [1, 1, 0, 2, 5, 3, 4];
        for (t, &c) in seq.iter().enumerate() {
            probs[[0, t, c]] = 0.95;
            probs[[0, t, 0]] += 0.05;
        }
        let view = probs.view().into_dyn();
        let (text, conf) = dict.decode_ctc(&view);
        assert_eq!(text, "你好 世界");
        assert!(conf > 0.9 && conf <= 1.0);
    }
}
