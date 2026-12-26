//! Single-image back-projection before encoding. The AV1 coded and display
//! sizes remain identical. No other frame, rate controller or residual image
//! participates in this reconstruction.

use effectcraft_raster::Image;

pub(super) fn enlargement((sw, sh): (u32, u32), (w, h): (u32, u32)) -> bool {
    sw > 0 && sh > 0 && w >= sw && h >= sh && (w > sw || h > sh) && w <= sw.saturating_mul(2) && h <= sh.saturating_mul(2)
}

// Position of a source pixel centre on the expanded grid. Integer arithmetic
// keeps odd widths, the last pixel and an unchanged axis unambiguous.
fn axis(i: u32, source: u32, destination: u32) -> [(usize, f32); 2] {
    let divisor = 2 * u64::from(source);
    let numerator = (2 * u64::from(i) + 1) * u64::from(destination) - u64::from(source);
    let left = (numerator / divisor) as usize;
    let fraction = (numerator % divisor) as f32 / divisor as f32;
    [(left, 1.0 - fraction), ((left + 1).min(destination as usize - 1), fraction)]
}

pub(super) fn refine(source: &Image, output: &mut Image) {
    if !enlargement((source.width, source.height), (output.width, output.height)) {
        return;
    }
    let stride = output.width as usize;
    for y in 0..source.height {
        let [(top, a), (bottom, b)] = axis(y, source.height, output.height);
        for x in 0..source.width {
            let original = source.data[source.idx(x, y)];
            // Keep the ordinary premultiplied interpolation at coverage edges.
            if original[3] != 1.0 {
                continue;
            }
            let [(left, c), (right, d)] = axis(x, source.width, output.width);
            let taps = [(top * stride + left, a * c), (top * stride + right, a * d), (bottom * stride + left, b * c), (bottom * stride + right, b * d)];
            if taps.iter().any(|&(i, weight)| weight > 0.0 && output.data[i][3] != 1.0) {
                continue;
            }
            // Project the current reconstruction back to this source sample.
            // Move halfway toward satisfying its constraint along the transpose
            // of the four-tap filter. Use a fixed scan order for overlapping taps.
            let mut error = original;
            let mut norm = 0.0;
            for (i, weight) in taps {
                norm += weight * weight;
                for (e, value) in error[..3].iter_mut().zip(output.data[i]) {
                    *e -= weight * value;
                }
            }
            if error[..3].iter().all(|e| e.abs() <= f32::EPSILON) {
                continue;
            }
            let mut low = original;
            let mut high = original;
            for row in y.saturating_sub(1)..=(y + 1).min(source.height - 1) {
                for col in x.saturating_sub(1)..=(x + 1).min(source.width - 1) {
                    let neighbour = source.data[source.idx(col, row)];
                    for channel in 0..3 {
                        low[channel] = low[channel].min(neighbour[channel]);
                        high[channel] = high[channel].max(neighbour[channel]);
                    }
                }
            }
            for (i, weight) in taps {
                if weight > 0.0 {
                    let pixel = &mut output.data[i];
                    let gain = 0.5 * weight / norm;
                    for channel in 0..3 {
                        // Never introduce a new local extremum. Avoid a unit
                        // clamp, which would clip legitimate HDR highlights.
                        let value = pixel[channel] + error[channel] * gain;
                        pixel[channel] = value.max(low[channel]).min(high[channel]);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projection_reduces_error_at_a_bright_edge_without_clipping_hdr_or_changing_coverage() {
        let mut source = Image::filled(3, 1, [0.0, 0.0, 0.0, 1.0]);
        source.set(1, 0, [2.0, 1.0, 0.5, 1.0]);
        let mut output = Image::filled(6, 1, [0.25, 0.125, 0.0, 1.0]);
        output.set(2, 0, [1.0, 0.5, 0.25, 1.0]);
        output.set(3, 0, [1.0, 0.5, 0.25, 1.0]);
        let error = |image: &Image| {
            source
                .data
                .iter()
                .zip(image.data.chunks_exact(2))
                .map(|(p, taps)| (p[0] - 0.5 * (taps[0][0] + taps[1][0])).abs())
                .sum::<f32>()
        };
        let before = error(&output);
        refine(&source, &mut output);
        assert!(error(&output) < before);
        assert!(output.data[2][0] > 1.0);
        assert!(output.data.iter().all(|p| (0.0..=2.0).contains(&p[0]) && p[3] == 1.0));
        output.set(2, 0, [0.1, 0.0, 0.0, 0.5]);
        let edge = output.data[2..4].to_vec();
        refine(&source, &mut output);
        assert_eq!(output.data[2..4], edge);
    }
}
