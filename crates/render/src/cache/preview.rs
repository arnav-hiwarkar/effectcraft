//! Diagnostic only. Count intersections with completed viewer work without asking the
//! viewer cache for a buffer, touching its LRU or changing what the export renders.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};

use effectcraft_project::render_queue::ProxyUse;

use super::{Buf, EvalCtx, Layer, LayerCache, LayerSource, ReadFiles, has_expression};
use crate::{GroupKind, Quality, Renderer, Tick};

const LIMIT: usize = 4096;

fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| !cfg!(target_arch = "wasm32") && std::env::var_os("EFFECTCRAFT_PREVIEW_CENSUS").is_some_and(|v| v == "1"))
}

fn full(r: &Renderer) -> bool {
    let o = r.opts;
    o.scale == 1.0 && !o.draft && o.roi.is_none() && o.view.is_none() && o.camera.is_none() && r.active_accel().is_none()
}

// The final content key already covers evaluated inputs, the colour pipe and proxy
// policy. Compare the actual geometry too. Even a match is no authority to read pixels.
#[derive(Clone, Copy, PartialEq)]
struct Sample {
    time: Tick,
    size: (u32, u32),
    offset: [f64; 2],
    proxy: ProxyUse,
}

fn sample(r: &Renderer, ctx: &EvalCtx, layer: &Layer, buf: &Buf, files: &ReadFiles) -> Option<Sample> {
    if !full(r) || buf.scale != 1.0 || r.depth != 0 || r.clip.is_some() || r.part.is_some() || r.quality(layer) != Quality::Best {
        return None;
    }
    if !matches!(layer.source, LayerSource::Solid { .. }) || !r.independent_2d(ctx, layer) || has_expression(&layer.props) {
        return None;
    }
    if !files.is_empty() || !files.is_complete() || files.is_unkeyed() {
        return None;
    }
    if layer.switches.adjustment || layer.track_matte.is_some() || r.mb_on(ctx, layer) || layer.masks().is_some_and(|m| !m.children.is_empty()) {
        return None;
    }
    if layer.effects().is_some_and(|fx| fx.groups().any(|g| g.enabled && !matches!(&g.kind, GroupKind::Effect { effect } if effect == "ec.blur.fastbox"))) {
        return None;
    }
    Some(Sample { time: ctx.time, size: (buf.img.width, buf.img.height), offset: buf.offset, proxy: r.opts.proxy })
}

#[derive(Default)]
pub(super) struct Inventory {
    // Each keyed computation creates its own ReadFiles. Weak identity distinguishes a
    // concurrent winner or later refill without keeping the pixels or read list alive.
    keys: HashMap<u64, (Weak<ReadFiles>, Option<Sample>)>,
    revision: u64,
    frames: u64,
    unretained: u64,
    truncated: bool,
}

/// Private to one viewer attempt until it finishes successfully.
#[derive(Default)]
pub struct Frame(Box<Mutex<Inventory>>);

impl Frame {
    pub fn begin(r: &Renderer) -> Option<Self> {
        (enabled() && r.cache.is_some() && full(r)).then(Self::default)
    }

    pub(crate) fn drawn(&self, r: &Renderer, ctx: &EvalCtx, layer: &Layer, key: Option<u64>, buf: &Buf, files: &Arc<ReadFiles>) {
        let Some(k) = key else { return };
        if !full(r) || r.quality(layer) != Quality::Best || !files.is_complete() || files.is_unkeyed() {
            return;
        }
        let Ok(mut frame) = self.0.lock() else { return };
        if frame.keys.len() >= LIMIT {
            frame.truncated = true;
        } else {
            frame.keys.insert(k, (Arc::downgrade(files), sample(r, ctx, layer, buf, files)));
        }
    }

    pub fn finish(self, cache: &LayerCache, revision: u64, reads: &ReadFiles) {
        if !reads.is_complete() || reads.is_unkeyed() {
            return;
        }
        let (Ok(frame), Ok(mut inventory)) = (self.0.into_inner(), cache.previews.get_or_init(Default::default).lock()) else { return };
        if revision < inventory.revision {
            return;
        }
        if revision != inventory.revision {
            *inventory = Inventory { revision, ..Inventory::default() };
        }
        inventory.frames += 1;
        inventory.truncated |= frame.truncated;
        let Ok(ram) = cache.inner.lock() else {
            inventory.truncated = true;
            return;
        };
        for (k, entry) in frame.keys {
            if inventory.keys.len() >= LIMIT {
                inventory.truncated = true;
                break;
            }
            if ram.map.get(&k).is_some_and(|e| Arc::as_ptr(&e.files) == entry.0.as_ptr()) {
                inventory.keys.insert(k, entry);
            } else {
                inventory.unretained += 1;
            }
        }
    }
}

/// The queue receives no project, layer or file references from the viewer.
pub struct Snapshot(Box<Mutex<Census>>);

#[derive(Default)]
pub(crate) struct Census {
    resident: HashMap<u64, Option<Sample>>,
    frames: u64,
    unretained: u64,
    lost: usize,
    truncated: bool,
    hits: u64,
    misses: u64,
    unkeyed: u64,
    distinct: HashSet<u64>,
    raw: u64,
    candidates: u64,
    matched: HashSet<u64>,
    bytes: u64,
}

impl LayerCache {
    /// Freeze the producer inventory before dispatch. Never wait for a viewer lock on the UI thread.
    pub fn preview_snapshot(&self, revision: u64) -> Option<Snapshot> {
        if !enabled() {
            return None;
        }
        let mut census = Census::default();
        if let Some(previews) = self.previews.get() {
            let (Ok(inventory), Ok(ram)) = (previews.try_lock(), self.inner.try_lock()) else {
                census.truncated = true;
                return Some(Snapshot(Box::new(Mutex::new(census))));
            };
            if inventory.revision == revision {
                census.frames = inventory.frames;
                census.unretained = inventory.unretained;
                census.truncated = inventory.truncated;
                for (&k, (files, sample)) in &inventory.keys {
                    if ram.map.get(&k).is_some_and(|e| Arc::as_ptr(&e.files) == files.as_ptr()) {
                        census.resident.insert(k, *sample);
                    } else {
                        census.lost += 1;
                    }
                }
            }
        }
        Some(Snapshot(Box::new(Mutex::new(census))))
    }

    pub fn count_preview_demand(&self, snapshot: Snapshot) {
        let _ = self.demand.set(snapshot.0);
    }

    pub(crate) fn preview_demand(&self) -> Option<MutexGuard<'_, Census>> {
        self.demand.get()?.lock().ok()
    }

    pub fn report_preview_demand(&self, requested_frames: u64, complete: bool) {
        let Some(c) = self.preview_demand() else { return };
        let _ = writeln!(
            std::io::stderr().lock(),
            "preview-census cpu complete={complete} truncated={} requested_frames={requested_frames} preview_frames={} unretained={} resident={} evicted={} \
             demands={} hits={} misses={} no_key={} distinct_misses={} raw_matches={} solid_candidates={} distinct_candidates={} candidate_bytes={}",
            c.truncated,
            c.frames,
            c.unretained,
            c.resident.len(),
            c.lost,
            c.hits + c.misses,
            c.hits,
            c.misses,
            c.unkeyed,
            c.distinct.len(),
            c.raw,
            c.candidates,
            c.matched.len(),
            c.bytes
        );
    }
}

impl Census {
    pub(crate) fn hit(&mut self) {
        self.hits += 1;
    }

    pub(crate) fn miss(&mut self, r: &Renderer, ctx: &EvalCtx, layer: &Layer, key: Option<u64>, buf: Option<&Buf>, files: &ReadFiles) {
        self.misses += 1;
        let Some(k) = key else {
            self.unkeyed += 1;
            return;
        };
        if self.distinct.len() < LIMIT {
            self.distinct.insert(k);
        } else if !self.distinct.contains(&k) {
            self.truncated = true;
        }
        let Some(found) = self.resident.get(&k) else { return };
        self.raw += 1;
        let (Some(expected), Some(b)) = (found, buf) else { return };
        if sample(r, ctx, layer, b, files).as_ref() == Some(expected) {
            self.candidates += 1;
            if self.matched.insert(k) {
                self.bytes = self.bytes.saturating_add(std::mem::size_of_val(b.img.data.as_slice()) as u64);
            }
        }
    }
}
