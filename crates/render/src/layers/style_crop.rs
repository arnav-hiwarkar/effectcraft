//! Composite a small styled stack in the actual canvas, then restore its
//! backdrop. Only storage is cropped. Moving the transforms would change
//! inverse rounding, the minification filter and dissolve coordinates.
use super::{BlendMode, Image, Placement, StyledLayer, StyledPlacement, WarpOpts, color::PxRect, composite_warp_changed, styles};
use effectcraft_effects::Buf;
use effectcraft_raster::hash_noise;
use rayon::prelude::*;

pub(super) fn eligible(st: &StyledLayer, pl: &StyledPlacement, mode: BlendMode, rect: PxRect, canvas: &Image) -> bool {
    let pixels = u64::from(rect.x1 - rect.x0) * u64::from(rect.y1 - rect.y0);
    pixels > 0
        && pixels <= u64::from(canvas.width) * u64::from(canvas.height) / 2
        && !mode.is_stencil()
        && !matches!(mode, BlendMode::Dissolve | BlendMode::DancingDissolve)
        && st.passes.iter().all(|(_, b)| !b.mode.is_stencil())
        && pl.passes.iter().chain([&pl.body, &pl.content]).flat_map(|p| &p.matrices).all(|m| m.is_affine() && m.0.iter().flatten().all(|v| v.is_finite()))
}

fn copy_window(canvas: &Image, rect: PxRect, tile: &mut Image) {
    tile.rows_mut().for_each(|(j, row)| {
        let start = (rect.y0 as usize + j) * canvas.width as usize + rect.x0 as usize;
        row.copy_from_slice(&canvas.data[start..start + row.len()]);
    });
}

/// Stencils can clear outside the clip and are excluded. No property
/// evaluation while the canvas holds temporary pixels. Each pass uses
/// its original blend mode, with isolated bodies drawn in Normal.
pub(super) fn average(canvas: &mut Image, rect: PxRect, st: &StyledLayer, pl: &StyledPlacement, mode: BlendMode, isolate: bool, knockout: bool) -> Image {
    let (width, height) = (rect.x1 - rect.x0, rect.y1 - rect.y0);
    let (stride, left, top) = (canvas.width as usize, rect.x0 as usize, rect.y0 as usize);
    let cols = left..rect.x1 as usize;
    let rows = top * stride..rect.y1 as usize * stride;
    let mut saved = Image::new(width, height);
    copy_window(canvas, rect, &mut saved);
    let mut sum = (pl.samples > 1).then(|| Image::new(width, height));
    let beside = st.passes.iter().any(|(_, b)| b.coverage == styles::PassCoverage::BodyGap);
    let mut shares = beside.then(|| (Image::new(width, height), Image::new(width, height)));
    let weight = 1.0 / pl.samples.max(1) as f32;
    let clip = Some(rect.to_rect());
    for i in 0..pl.samples.max(1) {
        let warp = |dst: &mut Image, buf: &Buf, at: &Placement, mode| {
            let opts = WarpOpts { sampling: at.sampling, opacity: 1.0, mode, seed: at.seed, clip };
            composite_warp_changed(dst, &buf.img, &at.matrices[i], &opts, None);
        };
        if isolate || knockout {
            super::clear_rect(canvas, rect);
        }
        if knockout && !isolate {
            // The canvas is the knockout mask until the saved backdrop is
            // scaled back into it. Isolated layers have no backdrop to punch.
            warp(canvas, &st.content, &pl.content, BlendMode::Normal);
            canvas.data[rows.clone()].par_chunks_mut(stride).zip(saved.data.par_chunks(width as usize)).for_each(|(row, below)| {
                for (mask, p) in row[cols.clone()].iter_mut().zip(below) {
                    let keep = 1.0 - mask[3].clamp(0.0, 1.0);
                    *mask = p.map(|c| c * keep);
                }
            });
        }
        let mut beside = None;
        for ((buf, blend), at) in st.passes.iter().zip(&pl.passes) {
            match blend.coverage {
                styles::PassCoverage::Own => warp(canvas, buf, at, blend.mode),
                styles::PassCoverage::BodyGap => beside = Some((buf, at, blend.mode)),
            }
        }
        let body_mode = if isolate { BlendMode::Normal } else { mode };
        if let (Some((buf, at, ring_mode)), Some((below, body))) = (beside, shares.as_mut()) {
            // Body and ring each blend against the backdrop after the
            // exterior passes. Their shared seam never blends serially.
            copy_window(canvas, rect, below);
            super::clear_rect(canvas, rect);
            warp(canvas, &st.body, &pl.body, BlendMode::Normal);
            copy_window(canvas, rect, body);
            super::clear_rect(canvas, rect);
            warp(canvas, buf, at, BlendMode::Normal);
            canvas.data[rows.clone()]
                .par_chunks_mut(stride)
                .zip(below.data.par_chunks(width as usize))
                .zip(body.data.par_chunks(width as usize))
                .enumerate()
                .for_each(|(y, ((row, below), body))| {
                    for (x, ring) in row[cols.clone()].iter_mut().enumerate() {
                        *ring = if body[x][3] <= 0.0 && ring[3] <= 0.0 {
                            below[x]
                        } else {
                            let noise = hash_noise(rect.x0 + x as u32, rect.y0 + y as u32, pl.body.seed);
                            styles::blend_beside_pixel(body_mode, ring_mode, below[x], body[x], *ring, noise)
                        };
                    }
                });
        } else {
            warp(canvas, &st.body, &pl.body, body_mode);
        }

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
