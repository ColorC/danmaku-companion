use ndarray::Array4;

/// Resizes an RGB8 crop to `[1, 3, target_h, out_w]` in NCHW BGR order,
/// normalized to `[-1.0, 1.0]` (`(px / 255.0 - 0.5) / 0.5`), matching PP-OCRv4/v5/v6 rec models.
/// Fuses bilinear interpolation and normalization in one pass without intermediate allocations.
pub fn preprocess_rec_rgb(
    rgb: &[u8],
    src_w: u32,
    src_h: u32,
    target_h: usize,
    max_w: usize,
) -> Option<Array4<f32>> {
    if src_w == 0 || src_h == 0 || target_h == 0 || rgb.len() < (src_w as usize) * (src_h as usize) * 3
    {
        return None;
    }

    let ratio = src_w as f32 / src_h as f32;
    let raw_w = (target_h as f32 * ratio).ceil() as usize;
    let resized_w = raw_w.clamp(1, max_w.max(target_h));
    // Pad slightly to multiple of 4 (min 48) for cleaner CNN strides, zero-padded on right.
    let out_w = resized_w.max(target_h).next_multiple_of(4).min(max_w.max(target_h));

    let plane = target_h * out_w;
    let mut data = vec![0.0f32; 3 * plane];

    let sw = src_w as usize;
    let sh = src_h as usize;
    let scale_x = sw as f32 / resized_w as f32;
    let scale_y = sh as f32 / target_h as f32;

    for dy in 0..target_h {
        let sy_f = ((dy as f32 + 0.5) * scale_y - 0.5).clamp(0.0, (sh - 1) as f32);
        let y0 = sy_f.floor() as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let wy = sy_f - y0 as f32;
        let wy0 = 1.0 - wy;

        let row0 = y0 * sw * 3;
        let row1 = y1 * sw * 3;
        let dst_row = dy * out_w;

        for dx in 0..resized_w.min(out_w) {
            let sx_f = ((dx as f32 + 0.5) * scale_x - 0.5).clamp(0.0, (sw - 1) as f32);
            let x0 = sx_f.floor() as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let wx = sx_f - x0 as f32;
            let wx0 = 1.0 - wx;

            let p00 = row0 + x0 * 3;
            let p01 = row0 + x1 * 3;
            let p10 = row1 + x0 * 3;
            let p11 = row1 + x1 * 3;

            let w00 = wy0 * wx0;
            let w01 = wy0 * wx;
            let w10 = wy * wx0;
            let w11 = wy * wx;

            let r = rgb[p00] as f32 * w00
                + rgb[p01] as f32 * w01
                + rgb[p10] as f32 * w10
                + rgb[p11] as f32 * w11;
            let g = rgb[p00 + 1] as f32 * w00
                + rgb[p01 + 1] as f32 * w01
                + rgb[p10 + 1] as f32 * w10
                + rgb[p11 + 1] as f32 * w11;
            let b = rgb[p00 + 2] as f32 * w00
                + rgb[p01 + 2] as f32 * w01
                + rgb[p10 + 2] as f32 * w10
                + rgb[p11 + 2] as f32 * w11;

            let idx = dst_row + dx;
            // BGR order, normalized to [-1, 1]
            data[idx] = b * (1.0 / 127.5) - 1.0;
            data[plane + idx] = g * (1.0 / 127.5) - 1.0;
            data[2 * plane + idx] = r * (1.0 / 127.5) - 1.0;
        }
    }

    Array4::from_shape_vec((1, 3, target_h, out_w), data).ok()
}

/// Resizes an RGB8 image for PP-OCR DBNet detection (`[1, 3, det_h, det_w]`, multiples of 32).
/// Uses ImageNet mean `[0.485, 0.456, 0.406]` and std `[0.229, 0.224, 0.225]` in BGR channel order.
pub fn preprocess_det_rgb(
    rgb: &[u8],
    src_w: u32,
    src_h: u32,
    limit_side_len: usize,
) -> Option<(Array4<f32>, usize, usize)> {
    if src_w == 0 || src_h == 0 || rgb.len() < (src_w as usize) * (src_h as usize) * 3 {
        return None;
    }

    let sw = src_w as usize;
    let sh = src_h as usize;
    let max_side = sw.max(sh) as f32;
    let ratio = if max_side > limit_side_len as f32 {
        limit_side_len as f32 / max_side
    } else {
        1.0
    };

    let det_w = (((sw as f32 * ratio) / 32.0).round() as usize * 32).max(32);
    let det_h = (((sh as f32 * ratio) / 32.0).round() as usize * 32).max(32);

    let plane = det_h * det_w;
    let mut data = vec![0.0f32; 3 * plane];

    let scale_x = sw as f32 / det_w as f32;
    let scale_y = sh as f32 / det_h as f32;

    const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
    const INV_STD: [f32; 3] = [1.0 / 0.229, 1.0 / 0.224, 1.0 / 0.225];
    const INV_255: f32 = 1.0 / 255.0;

    for dy in 0..det_h {
        let sy_f = ((dy as f32 + 0.5) * scale_y - 0.5).clamp(0.0, (sh - 1) as f32);
        let y0 = sy_f.floor() as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let wy = sy_f - y0 as f32;
        let wy0 = 1.0 - wy;

        let row0 = y0 * sw * 3;
        let row1 = y1 * sw * 3;
        let dst_row = dy * det_w;

        for dx in 0..det_w {
            let sx_f = ((dx as f32 + 0.5) * scale_x - 0.5).clamp(0.0, (sw - 1) as f32);
            let x0 = sx_f.floor() as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let wx = sx_f - x0 as f32;
            let wx0 = 1.0 - wx;

            let p00 = row0 + x0 * 3;
            let p01 = row0 + x1 * 3;
            let p10 = row1 + x0 * 3;
            let p11 = row1 + x1 * 3;

            let w00 = wy0 * wx0;
            let w01 = wy0 * wx;
            let w10 = wy * wx0;
            let w11 = wy * wx;

            let r = (rgb[p00] as f32 * w00
                + rgb[p01] as f32 * w01
                + rgb[p10] as f32 * w10
                + rgb[p11] as f32 * w11)
                * INV_255;
            let g = (rgb[p00 + 1] as f32 * w00
                + rgb[p01 + 1] as f32 * w01
                + rgb[p10 + 1] as f32 * w10
                + rgb[p11 + 1] as f32 * w11)
                * INV_255;
            let b = (rgb[p00 + 2] as f32 * w00
                + rgb[p01 + 2] as f32 * w01
                + rgb[p10 + 2] as f32 * w10
                + rgb[p11 + 2] as f32 * w11)
                * INV_255;

            let idx = dst_row + dx;
            // BGR order with PaddleOCR DBNet mean/std
            data[idx] = (b - MEAN[0]) * INV_STD[0];
            data[plane + idx] = (g - MEAN[1]) * INV_STD[1];
            data[2 * plane + idx] = (r - MEAN[2]) * INV_STD[2];
        }
    }

    Array4::from_shape_vec((1, 3, det_h, det_w), data)
        .ok()
        .map(|arr| (arr, det_w, det_h))
}

/// Crops a sub-rectangle `(x, y, w, h)` from an RGB8 buffer.
pub fn crop_rgb(
    rgb: &[u8],
    src_w: u32,
    src_h: u32,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
) -> Option<Vec<u8>> {
    if w == 0 || h == 0 || x >= src_w || y >= src_h {
        return None;
    }
    let cw = w.min(src_w - x) as usize;
    let ch = h.min(src_h - y) as usize;
    let sw = src_w as usize;
    let mut out = vec![0u8; cw * ch * 3];
    for row in 0..ch {
        let src_off = ((y as usize) + row) * sw * 3 + (x as usize) * 3;
        let dst_off = row * cw * 3;
        out[dst_off..dst_off + cw * 3].copy_from_slice(&rgb[src_off..src_off + cw * 3]);
    }
    Some(out)
}
