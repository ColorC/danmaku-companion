//! Procedural copyright-free placeholder asset generator for the sample content pack.
//!
//! Generates:
//! - `assets/laugh.png`: 160x160 RGBA laughing sticker with transparent background
//! - `assets/laugh.wav`: synthesized playful 4-burst laugh cadence SFX
//! - `assets/chime.wav`: synthesized victory chime SFX
//! - `assets/voice_line1.wav`: synthesized warm dialogue placeholder clip
//! - `assets/bgm_loop.wav`: subtle ambient chord pad loop

use std::f32::consts::TAU;
use std::path::Path;

use dmc_audio::write_mono_wav_i16;
use image::{Rgba, RgbaImage};

const SAMPLE_RATE: u32 = 24_000;

/// Generate all copyright-free placeholder assets inside `<pack_dir>/assets/`.
pub fn generate_sample_assets(pack_dir: &Path) -> Result<(), String> {
    let assets_dir = pack_dir.join("assets");
    std::fs::create_dir_all(&assets_dir).map_err(|e| e.to_string())?;

    let laugh_png = render_laugh_sticker(160);
    laugh_png
        .save(assets_dir.join("laugh.png"))
        .map_err(|e| format!("failed to write laugh.png: {e}"))?;

    write_mono_wav_i16(
        &assets_dir.join("laugh.wav"),
        SAMPLE_RATE,
        &synth_laugh_sfx(),
    )
    .map_err(|e| format!("failed to write laugh.wav: {e}"))?;

    write_mono_wav_i16(
        &assets_dir.join("chime.wav"),
        SAMPLE_RATE,
        &synth_chime_sfx(),
    )
    .map_err(|e| format!("failed to write chime.wav: {e}"))?;

    write_mono_wav_i16(
        &assets_dir.join("voice_line1.wav"),
        SAMPLE_RATE,
        &synth_voice_placeholder(),
    )
    .map_err(|e| format!("failed to write voice_line1.wav: {e}"))?;

    write_mono_wav_i16(
        &assets_dir.join("bgm_loop.wav"),
        SAMPLE_RATE,
        &synth_bgm_pad(),
    )
    .map_err(|e| format!("failed to write bgm_loop.wav: {e}"))?;

    Ok(())
}

fn alpha_blend(dst: Rgba<u8>, src: [f32; 4]) -> Rgba<u8> {
    let sa = src[3].clamp(0.0, 1.0);
    if sa <= 0.0 {
        return dst;
    }
    let da = dst[3] as f32 / 255.0;
    let out_a = sa + da * (1.0 - sa);
    if out_a <= 1e-6 {
        return Rgba([0, 0, 0, 0]);
    }
    let blend_ch = |sc: f32, dc: u8| -> u8 {
        let d = dc as f32 / 255.0;
        let out = (sc * sa + d * da * (1.0 - sa)) / out_a;
        (out.clamp(0.0, 1.0) * 255.0).round() as u8
    };
    Rgba([
        blend_ch(src[0], dst[0]),
        blend_ch(src[1], dst[1]),
        blend_ch(src[2], dst[2]),
        (out_a.clamp(0.0, 1.0) * 255.0).round() as u8,
    ])
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Procedurally draw an anti-aliased 160x160 RGBA laughing face with transparent background.
pub fn render_laugh_sticker(size: u32) -> RgbaImage {
    let mut img = RgbaImage::from_pixel(size, size, Rgba([0, 0, 0, 0]));
    let half = size as f32 * 0.5;
    let radius = size as f32 * 0.42;

    for py in 0..size {
        for px in 0..size {
            let x = (px as f32 + 0.5 - half) / radius;
            let y = (py as f32 + 0.5 - half) / radius;
            let r = (x * x + y * y).sqrt();
            let mut pixel = Rgba([0, 0, 0, 0]);

            // Soft drop shadow beneath face
            let shadow_r = ((x - 0.03).hypot(y - 0.06) - 1.02) * radius;
            let shadow_a = (1.0 - smoothstep(-2.0, 6.0, shadow_r)) * 0.35;
            pixel = alpha_blend(pixel, [0.0, 0.0, 0.0, shadow_a]);

            // Face circle with subtle radial highlight & warm orange border
            let face_edge = (r - 1.0) * radius;
            let face_a = 1.0 - smoothstep(-1.2, 1.2, face_edge);
            if face_a > 0.0 {
                let highlight = (1.0 - ((x + 0.25).hypot(y + 0.30) * 0.65)).clamp(0.0, 1.0);
                let rim = smoothstep(0.84, 0.98, r);
                let base_r = 1.0 * (1.0 - rim) + 0.90 * rim;
                let base_g = (0.82 + 0.14 * highlight) * (1.0 - rim) + 0.50 * rim;
                let base_b = (0.18 + 0.22 * highlight) * (1.0 - rim) + 0.04 * rim;
                pixel = alpha_blend(pixel, [base_r, base_g, base_b, face_a]);
            }

            // Rosy cheeks
            for cx in [-0.52f32, 0.52f32] {
                let d = ((x - cx) / 0.24).hypot((y - 0.10) / 0.15);
                let cheek_a = (1.0 - smoothstep(0.2, 1.0, d)) * 0.52 * face_a;
                pixel = alpha_blend(pixel, [1.0, 0.38, 0.50, cheek_a]);
            }

            // Happy squinting laughing eyes (upward chevrons ^ ^)
            for ex in [-0.36f32, 0.36f32] {
                let dx = x - ex;
                if dx.abs() <= 0.22 {
                    let curve_y = -0.24 + (dx * dx) * 2.6;
                    let dist = (y - curve_y).abs() * radius;
                    let eye_a = (1.0 - smoothstep(2.2, 4.0, dist)) * face_a;
                    pixel = alpha_blend(pixel, [0.22, 0.12, 0.04, eye_a]);
                }
            }

            // Wide open D-shaped laughing mouth
            if y >= 0.02 && y <= 0.72 {
                let mouth_r = (x / 0.54).hypot((y - 0.06) / 0.56);
                let mouth_edge = (mouth_r - 1.0) * radius;
                let top_edge = (0.06 - y) * radius;
                let inside = (1.0 - smoothstep(-1.2, 1.2, mouth_edge))
                    * (1.0 - smoothstep(-1.2, 1.2, top_edge))
                    * face_a;
                if inside > 0.0 {
                    // Dark mouth interior
                    pixel = alpha_blend(pixel, [0.45, 0.08, 0.10, inside]);
                    // Crisp white upper teeth band
                    if y <= 0.24 {
                        let teeth_a = (1.0 - smoothstep(0.19, 0.23, y)) * inside;
                        pixel = alpha_blend(pixel, [0.99, 0.99, 0.99, teeth_a]);
                    }
                    // Pink tongue at bottom of mouth
                    let tongue_r = (x / 0.34).hypot((y - 0.62) / 0.24);
                    let tongue_a = (1.0 - smoothstep(0.88, 1.02, tongue_r)) * inside;
                    pixel = alpha_blend(pixel, [1.0, 0.42, 0.54, tongue_a]);
                }
            }

            // Tears of laughter (cyan droplets on left & right temples, extending outside circle)
            for sign in [-1.0f32, 1.0f32] {
                let tx = (x - sign * 0.86) * sign;
                let ty = y + 0.02;
                // Rotated teardrop shape
                let rx = tx * 0.82 + ty * 0.57;
                let ry = -tx * 0.57 + ty * 0.82;
                let tear_d = ((rx - 0.05) / 0.23).hypot(ry / (0.14 + 0.16 * (rx + 0.2).clamp(0.0, 0.4)));
                let tear_a = 1.0 - smoothstep(0.85, 1.05, tear_d);
                if tear_a > 0.0 {
                    pixel = alpha_blend(pixel, [0.22, 0.78, 1.0, tear_a * 0.95]);
                    // Specular glint on droplet
                    let glint_d = (rx - 0.08).hypot(ry + 0.04);
                    let glint_a = (1.0 - smoothstep(0.03, 0.07, glint_d)) * tear_a;
                    pixel = alpha_blend(pixel, [0.95, 0.99, 1.0, glint_a * 0.85]);
                }
            }

            img.put_pixel(px, py, pixel);
        }
    }

    img
}

/// Synthesize a playful 4-burst "Ha-Ha-Ha-Ha!" rhythmic comedy SFX (no copyrighted samples).
fn synth_laugh_sfx() -> Vec<i16> {
    let total_secs = 0.96f32;
    let len = (SAMPLE_RATE as f32 * total_secs) as usize;
    let mut out = vec![0.0f32; len];

    let bursts: [(f32, f32, f32); 4] = [
        (0.00, 0.18, 520.0),
        (0.21, 0.18, 465.0),
        (0.42, 0.18, 420.0),
        (0.63, 0.28, 360.0),
    ];

    for (start, dur, base_freq) in bursts {
        let s0 = (start * SAMPLE_RATE as f32) as usize;
        let n = (dur * SAMPLE_RATE as f32) as usize;
        for i in 0..n {
            if s0 + i >= len {
                break;
            }
            let t = i as f32 / SAMPLE_RATE as f32;
            let u = t / dur;
            let attack = (u / 0.08).min(1.0);
            let decay = ((1.0 - u) / 0.75).clamp(0.0, 1.0).powf(1.4);
            let env = attack * decay;
            // Pitch bends slightly down with cheerful vibrato
            let freq = base_freq * (1.0 - 0.14 * u) + 14.0 * (TAU * 18.0 * t).sin();
            let fundamental = (TAU * freq * t).sin();
            let h2 = 0.45 * (TAU * freq * 2.0 * t).sin();
            let h3 = 0.20 * (TAU * freq * 3.0 * t).sin();
            out[s0 + i] += (fundamental + h2 + h3) * env * 0.38;
        }
    }

    float_to_i16(&out)
}

/// Synthesize an ascending C-major victory arpeggio chime.
fn synth_chime_sfx() -> Vec<i16> {
    let total_secs = 0.70f32;
    let len = (SAMPLE_RATE as f32 * total_secs) as usize;
    let mut out = vec![0.0f32; len];
    let notes: [(f32, f32); 4] = [
        (0.00, 523.25),
        (0.09, 659.25),
        (0.18, 783.99),
        (0.27, 1046.50),
    ];
    for (start, freq) in notes {
        let s0 = (start * SAMPLE_RATE as f32) as usize;
        let dur = 0.42f32;
        let n = (dur * SAMPLE_RATE as f32) as usize;
        for i in 0..n {
            if s0 + i >= len {
                break;
            }
            let t = i as f32 / SAMPLE_RATE as f32;
            let env = (t / 0.01).min(1.0) * (-t * 6.5).exp();
            let sig = (TAU * freq * t).sin() + 0.25 * (TAU * freq * 2.0 * t).sin();
            out[s0 + i] += sig * env * 0.28;
        }
    }
    float_to_i16(&out)
}

/// Synthesize a gentle speech-cadence placeholder clip for the story Voice track.
fn synth_voice_placeholder() -> Vec<i16> {
    let total_secs = 0.85f32;
    let len = (SAMPLE_RATE as f32 * total_secs) as usize;
    let mut out = vec![0.0f32; len];
    let syllables: [(f32, f32, f32); 3] = [
        (0.02, 0.20, 290.0),
        (0.26, 0.22, 330.0),
        (0.52, 0.28, 275.0),
    ];
    for (start, dur, freq) in syllables {
        let s0 = (start * SAMPLE_RATE as f32) as usize;
        let n = (dur * SAMPLE_RATE as f32) as usize;
        for i in 0..n {
            if s0 + i >= len {
                break;
            }
            let t = i as f32 / SAMPLE_RATE as f32;
            let u = t / dur;
            let env = (u * std::f32::consts::PI).sin().powf(0.8);
            let sig = (TAU * freq * t).sin()
                + 0.35 * (TAU * freq * 2.0 * t).sin()
                + 0.15 * (TAU * freq * 3.0 * t).sin();
            out[s0 + i] += sig * env * 0.26;
        }
    }
    float_to_i16(&out)
}

/// Synthesize a soft looping ambient chord pad for testing the BGM track + voice ducking.
fn synth_bgm_pad() -> Vec<i16> {
    let total_secs = 2.0f32;
    let len = (SAMPLE_RATE as f32 * total_secs) as usize;
    let freqs = [196.0f32, 246.94, 293.66];
    let mut out = vec![0.0f32; len];
    for (i, sample) in out.iter_mut().enumerate() {
        let t = i as f32 / SAMPLE_RATE as f32;
        let mut s = 0.0f32;
        for &f in &freqs {
            s += (TAU * f * t).sin();
        }
        *sample = (s / freqs.len() as f32) * 0.14;
    }
    float_to_i16(&out)
}

fn float_to_i16(samples: &[f32]) -> Vec<i16> {
    samples
        .iter()
        .map(|&s| (s.clamp(-0.98, 0.98) * i16::MAX as f32) as i16)
        .collect()
}
