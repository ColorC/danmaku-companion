use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum RoiError {
    #[error("invalid ROI spec `{0}`: expected `[name=][px:|norm:]x,y,w,h`")]
    InvalidFormat(String),
    #[error("ROI width and height must be positive in `{0}`")]
    NonPositiveSize(String),
}

/// Resolution-independent or pixel-space ROI specification.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "unit", rename_all = "snake_case")]
pub enum RoiRect {
    Pixels {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    },
    Normalized {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
    },
}

/// Resolved, clamped pixel-space rectangle inside a captured frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl PixelRect {
    #[inline]
    pub fn end_x(self) -> u32 {
        self.x.saturating_add(self.width)
    }

    #[inline]
    pub fn end_y(self) -> u32 {
        self.y.saturating_add(self.height)
    }

    /// Returns true if this pixel rectangle overlaps a WGC dirty rect `(dx, dy, dw, dh)`.
    #[inline]
    pub fn intersects_i32(self, dx: i32, dy: i32, dw: i32, dh: i32) -> bool {
        if dw <= 0 || dh <= 0 {
            return false;
        }
        let ax1 = self.x as i64;
        let ay1 = self.y as i64;
        let ax2 = self.end_x() as i64;
        let ay2 = self.end_y() as i64;

        let bx1 = dx as i64;
        let by1 = dy as i64;
        let bx2 = bx1 + dw as i64;
        let by2 = by1 + dh as i64;

        ax1 < bx2 && ax2 > bx1 && ay1 < by2 && ay2 > by1
    }
}

impl RoiRect {
    /// Resolves and clamps this ROI against `(frame_width, frame_height)`.
    pub fn resolve(self, frame_width: u32, frame_height: u32) -> Option<PixelRect> {
        if frame_width < 2 || frame_height < 2 {
            return None;
        }
        let (x, y, w, h) = match self {
            Self::Pixels {
                x,
                y,
                width,
                height,
            } => (x, y, width, height),
            Self::Normalized {
                x,
                y,
                width,
                height,
            } => {
                let x_px = (x.clamp(0.0, 1.0) * frame_width as f32).round() as u32;
                let y_px = (y.clamp(0.0, 1.0) * frame_height as f32).round() as u32;
                let w_px = (width.clamp(0.0, 1.0) * frame_width as f32).round() as u32;
                let h_px = (height.clamp(0.0, 1.0) * frame_height as f32).round() as u32;
                (x_px, y_px, w_px, h_px)
            }
        };

        if x >= frame_width || y >= frame_height {
            return None;
        }
        let clamped_w = w.min(frame_width - x);
        let clamped_h = h.min(frame_height - y);
        if clamped_w < 2 || clamped_h < 2 {
            return None;
        }
        Some(PixelRect {
            x,
            y,
            width: clamped_w,
            height: clamped_h,
        })
    }
}

/// Named ROI used in standalone capture pipelines (e.g. `dialogue`, `speaker`, `hp_bar`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NamedRoi {
    pub name: String,
    pub rect: RoiRect,
}

impl NamedRoi {
    pub fn full() -> Self {
        Self {
            name: "full".to_string(),
            rect: RoiRect::Normalized {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            },
        }
    }

    /// Parses `[name=][px:|norm:]x,y,w,h`.
    /// When neither `px:` nor `norm:` is specified:
    /// - if any number contains `.` or all four values are in `0.0..=1.0`, treats as `Normalized`;
    /// - otherwise treats as `Pixels`.
    pub fn parse(spec: &str) -> Result<Self, RoiError> {
        let trimmed = spec.trim();
        let (name, rest) = match trimmed.split_once('=') {
            Some((n, r)) if !n.trim().is_empty() => (n.trim().to_string(), r.trim()),
            _ => ("roi".to_string(), trimmed),
        };

        let (explicit_unit, coords_str) = if let Some(r) = rest.strip_prefix("norm:") {
            (Some(true), r.trim())
        } else if let Some(r) = rest.strip_prefix("px:") {
            (Some(false), r.trim())
        } else {
            (None, rest)
        };

        let parts: Vec<&str> = coords_str.split(',').map(str::trim).collect();
        if parts.len() != 4 {
            return Err(RoiError::InvalidFormat(spec.to_string()));
        }

        let has_dot = parts.iter().any(|p| p.contains('.'));
        let floats: Vec<f32> = parts
            .iter()
            .map(|p| p.parse::<f32>())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| RoiError::InvalidFormat(spec.to_string()))?;

        let all_unit = floats.iter().all(|&v| (0.0..=1.0).contains(&v));
        let is_norm = explicit_unit.unwrap_or(has_dot || all_unit);

        if is_norm {
            let [x, y, width, height] = [floats[0], floats[1], floats[2], floats[3]];
            if width <= 0.0 || height <= 0.0 {
                return Err(RoiError::NonPositiveSize(spec.to_string()));
            }
            Ok(Self {
                name,
                rect: RoiRect::Normalized {
                    x,
                    y,
                    width,
                    height,
                },
            })
        } else {
            let ints: Vec<u32> = parts
                .iter()
                .map(|p| p.parse::<u32>())
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| RoiError::InvalidFormat(spec.to_string()))?;
            let [x, y, width, height] = [ints[0], ints[1], ints[2], ints[3]];
            if width == 0 || height == 0 {
                return Err(RoiError::NonPositiveSize(spec.to_string()));
            }
            Ok(Self {
                name,
                rect: RoiRect::Pixels {
                    x,
                    y,
                    width,
                    height,
                },
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_normalized_and_pixel_rois() {
        let r1 = NamedRoi::parse("dialogue=0.1,0.75,0.8,0.2").unwrap();
        assert_eq!(r1.name, "dialogue");
        let p1 = r1.rect.resolve(1920, 1080).unwrap();
        assert_eq!(
            p1,
            PixelRect {
                x: 192,
                y: 810,
                width: 1536,
                height: 216
            }
        );

        let r2 = NamedRoi::parse("hp=100,900,300,40").unwrap();
        assert_eq!(r2.name, "hp");
        let p2 = r2.rect.resolve(1280, 720);
        assert!(p2.is_none()); // y=900 >= 720

        let r3 = NamedRoi::parse("px:50,50,2000,100").unwrap();
        let p3 = r3.rect.resolve(1280, 720).unwrap();
        assert_eq!(p3.width, 1230); // clamped
    }

    #[test]
    fn dirty_rect_intersection_works() {
        let roi = PixelRect {
            x: 100,
            y: 500,
            width: 800,
            height: 150,
        };
        assert!(!roi.intersects_i32(0, 0, 100, 100));
        assert!(!roi.intersects_i32(100, 650, 800, 50)); // touching bottom edge only
        assert!(roi.intersects_i32(850, 600, 100, 100));
        assert!(roi.intersects_i32(0, 0, 1920, 1080));
    }
}
