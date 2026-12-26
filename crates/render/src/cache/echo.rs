//! Overlapping Echo windows ask for the same processed input repeatedly.
//! Keep the actual image and placement together, never a predicted rectangle.

use std::hash::Hash;
use std::sync::Arc;

use effectcraft_effects::Buf;
use effectcraft_project::{FrameBlend, GroupKind, Layer, LayerSource};

use super::{KeyHasher, KeyState, hash_debug, has_expression};
use crate::{EvalCtx, Renderer};

impl Renderer<'_> {
    /// Set a number unique to this immutable export within the layer cache.
    /// The original project reference follows nested draws, including those
    /// where ordinary media caching has to be disabled.
    pub fn set_generated_echo_job(&mut self, number: u64) {
        self.echo_job = Some((number, self.project));
    }

    /// Called after mapping the requested layer time to a composition tick.
    pub(crate) fn temporal_input(&self, ctx: &EvalCtx, layer: &Layer, effects: usize) -> Option<Arc<Buf>> {
        let Some((key, canvas)) = self.echo_prefix(ctx, layer, effects) else {
            return self.layer_input(ctx, layer, effects);
        };
        // Job entries only live in RAM. Do not issue a persistent lookup on
        // every new time or hold the cache lock across another effect call.
        let cache = self.cache?;
        if let Some((buf, files)) = cache.kept(key, true) {
            if let Some(log) = self.reads {
                log.note_all(&files);
            }
            return Some(buf);
        }
        let (input, files) = self.recorded(Some(key), |r| r.layer_input(ctx, layer, effects));
        let input = input?;
        let area = input.img.data.len();
        if area > canvas / 2 || !cache.keeps(area) || !files.is_complete() || !files.is_empty() || files.object_matte_mismatch() {
            return Some(input);
        }
        self.note_unkeyed();
        Some(self.keep(Some(key), input, &self.unkeyed(&files)).0)
    }

    fn echo_prefix(&self, ctx: &EvalCtx, layer: &Layer, effects: usize) -> Option<(u64, usize)> {
        let LayerSource::Comp { item } = layer.source else { return None };
        // A nested Essential Properties instance can replace the project
        // without changing the composition ID or time. Require the same
        // snapshot at every depth. Legacy callers only certify a direct read.
        let job = match self.echo_job {
            Some((number, snapshot)) if std::ptr::eq(snapshot, self.project) => number,
            None if self.depth == 1 => self.job?,
            _ => return None,
        };
        if !std::ptr::eq(self.project, ctx.project)
            || self.partial.is_some_and(|p| p.load(std::sync::atomic::Ordering::Relaxed))
            || !self.compacts(ctx, layer)
            || self.active_accel().is_some()
            || self.profile.is_some()
            || !ctx.property_overrides.is_empty()
            || !ctx.media_overrides.is_empty()
            || !std::ptr::eq(self.project.comp(ctx.comp_id)?, ctx.comp)
            || !std::ptr::eq(ctx.comp.layer(layer.id)?, layer)
            || self.proxy_for(item).is_some()
            || crate::fx_host::has_essential_overrides(layer)
            || has_expression(&layer.props)
        {
            return None;
        }
        let cache = self.cache_to_keep()?;
        let blend = crate::frames::frame_blend_mode(ctx, layer);
        if blend == FrameBlend::PixelMotion {
            return None;
        }
        let stack = layer.effects()?;
        let reader = stack.groups().nth(effects)?;
        if !matches!(&reader.kind, GroupKind::Effect { effect } if effect == "ec.time.echo") {
            return None;
        }
        let mut processed = false;
        for group in stack.groups().take(effects).filter(|g| g.enabled) {
            let GroupKind::Effect { effect } = &group.kind else { return None };
            if !matches!(effect.as_str(), "ec.blur.gaussian" | "ec.blur.fastbox" | "ec.time.echo") {
                return None;
            }
            processed = true;
        }
        let inner = self.project.comp(item)?;
        let scale = if inner.preserve_resolution { self.opts.scale.max(1.0) } else { self.opts.scale };
        let (w, h) = crate::frame_size(inner.width, inner.height, scale);
        let canvas = (w as usize).saturating_mul(h as usize);
        // First-effect Echo normally shares the nested picture. That lookup
        // requires a media job, no frame blending and room for the *whole*
        // canvas. Only fill these known misses, without a second held-key walk.
        if !processed && self.job.is_some() && blend == FrameBlend::Off && cache.keeps(canvas) {
            return None;
        }
        if !inner.layers.iter().all(|l| {
            matches!(l.source, LayerSource::Shape | LayerSource::Solid { .. } | LayerSource::Null)
                && !l.is_3d()
                && !has_expression(&l.props)
                && !l.effects().is_some_and(|fx| fx.groups().any(|g| g.enabled))
        }) {
            return None;
        }
        // Even the same source time can have a different blur radius or
        // preceding Echo history. Use the original, unrounded composition tick.
        let mut key = KeyHasher::start();
        "echo-prefix-v1".hash(&mut key);
        job.hash(&mut key);
        ctx.comp_id.hash(&mut key);
        layer.id.hash(&mut key);
        ctx.time.0.hash(&mut key);
        effects.hash(&mut key);
        // Recursion limits affect how much history a deeper effect can read.
        self.depth.hash(&mut key);
        self.nested_look().hash(&mut key);
        self.software_preview.hash(&mut key);
        hash_debug(&mut key, &self.opts);
        Some((key.key(), canvas))
    }
}
