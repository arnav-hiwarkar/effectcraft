//! `sampleImage`: read a layer's rendered pixels from an expression.
//!
//! The layer is rendered at full resolution through the renderer that is evaluating the
//! expression (its footage source; [`EvalCtx::footage`]): source → masks → effects for
//! `postEffect = true`, the bare source otherwise. Points and radii use layer space. Post-effect
//! shape queries map to the placed composition pixels. Different points in a single expression
//! evaluation share a render. The source files a sampled render reads are kept with its buffer and
//! noted in the evaluating render's log ([`EvalCtx::reads`]) on every use, so a frame whose
//! expressions sample footage lists that footage too (#3184).

use std::cell::RefCell;
use std::sync::Arc;

use effectcraft_geom::{Mat3, vec2};
use effectcraft_project::{ItemId, Layer, LayerId};
use effectcraft_render::reads::{ReadFiles, ReadLog};
use effectcraft_render::{EvalCtx, NoFootage, RenderOpts, Renderer, SolidGrid};
use effectcraft_time::Tick;

/// A rendered layer buffer: straight-from-the-renderer premultiplied pixels with the layer
/// space → buffer pixel mapping.
#[derive(Clone)]
struct Sampled {
    // Keep the renderer's allocation, including for a post-effect sample
    // of a shared layer. A tiny query must not clone the full image.
    buf: Arc<effectcraft_effects::Buf>,
    /// Local sampling-grid pixels → the processed buffer's pixels. Shape effects are
    /// evaluated after placement, while sampleImage points still use layer coordinates.
    mapping: Mat3,
}

type Key = (ItemId, LayerId, Tick, bool);

/// One script evaluation, including its re-runs for pending reads. Only that scope fixes
/// the project, host, footage source and collapsed instance. Even the same layer at the
/// same address and time can depend on an edited sibling in the next evaluation.
#[derive(Default)]
pub(crate) struct Samples {
    kept: Vec<(Key, Sampled, ReadFiles)>,
    pixels: usize,
}

thread_local! {
    /// Nested sampleImage renders (a sampled layer whose expressions sample again).
    static DEPTH: RefCell<usize> = const { RefCell::new(0) };
}

/// Run `f` as an independent top-level read: the nested-sample depth starts
/// at zero whatever sampling the caller is inside, and the caller's depth is
/// restored afterwards (including on panic). Test-only, so production reads
/// cannot use it to escape the depth limit.
#[cfg(test)]
pub(crate) fn apart<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(usize);
    impl Drop for Restore {
        fn drop(&mut self) {
            DEPTH.with(|d| *d.borrow_mut() = self.0);
        }
    }
    let _restore = Restore(DEPTH.with(|d| std::mem::replace(&mut *d.borrow_mut(), 0)));
    f()
}

const MAX_CACHE: usize = 32;
// One 4096 × 2304 float RGBA buffer, or several smaller ones, per active evaluation.
const MAX_PIXELS: usize = 4096 * 2304;
const MAX_DEPTH: usize = 2;

impl Samples {
    fn render(&mut self, ctx: EvalCtx, comp: ItemId, layer: &Layer, post: bool, t: Tick) -> Option<Sampled> {
        let depth = DEPTH.with(|d| *d.borrow());
        if depth >= MAX_DEPTH {
            return None;
        }
        let key = (comp, layer.id, t, post);
        let note = |files: &ReadFiles| {
            if let Some(log) = ctx.reads {
                log.note_all(files);
            }
        };
        if let Some((_, hit, files)) = self.kept.iter().rev().find(|(k, _, _)| *k == key) {
            note(files);
            return Some(hit.clone());
        }
        DEPTH.with(|d| *d.borrow_mut() += 1);
        struct Pop;
        impl Drop for Pop {
            fn drop(&mut self) {
                DEPTH.with(|d| *d.borrow_mut() -= 1);
            }
        }
        let _pop = Pop;
        let footage: &dyn effectcraft_render::FootageSource = ctx.footage.unwrap_or(&NoFootage);
        let log = ReadLog::new();
        let mut r = Renderer::new(ctx.project, footage, RenderOpts { motion_blur: false, ..Default::default() });
        r.expr = ctx.expr;
        r.reads = Some(&log);
        let mut ectx = r.eval_ctx(comp, t)?;
        // Match Resolver::ctx_at. Overrides apply only inside their own composition.
        if comp == ctx.comp_id {
            ectx.property_overrides = ctx.property_overrides;
            ectx.media_overrides = ctx.media_overrides;
        }
        let out = if post {
            r.layer_content(&ectx, layer).map(|b| {
                let mapping = if ectx.effects_in_comp(layer) {
                    Mat3::translate(vec2(b.offset[0], b.offset[1]))
                        * Mat3::scale(vec2(b.scale, b.scale))
                        * ectx.layer_to_comp(layer).0
                        * Mat3::scale(vec2(1.0 / b.scale, 1.0 / b.scale))
                        * Mat3::translate(vec2(-b.offset[0], -b.offset[1]))
                } else {
                    Mat3::IDENTITY
                };
                Sampled { buf: b, mapping }
            })
        } else {
            r.layer_source(&ectx, layer).map(|b| Sampled { buf: Arc::new(b), mapping: Mat3::IDENTITY })
        };
        let files = log.into_files();
        note(&files);
        let out = out?;
        let pixels = out.buf.img.data.capacity();
        if pixels <= MAX_PIXELS && files.is_complete() && !files.is_partial() {
            if self.kept.len() >= MAX_CACHE || self.pixels > MAX_PIXELS - pixels {
                self.kept.clear();
                self.pixels = 0;
            }
            self.pixels += pixels;
            self.kept.push((key, out.clone(), files));
        }
        Some(out)
    }

    /// The average straight RGBA of a box in layer pixels. Transparent outside the layer.
    pub(crate) fn sample_image(
        &mut self,
        ctx: EvalCtx,
        comp: ItemId,
        layer: &Layer,
        (point, radius): ([f64; 2], [f64; 2]),
        post: bool,
        t: f64,
    ) -> Option<[f32; 4]> {
        if !layer.source.is_av() {
            return Some([0.0; 4]);
        }
        let Some(b) = self.render(ctx, comp, layer, post, Tick::from_seconds_f64(t)) else { return Some([0.0; 4]) };
        let [x0, x1, y0, y1] = bounds(b.buf.to_px(point), radius, b.buf.scale);
        let mut acc = [0.0f64; 4];
        let mut n = 0.0;
        for y in y0..=y1 {
            for x in x0..=x1 {
                let mapped = b.mapping.apply(vec2(x as f64 + 0.5, y as f64 + 0.5));
                let p = b.buf.img.get(mapped.x.floor() as i64, mapped.y.floor() as i64);
                for k in 0..4 {
                    acc[k] += p[k] as f64;
                }
                n += 1.0;
            }
        }
        Some(straight(acc, n))
    }
}

/// Inclusive sample bounds. Apply the work cap before clipping to the grid:
/// transparent samples outside the source still count in the denominator.
fn bounds((cx, cy): (f64, f64), radius: [f64; 2], scale: f64) -> [i64; 4] {
    let (rx, ry) = (radius[0].abs() * scale, radius[1].abs() * scale);
    // Pixels whose centres (at +0.5) fall in the box; at least the one under the point.
    let (x0, x1, y0, y1) = if rx < 0.5 && ry < 0.5 {
        let (px, py) = (cx.floor() as i64, cy.floor() as i64);
        (px, px, py, py)
    } else {
        let lo = |c: f64, r: f64| (c - r - 0.5).ceil() as i64;
        let hi = |c: f64, r: f64| (c + r - 0.5).floor() as i64;
        (lo(cx, rx), hi(cx, rx).max(lo(cx, rx)), lo(cy, ry), hi(cy, ry).max(lo(cy, ry)))
    };
    [x0, x1.min(x0.saturating_add(4096)), y0, y1.min(y0.saturating_add(4096))]
}

fn straight(acc: [f64; 4], n: f64) -> [f32; 4] {
    let a = acc[3] / n;
    if a <= 1e-9 {
        return [0.0; 4];
    }
    [(acc[0] / n / a) as f32, (acc[1] / n / a) as f32, (acc[2] / n / a) as f32, a as f32]
}

/// Only the export graph calls this, with the renderer's exact source grid.
/// These reads have no file dependencies and cannot enter another script.
pub(super) fn uniform(grid: &SolidGrid, layer: &Layer, point: [f64; 2], radius: [f64; 2], post: bool) -> Option<[f32; 4]> {
    if DEPTH.with_borrow(|d| *d >= MAX_DEPTH) || !grid.pixel.iter().all(|v| v.is_finite()) {
        return None;
    }
    if post && (!layer.masks()?.children.is_empty() || !layer.effects()?.children.is_empty()) {
        return None;
    }
    let centre = (point[0] * grid.scale, point[1] * grid.scale);
    let [x0, x1, y0, y1] = bounds(centre, radius, grid.scale);
    let inside = |lo: i64, hi: i64, size: u32| {
        let lo = lo.max(0);
        let hi = hi.min(i64::from(size) - 1);
        if hi < lo { 0 } else { hi - lo + 1 }
    };
    let covered = (inside(x0, x1, grid.width) * inside(y0, y1, grid.height)) as f64;
    let n = ((x1 - x0 + 1) * (y1 - y0 + 1)) as f64;
    // Every partial sum of one f32 repeated at most 4097² times fits in
    // 24 + 25 bits of precision. Preserve the accumulator's positive zero.
    let acc = grid.pixel.map(|v| if v == 0.0 { 0.0 } else { f64::from(v) * covered });
    Some(straight(acc, n))
}
