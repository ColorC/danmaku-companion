use std::collections::VecDeque;

use ndarray::ArrayViewD;

/// Axis-aligned text box detected by DBNet inside an ROI.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DetectedBox {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub score: f32,
}

/// Pure-Rust DBNet probability map post-processor (threshold -> 4-connected components ->
/// mean box score filter -> DBNet unclip expansion -> reading-order sort).
pub fn extract_db_boxes(
    prob_map: &ArrayViewD<'_, f32>,
    orig_w: u32,
    orig_h: u32,
    thresh: f32,
    box_thresh: f32,
    unclip_ratio: f32,
    min_size: u32,
) -> Vec<DetectedBox> {
    let shape = prob_map.shape();
    let (h, w) = match shape {
        [1, 1, h, w] => (*h, *w),
        [1, h, w] => (*h, *w),
        [h, w] => (*h, *w),
        _ => return Vec::new(),
    };
    if h == 0 || w == 0 || orig_w == 0 || orig_h == 0 {
        return Vec::new();
    }

    let get_p = |y: usize, x: usize| -> f32 {
        match shape.len() {
            4 => prob_map[[0, 0, y, x]],
            3 => prob_map[[0, y, x]],
            _ => prob_map[[y, x]],
        }
    };

    let mut visited = vec![false; h * w];
    let mut queue = VecDeque::<(usize, usize)>::new();
    let mut boxes = Vec::<DetectedBox>::new();

    let sx = orig_w as f32 / w as f32;
    let sy = orig_h as f32 / h as f32;

    for y in 0..h {
        for x in 0..w {
            let idx = y * w + x;
            if visited[idx] || get_p(y, x) <= thresh {
                continue;
            }
            visited[idx] = true;
            queue.push_back((x, y));

            let mut min_x = x;
            let mut max_x = x;
            let mut min_y = y;
            let mut max_y = y;
            let mut pixel_count = 0usize;

            while let Some((cx, cy)) = queue.pop_front() {
                pixel_count += 1;
                if cx < min_x {
                    min_x = cx;
                }
                if cx > max_x {
                    max_x = cx;
                }
                if cy < min_y {
                    min_y = cy;
                }
                if cy > max_y {
                    max_y = cy;
                }

                let neighbors = [
                    (cx.wrapping_sub(1), cy),
                    (cx + 1, cy),
                    (cx, cy.wrapping_sub(1)),
                    (cx, cy + 1),
                ];
                for (nx, ny) in neighbors {
                    if nx < w && ny < h {
                        let nidx = ny * w + nx;
                        if !visited[nidx] && get_p(ny, nx) > thresh {
                            visited[nidx] = true;
                            queue.push_back((nx, ny));
                        }
                    }
                }
            }

            if pixel_count < 6 {
                continue;
            }

            let bw = (max_x - min_x + 1) as f32;
            let bh = (max_y - min_y + 1) as f32;
            if bw < 3.0 || bh < 3.0 {
                continue;
            }

            // Compute fast mean box score inside the component's bounding rectangle.
            let mut sum = 0.0f64;
            let mut total = 0usize;
            for by in min_y..=max_y {
                for bx in min_x..=max_x {
                    sum += get_p(by, bx) as f64;
                    total += 1;
                }
            }
            let score = (sum / total.max(1) as f64) as f32;
            if score < box_thresh {
                continue;
            }

            // DBNet unclip expansion: d = area * unclip_ratio / perimeter.
            let area = bw * bh;
            let perim = 2.0 * (bw + bh);
            let dist = (area * unclip_ratio) / perim.max(1.0);
            let pad_x = (dist * 0.65).max(1.5);
            let pad_y = (dist * 0.65).max(1.5);

            let ex1 = ((min_x as f32 - pad_x).max(0.0) * sx).floor() as u32;
            let ey1 = ((min_y as f32 - pad_y).max(0.0) * sy).floor() as u32;
            let ex2 = (((max_x as f32 + 1.0 + pad_x).min(w as f32)) * sx).ceil() as u32;
            let ey2 = (((max_y as f32 + 1.0 + pad_y).min(h as f32)) * sy).ceil() as u32;

            let clamped_x2 = ex2.min(orig_w);
            let clamped_y2 = ey2.min(orig_h);
            let rw = clamped_x2.saturating_sub(ex1);
            let rh = clamped_y2.saturating_sub(ey1);
            if rw >= min_size && rh >= min_size {
                boxes.push(DetectedBox {
                    x: ex1,
                    y: ey1,
                    width: rw,
                    height: rh,
                    score,
                });
            }
        }
    }

    // Sort in natural reading order: top-to-bottom (grouping same line within ~12px), then left-to-right.
    boxes.sort_by(|a, b| {
        let ay = a.y as i32;
        let by = b.y as i32;
        let line_tol = (a.height.min(b.height) as i32 / 2).max(10);
        if (ay - by).abs() <= line_tol {
            a.x.cmp(&b.x)
        } else {
            a.y.cmp(&b.y)
        }
    });

    boxes
}

#[cfg(test)]
mod tests {
    use super::*;
    use ndarray::Array4;

    #[test]
    fn extracts_two_sorted_text_lines_from_prob_map() {
        let mut map = Array4::<f32>::zeros((1, 1, 64, 128));
        // Line 2 (bottom)
        for y in 42..50 {
            for x in 10..90 {
                map[[0, 0, y, x]] = 0.9;
            }
        }
        // Line 1 (top)
        for y in 12..20 {
            for x in 20..80 {
                map[[0, 0, y, x]] = 0.85;
            }
        }

        let boxes = extract_db_boxes(&map.view().into_dyn(), 256, 128, 0.3, 0.5, 1.5, 4);
        assert_eq!(boxes.len(), 2);
        assert!(boxes[0].y < boxes[1].y);
        assert!(boxes[0].width > 100);
        assert!(boxes[1].width > 140);
    }
}
