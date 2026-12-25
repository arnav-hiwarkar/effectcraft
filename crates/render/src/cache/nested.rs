//! Pictures of nested comps kept for the frames of one job (an export) that show them again: a
//! precomp that holds still, one nested several times, one whose frames an effect reads again.
//!
//! [`Renderer::held_key`] tells such a picture from the others of an unchanged project only, so
//! its key carries the job's number and what is made of it stays in memory.

use std::collections::HashMap;

use effectcraft_effects::Buf;
use effectcraft_project::{ItemId, Layer, LayerId, LayerSource};
use effectcraft_time::Tick;

use super::{EffectScope, Sources, derive, history_unkeyable, key_any, reads_other_times};
use crate::Renderer;
use crate::eval::EvalCtx;

impl Renderer<'_> {
    /// The key of the picture precomp layer `layer` takes from its comp, whether or not it is
    /// worth keeping. `None`: not known, or an accelerator draws nested comps its own way.
    fn nested_picture(&self, ctx: &EvalCtx, layer: &Layer) -> Option<u64> {
        let job = self.job?;
        if self.cache.is_none() || self.active_accel().is_some() {
            return None;
        }
        let (sub, item, t, scale) = self.precomp_source(ctx, layer)?;
        let shown = sub.held_key(item, t)?;
        // (what the picture depends on beside its comp and time, the same on every frame)
        Some([job, item.0, scale.to_bits(), sub.nested_look(), sub.depth as u64].into_iter().fold(derive(shown, 0x6e65_7374), derive))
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
        let twin = |l: &&Layer| l.id != layer.id && l.source == layer.source && l.is_active_at(ctx.time);
        let again = reads_other_times(layer, None)
            || self.stays(ctx, layer, key, |at| self.nested_picture(at, layer))
            || ctx.comp.layers.iter().filter(twin).any(|l| self.nested_picture(ctx, l) == Some(key));
        again.then_some(key)
    }

    /// The key to keep precomp layer `layer` under with its masks and effects drawn, if it holds
    /// still.
    pub(crate) fn nested_content_key(&self, ctx: &EvalCtx, layer: &Layer) -> Option<u64> {
        if layer.switches.adjustment || history_unkeyable(layer, None) || !matches!(layer.source, LayerSource::Comp { .. }) {
            return None;
        }
        let key_at = |ctx: &EvalCtx| {
            let source = Sources::Nested(self.nested_picture(ctx, layer)?);
            let key = key_any(ctx, layer, self.raster_scale(ctx, layer), self.opts.draft, self.mb_on(ctx, layer), source, EffectScope::All);
            self.content_key(ctx, layer, self.clipped_key(ctx, layer, key))
        };
        let key = key_at(ctx)?;
        self.stays(ctx, layer, key, key_at).then_some(key)
    }

    /// The precomp layers of `comp` that several of its frames at `times` show alike and that are
    /// not kept yet: each once, with a time to draw it at ([`Renderer::draw_nested`]). Frames
    /// drawn side by side don't wait for each other, so each would draw them.
    pub fn shared_nested(&self, comp: ItemId, times: &[Tick]) -> Vec<(Tick, LayerId)> {
        use rayon::prelude::*;
        let (Some(_), Some(cache), Some(c)) = (self.job, self.cache, self.project.comp(comp)) else { return vec![] };
        if !c.layers.iter().any(|l| matches!(l.source, LayerSource::Comp { .. })) {
            return vec![];
        }
        let shown = |t: &Tick| -> Vec<(u64, Tick, LayerId)> {
            let ctx = self.ctx(comp, c, *t);
            let layers = self.visible_layers(&ctx).into_iter().filter(|l| ctx.opacity(l) > 0.0 && self.collapsed(&ctx, l).is_none());
            layers.filter_map(|l| Some((self.nested_content_key(&ctx, l).or_else(|| self.nested_source_key(&ctx, l))?, *t, l.id))).collect()
        };
        let mut wanted: HashMap<u64, u32> = HashMap::new();
        let shown: Vec<_> = times.par_iter().flat_map_iter(shown).collect();
        for (key, ..) in &shown {
            *wanted.entry(*key).or_default() += 1;
        }
        shown.into_iter().filter(|(key, ..)| wanted.remove(key).is_some_and(|n| n > 1) && !cache.holds(*key)).map(|(_, t, l)| (t, l)).collect()
    }

    /// Draw (and keep) a layer [`Renderer::shared_nested`] named.
    pub fn draw_nested(&self, comp: ItemId, (t, layer): (Tick, LayerId)) {
        if let Some(c) = self.project.comp(comp)
            && let Some(l) = c.layer(layer)
        {
            self.content_buf(&self.ctx(comp, c, t), l);
        }
    }

    /// `make`'s buffer, kept under `key` ([`Renderer::nested_source_key`]) for the job.
    pub(crate) fn kept_for_job(&self, key: Option<u64>, make: impl FnOnce(&Renderer<'_>) -> Option<Buf>) -> Option<Buf> {
        if key.is_none() {
            return make(self);
        }
        let buf = match self.cached(key) {
            Some((buf, _)) => buf,
            None => {
                let (buf, files) = self.recorded(key, make);
                self.keep(key, buf?.into(), &self.unkeyed(&files)).0
            }
        };
        self.note_unkeyed();
        Some(std::sync::Arc::try_unwrap(buf).unwrap_or_else(|kept| (*kept).clone()))
    }

    /// `files` of a buffer whose key holds within this job only: it is not stored on disk.
    pub(crate) fn unkeyed(&self, files: &crate::reads::ReadFiles) -> std::sync::Arc<crate::reads::ReadFiles> {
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
