//! Pictures of nested comps kept for the frames of one job (an export) that show them again: a
//! precomp that holds still, one nested several times, one whose frames an effect reads again.
//!
//! [`Renderer::held_key`] tells such a picture from the others of an unchanged project only, so
//! its key carries the job's number and what is made of it stays in memory.

use std::collections::HashMap;
use std::sync::Arc;

use effectcraft_effects::Buf;
use effectcraft_project::{FrameBlend, GroupKind, ItemId, ItemKind, Layer, LayerId, LayerSource, Quality};
use effectcraft_time::Tick;

use super::held::may_read_time;
use super::{EffectScope, Sources, derive, history_unkeyable, key_any, reads_other_times};
use crate::Renderer;
use crate::eval::EvalCtx;

/// Other layers of the same comp looked at for one that shows the same time of it.
const MAX_TWINS: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq)]
enum PictureUse {
    Whole,
    PlanCompact,
    ReadCompact,
}

// Mask feather can be rasterised on a coarse grid whose step and phase
// depend on the original canvas. Trim masked layers only after masks::apply.
fn trim_before_masks(layer: &Layer) -> bool {
    layer.masks().is_none_or(|m| m.children.is_empty())
}

/// A precomp layer whose picture lands on whole pixels as it is: no masks, effects, styles, matte,
/// scaling or blur.
pub(super) struct Plain<'a> {
    pub sub: Renderer<'a>,
    pub item: ItemId,
    pub time: Tick,
    /// Where the picture's corner lands (canvas pixels), and its size.
    pub at: (i64, i64),
    size: (u32, u32),
}

impl<'a> Renderer<'a> {
    pub(super) fn plain_nested(&self, ctx: &EvalCtx, layer: &Layer) -> Option<Plain<'a>> {
        let masked = layer.masks().is_some_and(|m| !m.children.is_empty());
        if !matches!(layer.source, LayerSource::Comp { .. })
            || layer.is_3d()
            || layer.switches.collapse
            || layer.track_matte.is_some()
            || masked
            || (layer.switches.effects && layer.effects().is_some_and(|fx| fx.groups().any(|g| g.enabled)))
            || crate::styles::active(ctx, layer)
        {
            return None;
        }
        let (sub, item, time, scale) = self.precomp_source(ctx, layer)?;
        let nc = self.project.comp(item)?;
        let size = crate::frame_size(nc.width, nc.height, scale);
        let buf = Buf { img: crate::Image { width: size.0, height: size.1, data: vec![] }, offset: [0.0; 2], scale };
        let placed = self.placement(ctx, layer, &buf);
        let [m] = placed.matrices.as_slice() else { return None };
        let k = &m.0;
        let whole = |v: f64| v == v.round() && v.abs() < 1e6;
        let as_it_is = m.is_affine() && k[0][0] == 1.0 && k[1][1] == 1.0 && k[0][1] == 0.0 && k[1][0] == 0.0 && whole(k[0][2]) && whole(k[1][2]);
        as_it_is.then(|| Plain { sub, item, time, at: (k[0][2] as i64, k[1][2] as i64), size })
    }

    /// This renderer for drawing `layer` where it is only drawn in part ([`Renderer::clip`]): the
    /// comp of a plainly placed precomp is then drawn in part too.
    pub(crate) fn for_part(&self, ctx: &EvalCtx, layer: &Layer) -> Renderer<'a> {
        let part = self.clip.and_then(|clip| {
            let p = self.plain_nested(ctx, layer)?;
            let inside = p.sub.ctx(p.item, self.project.comp(p.item)?, p.time);
            if !p.sub.visible_layers(&inside).iter().all(|l| p.sub.bounded(l)) {
                return None;
            }
            let on = |v: u32, by: i64, most: u32| (i64::from(v) - by).clamp(0, i64::from(most)) as u32;
            let (x0, x1) = (on(clip.x0, p.at.0, p.size.0), on(clip.x1, p.at.0, p.size.0));
            let (y0, y1) = (on(clip.y0, p.at.1, p.size.1), on(clip.y1, p.at.1, p.size.1));
            Some((layer.id, crate::color::PxRect { x0, y0, x1, y1 }))
        });
        Renderer { part, ..*self }
    }
}

impl Renderer<'_> {
    // A tolerated read failure must be retried. Inspect even hidden children:
    // a remap, shutter or Echo tap can expose a different set of layers.
    // Keep this bounded and reject further nesting rather than walking a graph.
    fn generated_nested(&self, ctx: &EvalCtx, layer: &Layer) -> bool {
        let LayerSource::Comp { item } = layer.source else { return false };
        let Some(c) = self.project.comp(item) else { return false };
        let local = |l: &Layer| {
            !l.is_3d()
                && !l.switches.collapse
                && !l.switches.adjustment
                && l.layer_styles().is_none()
                && !l.props.any_prop(&mut |p| p.has_expression())
                && l.effects().is_none_or(|fx| {
                    fx.groups().all(|g| {
                        matches!(&g.kind, GroupKind::Effect { effect } if matches!(effect.as_str(), "ec.blur.gaussian" | "ec.blur.fastbox" | "ec.time.echo"))
                    })
                })
        };
        self.independent_2d(ctx, layer)
            && c.essential.is_none()
            && c.layers.len() <= 128
            && self.project.item(item).is_some_and(|i| i.proxy.is_none())
            && local(layer)
            && c.layers.iter().all(|l| {
                local(l)
                    && match l.source {
                        LayerSource::Solid { item } => self.project.item(item).is_some_and(|i| i.proxy.is_none() && matches!(i.kind, ItemKind::Solid(_))),
                        LayerSource::Shape | LayerSource::Null => true,
                        _ => false,
                    }
            })
    }

    /// The key of the picture precomp layer `layer` takes from its comp, whether or not it is
    /// worth keeping. `None`: not known, or an accelerator draws nested comps its own way.
    fn nested_picture(&self, ctx: &EvalCtx, layer: &Layer) -> Option<u64> {
        self.picture_key(ctx, layer, PictureUse::Whole)
    }

    // Only compact inputs and processed remaps can retain a blended result.
    // Other users (including direct placement) require a single picture.
    fn picture_key(&self, ctx: &EvalCtx, layer: &Layer, usage: PictureUse) -> Option<u64> {
        let job = self.job.or_else(|| {
            let job = self.generated_nested_job?;
            self.generated_nested(ctx, layer).then_some(job)
        })?;
        if self.cache.is_none() || self.active_accel().is_some() || layer.props.get("timeRemap").is_some_and(|p| p.has_expression()) {
            return None;
        }
        let mode = crate::frames::frame_blend_mode(ctx, layer);
        if usage == PictureUse::Whole && mode != FrameBlend::Off {
            return None;
        }
        let (sub, item, t, scale) = self.precomp_sample(ctx, layer)?;
        let nc = self.project.comp(item)?;
        let (w, h) = crate::frame_size(nc.width, nc.height, scale);
        // Never schedule a separate draw on the assumption it will shrink. On
        // demand the trim is unknown, so require space for at least one pixel
        // and check the actual result before insertion.
        let pixels = if usage == PictureUse::ReadCompact { 1 } else { (w as usize).saturating_mul(h as usize) };
        if !self.cache?.keeps(pixels) {
            return None;
        }
        // Both complete inputs matter, even when one currently has empty bounds.
        // Motion estimation still runs on the full pair before the result is trimmed.
        let shown = if let Some((a, b, weight)) = crate::frames::nested_blend(t, nc.frame_rate, mode) {
            let method = u64::from(mode == FrameBlend::PixelMotion);
            let pair = [a.0 as u64, sub.held_key(item, a)?, b.0 as u64, sub.held_key(item, b)?, u64::from(weight.to_bits()), method];
            pair.into_iter().fold(0x626c_656e_6421, derive)
        } else {
            sub.held_key(item, t)?
        };
        // (what the picture depends on beside its comp and time, the same on every frame)
        let key = [job, item.0, scale.to_bits(), sub.nested_look(), sub.depth as u64].into_iter().fold(derive(shown, 0x6e65_7374), derive);
        Some(if usage == PictureUse::Whole { key } else { derive(key, 0x7219) })
    }

    /// Is `key`, a key of `layer` at the context time, also its key one frame earlier or later?
    fn stays(&self, ctx: &EvalCtx, layer: &Layer, key: u64, key_at: impl Fn(&EvalCtx) -> Option<u64>) -> bool {
        let frame = ctx.comp.frame_rate.frame_duration().0;
        [-frame, frame].into_iter().any(|d| {
            let at = ctx.at(Tick(ctx.time.0 + d));
            layer.is_active_at(at.time) && key_at(&at) == Some(key)
        })
    }

    /// The key to keep [`Renderer::source`] of precomp layer `layer` under, if it is wanted again.
    pub(crate) fn nested_source_key(&self, ctx: &EvalCtx, layer: &Layer) -> Option<u64> {
        let key = self.nested_picture(ctx, layer)?;
        let time = ctx.nested_time(layer);
        let twin = |l: &&Layer| l.id != layer.id && l.source == layer.source && l.is_active_at(ctx.time);
        let twins = ctx.comp.layers.iter().filter(twin).take(MAX_TWINS).filter(|l| {
            (self.job.is_some() || !l.props.get("timeRemap").is_some_and(|p| p.has_expression())) && ctx.nested_time(l) == time
        });
        let again = reads_other_times(layer, None)
            || self.stays(ctx, layer, key, |at| self.nested_picture(at, layer))
            || twins.into_iter().any(|l| self.nested_picture(ctx, l) == Some(key));
        again.then_some(key)
    }

    /// The key to keep precomp layer `layer` under with its masks and effects drawn, if it holds
    /// still.
    pub(crate) fn nested_content_key(&self, ctx: &EvalCtx, layer: &Layer) -> Option<u64> {
        if layer.switches.adjustment || may_read_time(layer) || history_unkeyable(layer, None) || !matches!(layer.source, LayerSource::Comp { .. }) {
            return None;
        }
        let key_at = |ctx: &EvalCtx| self.processed_picture_key(ctx, layer, self.nested_picture(ctx, layer)?);
        let key = key_at(ctx)?;
        self.stays(ctx, layer, key, key_at).then_some(key)
    }

    fn processed_picture_key(&self, ctx: &EvalCtx, layer: &Layer, picture: u64) -> Option<u64> {
        let source = Sources::Nested(picture);
        let key = key_any(ctx, layer, self.raster_scale(ctx, layer), self.opts.draft, self.mb_on(ctx, layer), source, EffectScope::All);
        self.content_key(ctx, layer, self.clipped_key(ctx, layer, key))
    }

    /// A short looping remap can revisit an expensive blur even when no
    /// adjacent frames match. Damage prediction still uses nested_content_key:
    /// a demand-only crop might be too large to keep after applying the blur.
    pub(crate) fn nested_draw_key(&self, ctx: &EvalCtx, layer: &Layer, planning: bool) -> Option<u64> {
        if let Some(key) = self.nested_content_key(ctx, layer) {
            return Some(key);
        }
        self.job.or(self.generated_nested_job)?;
        if !matches!(layer.source, LayerSource::Comp { .. })
            || !layer.switches.effects
            || layer.switches.collapse
            || !self.independent_2d(ctx, layer)
            || layer.props.get("timeRemap")?.keys.len() > 256
            || layer.props.any_prop(&mut |p| p.has_expression())
        {
            return None;
        }
        let mut effects = layer.effects()?.groups().filter(|g| g.enabled).peekable();
        effects.peek()?;
        if !effects.all(|g| matches!(&g.kind, GroupKind::Effect { effect } if matches!(effect.as_str(), "ec.blur.gaussian" | "ec.blur.fastbox")))
            || !self.trims(ctx, layer)
        {
            return None;
        }
        // Only probe remap values, never render the neighbours or assume a
        // rectangle from them. Source identity and effect values come from now.
        let time = ctx.nested_time(layer);
        let step = ctx.comp.frame_rate.frame_duration().0;
        let returns = [1_i64, -1, 2, -2].into_iter().any(|delta| {
            let Some(t) = step.checked_mul(delta).and_then(|dt| ctx.time.0.checked_add(dt)).map(Tick) else { return false };
            layer.is_active_at(t) && ctx.at(t).nested_time(layer) == time
        });
        if step <= 0 || !returns {
            return None;
        }
        let usage = if planning { PictureUse::PlanCompact } else { PictureUse::ReadCompact };
        let picture = self.picture_key(ctx, layer, usage)?;
        self.processed_picture_key(ctx, layer, derive(picture, time.0 as u64))
    }

    /// The precomp layers of `comp` that several of its frames at `times` show alike and that are
    /// not kept yet: each once, with a time to draw it at ([`Renderer::draw_nested`]). Frames
    /// drawn side by side don't wait for each other, so each would draw them.
    pub fn shared_nested(&self, comp: ItemId, times: &[Tick]) -> Vec<(Tick, LayerId)> {
        use rayon::prelude::*;
        let (Some(_), Some(cache), Some(c)) = (self.job.or(self.generated_nested_job), self.cache, self.project.comp(comp)) else { return vec![] };
        if times.is_empty() || self.active_accel().is_some() || !c.layers.iter().any(|l| matches!(l.source, LayerSource::Comp { .. })) {
            return vec![];
        }
        // Only precomp sources can yield either nested key. Choose the
        // candidates once, before asking any layer for animated values. The
        // generated-only proof inspects properties and overrides without sampling
        // them, so even the opacity of a declined candidate stays unevaluated.
        let context = self.ctx(comp, c, Tick::ZERO);
        let any_solo = c.any_solo();
        let candidate = |l: &&Layer| {
            matches!(l.source, LayerSource::Comp { .. })
                && self.includes_video(l, any_solo)
                && !l.switches.adjustment
                && self.quality(l) != Quality::Wireframe
                && !crate::fx_host::has_essential_overrides(l)
                && (self.job.is_some() || self.generated_nested(&context, l))
        };
        let candidates: Vec<_> = c.layers.iter().rev().filter(candidate).collect();
        if candidates.is_empty() {
            return vec![];
        }
        let shown = |t: &Tick| -> Vec<(u64, Tick, LayerId)> {
            let ctx = self.ctx(comp, c, *t);
            let drawn = |l: &&Layer| l.is_active_at(*t) && ctx.opacity(l) as f32 > 0.0 && self.collapsed(&ctx, l).is_none();
            let layers = candidates.iter().copied().filter(drawn);
            layers
                .filter_map(|l| {
                    let key = self.nested_draw_key(&ctx, l, true).or_else(|| {
                        if trim_before_masks(l) && self.compact_for(&ctx, l).is_some() {
                            self.picture_key(&ctx, l, PictureUse::PlanCompact)
                        } else {
                            self.nested_source_key(&ctx, l)
                        }
                    })?;
                    Some((key, *t, l.id))
                })
                .collect()
        };
        let mut wanted: HashMap<u64, u32> = HashMap::new();
        let shown: Vec<_> = times.par_iter().flat_map_iter(shown).collect();
        for (key, ..) in &shown {
            *wanted.entry(*key).or_default() += 1;
        }
        shown.into_iter().filter(|(key, ..)| wanted.remove(key).is_some_and(|n| n > 1) && !cache.settled(*key)).map(|(_, t, l)| (t, l)).collect()
    }

    /// Draw (and keep) a layer [`Renderer::shared_nested`] named.
    pub fn draw_nested(&self, comp: ItemId, (t, layer): (Tick, LayerId)) {
        if let Some(c) = self.project.comp(comp)
            && let Some(l) = c.layer(layer)
        {
            let ctx = self.ctx(comp, c, t);
            if self.nested_draw_key(&ctx, l, true).is_some() {
                self.content_buf(&ctx, l);
            } else if let LayerSource::Comp { item } = l.source {
                let r = Renderer { compact: self.compact_for(&ctx, l), ..*self };
                r.shared_for_job(r.nested_buf_key(&ctx, l), |r| r.nested_buf(&ctx, l, item));
            }
        }
    }

    /// A layer whose effects read it at other times has a picture for each of them: they are made
    /// without transparent margins where its effects allow it ([`Renderer::trims`]).
    pub(crate) fn compact_for(&self, ctx: &EvalCtx, layer: &Layer) -> Option<(ItemId, LayerId)> {
        (reads_other_times(layer, None) && self.trims(ctx, layer)).then_some((ctx.comp_id, layer.id))
    }

    pub(crate) fn compacts(&self, ctx: &EvalCtx, layer: &Layer) -> bool {
        self.compact == Some((ctx.comp_id, layer.id))
    }

    /// The key to keep [`Self::nested_buf`] under.
    pub(crate) fn nested_buf_key(&self, ctx: &EvalCtx, layer: &Layer) -> Option<u64> {
        if self.compacts(ctx, layer) && trim_before_masks(layer) {
            // compact_for already established a temporal reader. No twin/hold probe needed.
            return self.picture_key(ctx, layer, PictureUse::ReadCompact);
        }
        self.nested_source_key(ctx, layer)
    }

    /// [`Renderer::nested_source`], as [`Renderer::compact`] says.
    pub(crate) fn nested_buf(&self, ctx: &EvalCtx, layer: &Layer, item: ItemId) -> Option<Buf> {
        let mut buf = self.nested_source(ctx, layer, item)?;
        if self.compacts(ctx, layer) && trim_before_masks(layer) {
            buf.trim();
        }
        Some(buf)
    }

    /// `make`'s buffer, kept under `key` ([`Renderer::nested_source_key`]) for the job.
    pub(crate) fn kept_for_job(&self, key: Option<u64>, make: impl FnOnce(&Renderer<'_>) -> Option<Buf>) -> Option<Buf> {
        if key.is_none() {
            return make(self);
        }
        let buf = self.shared_for_job(key, make)?;
        Some(Arc::try_unwrap(buf).unwrap_or_else(|kept| (*kept).clone()))
    }

    fn shared_for_job(&self, key: Option<u64>, make: impl FnOnce(&Renderer<'_>) -> Option<Buf>) -> Option<Arc<Buf>> {
        let buf = match self.cached(key) {
            Some((buf, _)) => buf,
            None => {
                let (buf, files) = Renderer { part: None, ..*self }.recorded(key, make);
                let buf = buf?;
                // Oversize compact reads were never speculative. Don't accumulate
                // a "too large" planner entry for every dense frame in a long movie.
                if self.compact.is_some() && self.cache.is_some_and(|cache| !cache.keeps(buf.img.data.len())) {
                    Arc::new(buf)
                } else {
                    self.keep(key, buf.into(), &self.unkeyed(&files)).0
                }
            }
        };
        self.note_unkeyed();
        Some(buf)
    }

    /// `files` of a buffer whose key holds within this job only: it is not stored on disk, and
    /// dropped with what is made of it when the job ends ([`super::LayerCache::forget_job`]).
    pub(crate) fn unkeyed(&self, files: &crate::reads::ReadFiles) -> Arc<crate::reads::ReadFiles> {
        let mut files = files.clone();
        files.mark_unkeyed();
        files.into()
    }

    /// What this render makes has such a buffer in it.
    pub(crate) fn note_unkeyed(&self) {
        if let Some(log) = self.reads {
            log.mark_unkeyed();
        }
    }
}
