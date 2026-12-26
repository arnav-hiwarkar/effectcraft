//! RUST_LOG=warn,nested_body=trace observes plain precomp draws. A row describes work
//! performed, even if the export later fails. Never use observations to serve pixels.

use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use super::{Backend, Buf, EvalCtx, ItemId, Layer, LayerSource, Quality, Renderer, Tick, cache};

impl Renderer<'_> {
    pub(super) fn trace_nested_bodies(&self) -> bool {
        log::log_enabled!(target: "nested_body", log::Level::Trace)
            && self.depth == 0
            && self.job.is_some()
            && self.vector_failure.is_some()
            && self.opts.backend == Backend::Cpu
            && self.accel.is_none()
            && self.profile.is_none()
            && self.clip.is_none()
            && self.part.is_none()
            && self.opts.roi.is_none()
    }

    pub(super) fn trace_wrapper(&self, ctx: &EvalCtx, layer: &Layer) -> bool {
        matches!(layer.source, LayerSource::Comp { .. })
            && self.independent_2d(ctx, layer)
            && self.quality(layer) != Quality::Wireframe
            && !layer.switches.adjustment
            && !layer.switches.collapse
            && !layer.switches.motion_blur
            && !layer.preserve_transparency
            && layer.track_matte.is_none()
            && layer.layer_styles().is_none()
            && layer.masks().is_none_or(|m| m.children.is_empty())
            && layer.effects().is_none_or(|fx| fx.children.is_empty())
            && layer.props.get("timeRemap").is_none()
            && !cache::has_expression(&layer.props)
    }
}

// A single synchronous layer draw. Nested renderers clear the observer.
#[derive(Default)]
pub(super) struct Observation {
    source: OnceLock<Source>,
    quantize: OnceLock<(usize, Duration)>,
}

enum Source {
    ContentHit,
    Unwrapped(bool),
    Copy { key: u64, hit: bool, source: Weak<Buf>, bytes: usize, elapsed: Duration },
}

pub(super) struct Previous {
    index: usize,
    item: ItemId,
    time: Tick,
    quality: Quality,
    key: u64,
    source: Weak<Buf>,
}

impl Observation {
    pub(super) fn content_hit(&self) {
        let _ = self.source.set(Source::ContentHit);
    }

    pub(super) fn unwrapped(&self, hit: bool) {
        let _ = self.source.set(Source::Unwrapped(hit));
    }

    pub(super) fn cloned(&self, key: u64, hit: bool, buf: &Arc<Buf>, elapsed: Duration) {
        let bytes = std::mem::size_of_val(buf.img.data.as_slice());
        let _ = self.source.set(Source::Copy { key, hit, source: Arc::downgrade(buf), bytes, elapsed });
    }

    pub(super) fn quantized(&self, pixels: usize, elapsed: Duration) {
        let _ = self.quantize.set((pixels, elapsed));
    }

    pub(super) fn report(self, r: &Renderer, ctx: &EvalCtx, layer: &Layer, index: usize, previous: Option<Previous>) -> Option<Previous> {
        let LayerSource::Comp { item } = layer.source else { return None };
        let (pixels, quantize) = self.quantize.into_inner().unwrap_or_default();
        let incomplete = r.partial.is_some_and(|p| p.load(std::sync::atomic::Ordering::Relaxed)) || r.vector_failure.is_some_and(|f| f.get().is_some());
        let mut next = None;
        let mut adjacent = false;
        let (path, bytes, clone_ns) = match self.source.into_inner() {
            Some(Source::ContentHit) => ("content_hit", 0, 0),
            Some(Source::Unwrapped(hit)) => (if hit { "unwrap_hit" } else { "unwrap_miss" }, 0, 0),
            Some(Source::Copy { key, hit, source, bytes, elapsed }) => {
                let time = ctx.nested_time(layer);
                let quality = r.quality(layer);
                // A miss can lose a publication race. Only count subsequent real hits.
                if !incomplete {
                    adjacent = hit && previous.is_some_and(|p| {
                        p.index + 1 == index && p.item == item && p.time == time && p.quality == quality && p.key == key && p.source.ptr_eq(&source)
                    });
                    next = Some(Previous { index, item, time, quality, key, source });
                }
                (if hit { "source_hit" } else { "source_miss" }, bytes, elapsed.as_nanos())
            }
            None => ("other", 0, 0),
        };
        log::trace!(target: "nested_body",
            "job={:?} comp={} tick={} index={index} item={} path={path} incomplete={incomplete} adjacent={adjacent} \
             clone_bytes={bytes} clone_ns={clone_ns} quantize_px={pixels} quantize_ns={}",
            r.job, ctx.comp_id.0, ctx.time.0, item.0, quantize.as_nanos());
        next
    }
}
