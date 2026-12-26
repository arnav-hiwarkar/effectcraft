//! Screen-space coverage for Classic 3D. A 2D provider has the same
//! landing as in the flat compositor, regardless of its consumer's depth.
use std::sync::{Arc, OnceLock};

use effectcraft_color::BlendMode;
use effectcraft_project::{Layer, MatteKind};
use effectcraft_raster::Image;
use rayon::prelude::*;

use super::{composite, prepare_all, scene_lights};
use crate::layers::matte_factor;
use crate::{EvalCtx, Renderer};

pub(super) enum ScreenMatte {
    Full(Arc<Vec<f32>>),
    Window {
        x: usize,
        y: usize,
        width: usize,
        height: usize,
        values: Vec<f32>,
        outside: f32,
        expanded: OnceLock<Arc<Vec<f32>>>,
    },
}

impl ScreenMatte {
    fn from_landing(img: Image, x: u32, y: u32, kind: MatteKind, out: (u32, u32)) -> Self {
        let values = img.data.par_iter().map(|&q| matte_factor(q, kind)).collect();
        if (img.width, img.height) == out {
            return Self::Full(Arc::new(values));
        }
        Self::Window {
            x: x as usize,
            y: y as usize,
            width: img.width as usize,
            height: img.height as usize,
            values,
            outside: matte_factor([0.0; 4], kind),
            expanded: OnceLock::new(),
        }
    }

    #[inline]
    pub(super) fn factor(&self, col: usize, row: usize, stride: usize) -> f32 {
        match self {
            Self::Full(values) => values[row * stride + col],
            Self::Window { x, y, width, height, values, outside, .. } => {
                let (u, v) = (col.wrapping_sub(*x), row.wrapping_sub(*y));
                if u < *width && v < *height { values[v * *width + u] } else { *outside }
            }
        }
    }

    /// The accelerator still takes a dense array. Materialize it only for
    /// that caller, once even when a layer yields several planes.
    pub(super) fn dense(&self, out: (u32, u32)) -> Arc<Vec<f32>> {
        match self {
            Self::Full(values) => values.clone(),
            Self::Window { x, y, width, values, outside, expanded, .. } => expanded
                .get_or_init(|| {
                    let stride = out.0 as usize;
                    let mut full = vec![*outside; stride * out.1 as usize];
                    if *width > 0 {
                        for (j, src) in values.chunks_exact(*width).enumerate() {
                            let start = (*y + j) * stride + *x;
                            full[start..start + *width].copy_from_slice(src);
                        }
                    }
                    Arc::new(full)
                })
                .clone(),
        }
    }
}

pub(super) fn matte_for(r: &Renderer, ctx: &EvalCtx, layer: &Layer, out: (u32, u32)) -> Option<Arc<ScreenMatte>> {
    let tm = layer.track_matte?;
    let m = ctx.comp.layer(tm.layer).filter(|m| m.id != layer.id)?;
    let (img, x, y) = if !m.is_3d() {
        let (landing, _) = r.placed_matte(ctx, m, out);
        let rect = landing.rect();
        (landing.image, rect.x0, rect.y0)
    } else if m.is_active_at(ctx.time) {
        // A projected provider still needs its own camera and lighting.
        let mut solo = m.clone();
        solo.track_matte = None;
        solo.preserve_transparency = false;
        solo.blend_mode = BlendMode::Normal;
        let its = prepare_all(r, ctx, &solo, 0, out, true, None);
        if its.is_empty() {
            (Image::new(0, 0), 0, 0)
        } else {
            let mut img = Image::new(out.0, out.1);
            let lights = scene_lights(ctx);
            composite(&mut img, &its, &lights, &[], m.id.0 as u32);
            (img, 0, 0)
        }
    } else {
        (Image::new(0, 0), 0, 0)
    };
    Some(Arc::new(ScreenMatte::from_landing(img, x, y, tm.kind, out)))
}
