//! Feather an already rasterised mask without changing its padded coordinate system.

use rayon::prelude::*;

use super::{Mask, box_blur_mask, strips::column_block};

/// Up to three horizontal/vertical box pairs, in that order, with transparent
/// edges. Sparse masks reuse the original grid outside each pass's working area.
pub fn feather_mask(mut mask: Mask, rx: [usize; 3], ry: [usize; 3]) -> Mask {
    let (w, h) = (mask.width as usize, mask.height as usize);
    let mut bounds = None;
    if mask.data.len() >= 256 * 256 && w.checked_mul(h) == Some(mask.data.len()) {
        let Some(ink) = occupied(&mask.data, w) else { return mask };
        bounds = Some(ink);
    }
    for (x, y) in rx.into_iter().zip(ry) {
        if x == 0 && y == 0 {
            continue;
        }
        bounds = bounds.and_then(|ink| window_pass(&mut mask, ink, x, y));
        if bounds.is_none() {
            mask = box_blur_mask(&mask, x, y);
        }
    }
    mask
}

fn occupied(data: &[f32], width: usize) -> Option<[usize; 4]> {
    let ink = |v: &f32| v.to_bits() != 0;
    data.par_chunks_exact(width)
        .enumerate()
        .filter_map(|(y, row)| Some([row.iter().position(ink)?, y, row.iter().rposition(ink)? + 1, y + 1]))
        .reduce_with(|[l, t, r, b], [x, y, u, v]| [l.min(x), t.min(y), r.max(u), b.max(v)])
}

/// Returns the next pass's conservative input bounds. None leaves the mask
/// untouched, so dense passes can use the ordinary whole-grid implementation.
fn window_pass(mask: &mut Mask, [l, t, r, b]: [usize; 4], rx: usize, ry: usize) -> Option<[usize; 4]> {
    let (w, h) = (mask.width as usize, mask.height as usize);
    // The first sum is either the original one or contains only zeros.
    // The last column sees the last nonzero input leave the running sum.
    let margin = rx.saturating_add(1);
    let left = l.saturating_sub(margin);
    let right = r.saturating_add(margin).min(w);
    // Start at a real vertical restart, and finish the entire last affected
    // block. The next block starts from scratch with an all-zero window.
    let block = if ry == 0 { 1 } else { column_block(ry) };
    let top = t.saturating_sub(ry) / block * block;
    let bottom = b.saturating_add(ry).min(h).div_ceil(block).saturating_mul(block).min(h);
    let (width, height) = (right - left, bottom - top);
    if width * height > mask.data.len() / 3 {
        return None;
    }
    let rows = &mut mask.data[top * w..bottom * w];
    let mut data = Vec::with_capacity(width * height);
    for row in rows.chunks_exact(w) {
        data.extend_from_slice(&row[left..right]);
    }
    let input = Mask { width: width as u32, height: height as u32, data };
    let pass = box_blur_mask(&input, rx, ry);
    let mut end = right;
    for (row, result) in rows.chunks_exact_mut(w).zip(pass.data.chunks_exact(width)) {
        row[left..right].copy_from_slice(result);
        // Unlike columns, horizontal sums never restart. Once both incoming
        // and outgoing values are zero, every later column has the same
        // residual, including after the independent vertical pass.
        let residual = result[width - 1];
        if right < w && residual.to_bits() != 0 {
            row[right..].fill(residual);
            end = w;
        }
    }
    Some([left, top, end, bottom])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compare(input: Mask, rx: [usize; 3], ry: [usize; 3]) {
        let mut full = input.clone();
        for (x, y) in rx.into_iter().zip(ry) {
            if x > 0 || y > 0 {
                full = box_blur_mask(&full, x, y);
            }
        }
        let actual = feather_mask(input, rx, ry);
        assert_eq!((actual.width, actual.height), (full.width, full.height));
        assert_eq!(actual.data.len(), full.data.len());
        for (i, (a, b)) in actual.data.iter().zip(&full.data).enumerate() {
            assert_eq!(a.to_bits(), b.to_bits(), "pixel {i}, radii {rx:?} {ry:?}");
        }
    }

    #[test]
    fn cancellation_past_the_last_tap_reaches_the_next_pass() {
        let mut input = Mask::new(513, 201, 0.0);
        let row = 89 * 513;
        input.data[row + 72] = 1.0;
        input.data[row + 73] = 1e-8;
        let mut pass = input.clone();
        let bounds = window_pass(&mut pass, [72, 89, 74, 90], 3, 0);
        assert!(bounds.is_some());
        assert_ne!(pass.data[row + 512], 0.0);
        compare(input, [3, 2, 4], [0, 9, 5]);
    }

    #[test]
    fn sparse_feather_matches_whole_passes_across_restart_blocks_and_grid_edges() {
        let (w, h) = (371usize, 317usize);
        for (x, y) in [(0, 0), (53, 137), (w - 15, h - 19)] {
            let mut mask = Mask::new(w as u32, h as u32, 0.0);
            for j in y..y + 19 {
                for i in x..x + 15 {
                    mask.data[j * w + i] = ((i * 13 + j * 37) % 53) as f32 / 53.0;
                }
            }
            mask.data[y * w + x] = -0.0;
            for (rx, ry) in [([0; 3], [9, 12, 7]), ([4, 2, 3], [0; 3]), ([2; 3], [3; 3]), ([1, 8, 0], [17, 5, 0]), ([92; 3], [80; 3])] {
                compare(mask.clone(), rx, ry);
            }
        }
        compare(Mask::new(301, 307, 0.0), [2; 3], [1; 3]);
        compare(Mask::new(301, 307, 0.75), [2; 3], [1; 3]);
    }
}
