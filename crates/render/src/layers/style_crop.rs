//! Composite a small styled stack in the actual canvas, then restore its
//! backdrop. Only storage is cropped. Moving the transforms would change
//! inverse rounding, the minification filter and dissolve coordinates.
use super::{BlendMode, Image, Placement, StyledLayer, StyledPlacement, WarpOpts, color::PxRect, composite_warp_changed, styles};
use effectcraft_effects::Buf;
use rayon::prelude::*;

pub(super) fn eligible(st: &StyledLayer, pl: &StyledPlacement, mode: BlendMode, rect: PxRect, canvas: &Image) -> bool {
    let pixels = u64::from(rect.x1 - rect.x0) * u64::from(rect.y1 - rect.y0);
    pixels > 0
        && pixels <= u64::from(canvas.width) * u64::from(canvas.height) / 2
        && !mode.is_stencil()
        && !matches!(mode, BlendMode::Dissolve | BlendMode::DancingDissolve)
        && st.passes.iter().all(|(_, b)| b.coverage == styles::PassCoverage::Own && !b.mode.is_stencil())
        && pl.passes.iter().chain([&pl.body]).flat_map(|p| &p.matrices).all(|m| m.is_affine() && m.0.iter().flatten().all(|v| v.is_finite()))
}

/// Caller excludes stencils (which can clear outside the clip), outside
/// stroke shares, and knockout. No evaluation or external calls while the
/// canvas holds temporary pixels. Each pass uses its original blend mode.
pub(super) fn average(canvas: &mut Image, rect: PxRect, st: &StyledLayer, pl: &StyledPlacement, mode: BlendMode, isolate: bool) -> Image {
    let (width, height) = (rect.x1 - rect.x0, rect.y1 - rect.y0);
    let (stride, left, top) = (canvas.width as usize, rect.x0 as usize, rect.y0 as usize);
    let cols = left..rect.x1 as usize;
    let rows = top * stride..rect.y1 as usize * stride;
    let mut saved = Image::new(width, height);
    saved.rows_mut().for_each(|(j, row)| {
        let start = (top + j) * stride + left;
        row.copy_from_slice(&canvas.data[start..start + row.len()]);
    });
    let mut sum = (pl.samples > 1).then(|| Image::new(width, height));
    let weight = 1.0 / pl.samples.max(1) as f32;
    let clip = Some(rect.to_rect());
    for i in 0..pl.samples.max(1) {
        if isolate {
            super::clear_rect(canvas, rect);
        }
        let mut warp = |buf: &Buf, at: &Placement, mode| {
            let opts = WarpOpts { sampling: at.sampling, opacity: 1.0, mode, seed: at.seed, clip };
            composite_warp_changed(canvas, &buf.img, &at.matrices[i], &opts, None);
        };
        for ((buf, blend), at) in st.passes.iter().zip(&pl.passes) {
            warp(buf, at, blend.mode);
        }
        warp(&st.body, &pl.body, if isolate { BlendMode::Normal } else { mode });

        let drawn = canvas.data[rows.clone()].par_chunks_mut(stride);
        if let Some(sum) = &mut sum {
            drawn.zip(saved.data.par_chunks(width as usize)).zip(sum.data.par_chunks_mut(width as usize)).for_each(|((row, below), acc)| {
                let span = &mut row[cols.clone()];
                // Same order and weight as average_samples, including the
                // backdrop on samples where the layer misses this pixel.
                for (a, p) in acc.iter_mut().zip(span.iter()) {
                    for c in 0..4 {
                        a[c] += p[c] * weight;
                    }
                }
                span.copy_from_slice(below);
            });
        } else {
            drawn.zip(saved.data.par_chunks_mut(width as usize)).for_each(|(row, below)| row[cols.clone()].swap_with_slice(below));
        }
    }
    sum.unwrap_or(saved)
}
