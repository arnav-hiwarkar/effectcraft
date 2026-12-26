//! One placed shutter shared by consumers during a single composition draw.

use std::collections::HashSet;
use std::sync::{Arc, OnceLock, Weak};

use effectcraft_project::{Comp, LayerId};

use super::{BlendMode, Buf, EvalCtx, Image, Mat3, Placement, PlacementBlend, Renderer, color};

type Landing = (Arc<Image>, u32, u32, Option<[u32; 4]>);

#[derive(Default)]
pub(crate) struct SharedMatte {
    provider: OnceLock<Option<LayerId>>,
    entry: OnceLock<Box<Entry>>,
}

impl SharedMatte {
    fn accepts(&self, comp: &Comp, id: LayerId) -> bool {
        let provider = self.provider.get_or_init(|| {
            let mut seen = HashSet::new();
            comp.layers.iter().filter_map(|layer| layer.track_matte.map(|m| m.layer)).find(|&id| !seen.insert(id))
        });
        *provider == Some(id)
    }
}

struct Entry {
    source: Weak<Buf>,
    size: (u32, u32),
    clip: Option<color::PxRect>,
    window: Option<color::PxRect>,
    placement: Placement,
    opacity: f32,
    landing: Landing,
}

impl Entry {
    fn matches(&self, buf: &Arc<Buf>, size: (u32, u32), clip: Option<color::PxRect>, window: Option<color::PxRect>, pl: &Placement, opacity: f32) -> bool {
        let old = &self.placement;
        let bits = |m: &Mat3| m.0.map(|row| row.map(f64::to_bits));
        self.source.ptr_eq(&Arc::downgrade(buf))
            && self.size == size
            && self.clip == clip
            && self.window == window
            && self.opacity.to_bits() == opacity.to_bits()
            && old.sampling == pl.sampling
            && old.seed == pl.seed
            && old.matrices.iter().map(bits).eq(pl.matrices.iter().map(bits))
    }
}

impl Renderer<'_> {
    /// Always resolve the source (including read tracking), opacity and every
    /// transform first. Only the warp depends solely on these evaluated inputs.
    /// Key the receiver's window separately from the renderer clip. A declined
    /// isolation uses just the renderer clip. Alpha or luma is applied later.
    pub(crate) fn placed_matte(
        &self,
        ctx: &EvalCtx,
        (id, buf): (LayerId, &Arc<Buf>),
        size: (u32, u32),
        pl: Placement,
        opacity: f32,
        window: Option<color::PxRect>,
    ) -> Landing {
        let slot = self
            .lookup_for(ctx)
            .filter(|_| self.cache.is_some() && pl.matrices.len() > 1)
            .map(|lookup| &lookup.matte)
            .filter(|s| s.accepts(ctx.comp, id));
        if let Some(saved) = slot.and_then(|s| s.entry.get())
            && saved.matches(buf, size, self.clip, window, &pl, opacity)
        {
            return saved.landing.clone();
        }
        let landing = if let Some((img, x, y)) = self.isolated_crop(size, &pl, buf, opacity, window) {
            (Arc::new(img), x, y, None)
        } else {
            let mut img = Image::new(size.0, size.1);
            let drawn = self.place_changed(&pl, buf, &mut img, PlacementBlend { mode: BlendMode::Normal, opacity, quantize: None });
            (Arc::new(img), 0, 0, drawn)
        };
        // Bound retained scratch to 16 MiB per draw. A weak reference cannot
        // keep the processed source resident or alias a recycled allocation.
        if let Some(slot) = slot
            && slot.entry.get().is_none()
            && !landing.0.is_empty()
            && landing.0.data.len() <= 1024 * 1024
        {
            let _ = slot.entry.set(Box::new(Entry {
                source: Arc::downgrade(buf),
                size,
                clip: self.clip,
                window,
                placement: pl,
                opacity,
                landing: landing.clone(),
            }));
        }
        landing
    }
}
