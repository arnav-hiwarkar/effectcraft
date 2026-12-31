//! Layer render cache.
//!
//! The processed pixels of a layer (source → masks → effects) depend on the
//! layer's non-transform properties, its source item, selected-layer dependencies and the render
//! options. Its own transform is normally applied later; referenced layers' transforms can
//! affect their sampled pixels. Effected 2D shapes are processed in composition space, so their
//! own and parent transforms also enter the key. [`LayerCache`] keeps those buffers keyed
//! by a content hash of exactly those inputs, *evaluated at the frame time*, so:
//!
//! * a static layer (or a raster layer whose only animation is in Transform) renders once and is reused on
//!   every frame while scrubbing or playing;
//! * editing one layer re-renders only that layer — every other layer's cached pixels stay valid
//!   because their keys do not change;
//! * any change to a property value, keyframe, expression result, effect, mask, switch or source
//!   item changes the key, so stale pixels are never returned.
//!
//! Layers whose pixels depend on time in ways the property values do not capture (time-based
//! effects such as Noise or Wave Warp, Wiggle Paths, footage, precomps) either fold the layer
//! time into the key or are not cached.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};

use effectcraft_effects::Buf;
use effectcraft_keyframe::Value;
use effectcraft_project::{FootageKind, ItemKind, Layer, LayerSource, Node, PropGroup};
use effectcraft_raster::Bytes;
use effectcraft_raster::warp::ClearTiles;

use crate::disk_cache::{EntryFiles, SharedVirtualFileId, VirtualFileId, layer_disk_key};
use crate::eval::EvalCtx;
use crate::reads::ReadFiles;

mod across;
mod cas;
mod damage;
mod dependencies;
#[cfg(not(target_arch = "wasm32"))]
mod finished;
mod glyph;
mod held;
mod matte;
mod nested;
mod prefix;

pub use across::FrameKeys;
pub(crate) use damage::pointwise;
pub use damage::pointwise_effect;
pub use damage::{Damage, DamageRegions, DrawnRects};
#[cfg(not(target_arch = "wasm32"))]
pub use finished::QueueBlur;
pub use prefix::EffectPlan;

/// Thread-safe, memory-budgeted cache of processed layer buffers, optionally backed by the
/// persistent [`DiskCache`](crate::disk_cache::DiskCache): a memory miss reads the disk, and
/// buffers that were slow to render are written there with the source files they were made of
/// (keys: [`crate::disk_cache::layer_disk_key`]; an entry is used only while its files are
/// unchanged, #3184).
pub struct LayerCache {
    inner: Mutex<Inner>,
    // A session may own one completed queue buffer. Viewer lookups never see it.
    #[cfg(not(target_arch = "wasm32"))]
    finished: Mutex<Option<Box<finished::Slot>>>,
    disk: Mutex<Option<Arc<crate::disk_cache::DiskCache>>>,
    /// Another persistent store when there is no disk cache (the browser's, [`PrefetchStore`]).
    store: Mutex<Option<Arc<dyn LayerStore>>>,
    /// Size and content hash of files served from memory (the browser file table), to store
    /// and check the source files of persistent entries.
    virtual_id: Mutex<Option<SharedVirtualFileId>>,
    /// While set, inserts are dropped (see [`LayerCache::set_gate`]).
    gate: Mutex<Option<Arc<std::sync::atomic::AtomicBool>>>,
}

// Use the normal LRU, job cleanup and memory accounting for prepared canvases.
// A packed backdrop is never a layer, even if the two addresses collide.
#[derive(Clone)]
enum CachedPixels {
    Layer(Arc<Buf>),
    Backdrop(Arc<Vec<[u8; 4]>>),
    Glyph(Arc<glyph::Glyph>),
    Pcm(Arc<Pcm>),
}

impl CachedPixels {
    fn layer(&self) -> Option<&Arc<Buf>> {
        match self {
            Self::Layer(buf) => Some(buf),
            Self::Backdrop(_) | Self::Glyph(_) | Self::Pcm(_) => None,
        }
    }

    fn free(&self) -> bool {
        match self {
            Self::Layer(buf) => Arc::strong_count(buf) == 1,
            Self::Backdrop(px) => Arc::strong_count(px) == 1,
            Self::Pcm(pcm) => Arc::strong_count(pcm) == 1,
            Self::Glyph(glyph) => Arc::strong_count(glyph) == 1 && glyph.free(),
        }
    }
}

struct Pcm {
    proof: Box<[u8]>,
    samples: Box<[f32]>,
}

impl LayerCache {
    // Memory only. Re-read sources on every request and verify their exact
    // samples along with the effect controls before skipping DSP.
    pub(crate) fn processed_pcm(&self, proof: Vec<u8>, process: impl FnOnce() -> Vec<f32>) -> Vec<f32> {
        let mut hash = std::hash::DefaultHasher::new();
        "layer pcm".hash(&mut hash);
        proof.hash(&mut hash);
        let key = hash.finish();
        if let Some((CachedPixels::Pcm(pcm), _)) = self.kept_pixels(key, true)
            && pcm.proof.as_ref() == proof
        {
            return pcm.samples.to_vec();
        }
        let start = web_time::Instant::now();
        let output = process();
        if !self.gated() {
            let pcm = Pcm { proof: proof.into_boxed_slice(), samples: output.as_slice().into() };
            self.insert_pixels(key, CachedPixels::Pcm(Arc::new(pcm)), &Arc::new(ReadFiles::default()), Some(start.elapsed()));
        }
        output
    }
}

struct Entry {
    pixels: CachedPixels,
    /// The source files the buffer was made of (see [`crate::reads`]).
    files: Arc<ReadFiles>,
    bytes: usize,
    last_use: u64,
    /// When it was last used, for the memory accountant ([`crate::memory::tick`]).
    used: u64,
    /// What it took to make (its render, or its read from the disk cache), in microseconds.
    cost_us: u64,
    /// Asked for again since it was kept.
    reused: bool,
    /// Its pixels in bytes, once somebody asked ([`LayerCache::bytes_of`]).
    whole: Option<Option<Arc<Bytes>>>,
    /// Which parts of it are clear, as far as somebody looked ([`LayerCache::clear_tiles_of`]).
    clear: Option<Arc<ClearTiles>>,
}

struct Inner {
    cas: Option<Box<cas::Policy>>,
    map: HashMap<u64, Entry>,
    // Job-only coverage has no persistent layer key. Its bytes still count against this cache.
    mattes: Vec<matte::Prepared>,
    /// The keys by last use (`Entry::last_use`, unique: the clock moves on every use), oldest
    /// first: the memory accountant asks for the oldest often, so it is not looked for.
    order: std::collections::BTreeMap<u64, u64>,
    bytes: usize,
    budget: usize,
    clock: u64,
    hits: u64,
    misses: u64,
    /// When each recent miss happened, to time the render that follows it (the drop generation
    /// a render's reads started at travels with its files instead, [`ReadFiles::since`]: two
    /// renders of a key may overlap).
    missed_at: HashMap<u64, web_time::Instant>,
    /// Keys let go of lately (newest last, at most [`EVICTED_KEPT`]) and how many of them were
    /// asked for again: a cache that keeps making again what it just let go of is thrashing
    /// ([`crate::memory::MemoryHolder::refills`]).
    evicted: std::collections::VecDeque<u64>,
    refills: u64,
    /// What the entries nobody asked for again hold, and may hold ([`LayerCache::limit_unused`]).
    unused: usize,
    unused_limit: Option<usize>,
    /// Keys dropped for that limit with the clock's time then, and the same in that order (at
    /// most [`UNUSED_KEPT`]).
    unused_dropped: HashMap<u64, u64>,
    unused_order: std::collections::VecDeque<(u64, u64)>,
    /// The clock's time at the start of the latest batches of frames ([`LayerCache::next_batch`]).
    batches: std::collections::VecDeque<u64>,
    /// Completed batches whose reused buffers stay out of the unused pool.
    batches_kept: usize,
    /// Keys of a job's shared pictures that were too large to keep ([`LayerCache::settled`]).
    too_large: std::collections::HashSet<u64>,
    /// Miss count through which recent refills suggest a scan larger than RAM.
    scan_until: u64,
}

/// Keys of buffers dropped for [`LayerCache::limit_unused`] remembered: a loop of more buffers
/// than this is drawn again each time round.
const UNUSED_KEPT: usize = 1 << 16;

/// Batches of frames after which a buffer none of them asked for counts as one nobody asked for
/// again.
const BATCHES_KEPT: usize = 4;

/// Keys of evicted buffers remembered to tell a refill (#3271).
const EVICTED_KEPT: usize = 256;

impl Inner {
    /// The least recently used entry's key.
    fn oldest_key(&self) -> Option<u64> {
        self.order.first_key_value().map(|(_, k)| *k)
    }

    /// On a repeating scan, always evicting the oldest layer discards each one
    /// just before it is needed again. Among a bounded window of old layers,
    /// drop the cheapest to rebuild per byte, breaking ties against the newest
    /// so equal-cost scans also retain reusable entries. Periodic LRU turnover
    /// prevents a change of working set from pinning once-expensive old layers.
    fn scan_victim(&self) -> Option<u64> {
        const WINDOW: usize = 16;
        if self.misses.is_multiple_of(WINDOW as u64) {
            return self.oldest_key();
        }
        self.order.values().take(WINDOW).copied().reduce(|a, b| {
            let (x, y) = (&self.map[&a], &self.map[&b]);
            if u128::from(x.cost_us) * (y.bytes.max(1) as u128) < u128::from(y.cost_us) * (x.bytes.max(1) as u128) { a } else { b }
        })
    }

    /// Compare only entries whose removal would free their pixels now.
    fn oldest_free(&self) -> Option<(Victim, crate::memory::Candidate)> {
        let layer = self.order.values().find_map(|key| {
            let e = self.map.get(key)?;
            e.pixels.free().then(|| (Victim::Layer(*key), crate::memory::Candidate::new(e.used, e.bytes, e.cost_us)))
        });
        let mattes = self.mattes.iter().enumerate().filter_map(|(i, m)| Some((Victim::Matte(i), m.candidate()?)));
        layer.into_iter().chain(mattes).min_by_key(|(_, c)| c.used)
    }

    /// Mark the entry under `key` as used at `now` (the clock), for `order` and the accountant.
    fn touch(&mut self, key: u64, now: u64) {
        let Some(e) = self.map.get_mut(&key) else { return };
        if let Some(policy) = &mut self.cas {
            policy.record(key);
        }
        self.order.remove(&e.last_use);
        e.last_use = now;
        if !std::mem::replace(&mut e.reused, true) {
            self.unused = self.unused.saturating_sub(e.bytes);
        }
        e.used = crate::memory::tick();
        self.order.insert(now, key);
    }

    /// Keep `e` under `key` (replacing what was there).
    fn put(&mut self, key: u64, e: Entry) {
        self.take(key);
        if let Some(policy) = &mut self.cas {
            policy.admit(key);
        }
        self.order.insert(e.last_use, key);
        self.bytes = self.bytes.saturating_add(e.bytes);
        if !e.reused {
            self.unused = self.unused.saturating_add(e.bytes);
        }
        self.map.insert(key, e);
    }

    /// Take the entry under `key` out (its bytes no longer counted).
    fn take(&mut self, key: u64) -> Option<Entry> {
        let e = self.map.remove(&key)?;
        if let Some(policy) = &mut self.cas {
            policy.remove(key);
        }
        self.order.remove(&e.last_use);
        self.bytes = self.bytes.saturating_sub(e.bytes);
        if !e.reused {
            self.unused = self.unused.saturating_sub(e.bytes);
        }
        Some(e)
    }

    /// Drop the entry under `key`, remembering its key (a refill if it is asked for again);
    /// the bytes freed.
    fn evict(&mut self, key: u64) -> usize {
        let Some(e) = self.take(key) else { return 0 };
        if self.evicted.len() >= EVICTED_KEPT {
            self.evicted.pop_front();
        }
        self.evicted.push_back(key);
        e.bytes
    }

    /// Drop the oldest entries nobody asked for again until they are within their limit.
    fn evict_unused(&mut self) {
        while self.unused_limit.is_some_and(|limit| self.unused > limit) {
            let Some(k) = self.order.values().copied().find(|k| self.map.get(k).is_some_and(|e| !e.reused)) else { break };
            self.take(k);
            if self.unused_order.len() >= UNUSED_KEPT
                && let Some((old, at)) = self.unused_order.pop_front()
                && self.unused_dropped.get(&old) == Some(&at)
            {
                self.unused_dropped.remove(&old);
            }
            self.unused_dropped.insert(k, self.clock);
            self.unused_order.push_back((k, self.clock));
        }
    }

    /// Drop least recently used entries until at most `bytes` are held, remembering their keys.
    fn evict_to(&mut self, bytes: usize) {
        if self.bytes <= bytes {
            return;
        }
        while self.bytes > bytes {
            let Some(k) = self.oldest_key() else { break };
            self.evict(k);
        }
    }
}

/// Hit/miss counters and memory use (for perf readouts and tests).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub entries: usize,
    pub bytes: usize,
    pub hits: u64,
    pub misses: u64,
}

impl Default for LayerCache {
    fn default() -> Self {
        LayerCache::new(1 << 30)
    }
}

impl LayerCache {
    /// A cache holding at most `budget` bytes of pixels.
    pub fn new(budget: usize) -> LayerCache {
        Self::with_cas(budget, std::env::var_os("EFFECTCRAFT_LAYER_CAS").is_some_and(|v| v == "1"))
    }

    fn with_cas(budget: usize, enabled: bool) -> LayerCache {
        LayerCache {
            #[cfg(not(target_arch = "wasm32"))]
            finished: Mutex::new(None),
            inner: Mutex::new(Inner {
                cas: enabled.then(Box::default),
                map: HashMap::new(),
                mattes: Vec::new(),
                order: Default::default(),
                bytes: 0,
                budget,
                clock: 0,
                hits: 0,
                misses: 0,
                missed_at: HashMap::new(),
                evicted: Default::default(),
                refills: 0,
                unused: 0,
                unused_limit: None,
                unused_dropped: Default::default(),
                unused_order: Default::default(),
                batches: Default::default(),
                batches_kept: BATCHES_KEPT,
                too_large: Default::default(),
                scan_until: 0,
            }),
            disk: Mutex::new(None),
            store: Mutex::new(None),
            virtual_id: Mutex::new(None),
            gate: Mutex::new(None),
        }
    }

    /// The limit ([`LayerCache::limit_unused`]) for a cache only one export uses.
    pub const UNUSED_IN_EXPORT: usize = 256 << 20;

    /// Configure a new cache used by just one output. The short-cache experiment protects
    /// reused buffers from the previous batch and the current one until a loop needs more.
    pub fn limit_for_single_output(&self) {
        let short = std::env::var_os("EFFECTCRAFT_SHORT_CACHE").is_some_and(|v| v == "1");
        self.set_unused_limit(Self::UNUSED_IN_EXPORT, if short { 1 } else { BATCHES_KEPT });
    }

    /// Let buffers nobody has asked for again hold at most `bytes`. An export goes through its
    /// frames once: what moves is drawn anew for each, and without a limit those buffers fill the
    /// whole budget. The limit doubles each time a dropped buffer is asked for after all (a comp
    /// that loops), so such an export soon keeps as much as the budget allows.
    pub fn limit_unused(&self, bytes: usize) {
        self.set_unused_limit(bytes, BATCHES_KEPT);
    }

    fn set_unused_limit(&self, bytes: usize, batches_kept: usize) {
        if let Ok(mut g) = self.inner.lock() {
            g.unused_limit = Some(bytes);
            g.batches_kept = batches_kept;
            g.evict_unused();
        }
    }

    /// An export goes on to its next frames. What several of its frames shared some time ago (a
    /// moving comp shown many times in each) then counts as unused again: see
    /// [`LayerCache::limit_unused`].
    pub fn next_batch(&self) {
        let Ok(mut g) = self.inner.lock() else { return };
        let g = &mut *g;
        g.batches.push_back(g.clock);
        if g.batches.len() <= g.batches_kept {
            return;
        }
        let before = g.batches.pop_front().unwrap_or(0);
        for key in g.order.range(..=before).map(|(_, key)| key) {
            if let Some(e) = g.map.get_mut(key).filter(|e| e.reused) {
                e.reused = false;
                g.unused = g.unused.saturating_add(e.bytes);
            }
        }
        g.evict_unused();
    }

    /// The pixels of `buf`, kept under `key`, in bytes. `None` for a buffer nobody asked for again
    /// (it would take as long to make them as they save), and one that bytes don't hold.
    pub(crate) fn bytes_of(&self, key: u64, buf: &Arc<Buf>) -> Option<Arc<Bytes>> {
        let enabled = {
            let mut g = self.inner.lock().ok()?;
            let e = g.map.get_mut(&key).filter(|e| e.pixels.layer().is_some_and(|layer| Arc::ptr_eq(layer, buf)))?;
            if let Some(whole) = &e.whole {
                return whole.clone();
            }
            if !e.reused {
                return None;
            }
            // (one render makes them; others meanwhile do without)
            e.whole = Some(None);
            g.cas.is_some()
        };
        let hint = enabled.then(|| cas::ByteHint::new(&buf.img));
        let whole = hint.and_then(|id| self.shared_bytes(id, &buf.img)).or_else(|| Bytes::new(&buf.img).map(Arc::new))?;
        let size = whole.size();
        {
            let mut g = self.inner.lock().ok()?;
            let g = &mut *g;
            let e = g.map.get_mut(&key).filter(|e| e.pixels.layer().is_some_and(|layer| Arc::ptr_eq(layer, buf)))?;
            // (the entry may have left and come back meanwhile, and got them from another render)
            if let Some(Some(whole)) = &e.whole {
                return Some(whole.clone());
            }
            if let (Some(policy), Some(id)) = (&mut g.cas, hint) {
                policy.publish(id, key);
            }
            // Charge each reference in full so eviction of the original cannot undercount.
            e.whole = Some(Some(whole.clone()));
            e.bytes = e.bytes.saturating_add(size);
            g.bytes = g.bytes.saturating_add(size);
            if !e.reused {
                g.unused = g.unused.saturating_add(size);
                g.evict_unused();
            }
            if g.bytes > g.budget {
                let target = g.budget / 4 * 3;
                g.evict_to(target);
            }
        }
        crate::memory::Accountant::global().note_growth(size);
        Some(whole)
    }

    /// The clear tiles of `buf`, kept under `key`: each is looked at once, by whichever frame needs
    /// it first.
    pub(crate) fn clear_tiles_of(&self, key: u64, buf: &Arc<Buf>) -> Option<Arc<ClearTiles>> {
        let mut g = self.inner.lock().ok()?;
        let g = &mut *g;
        let e = g.map.get_mut(&key).filter(|e| e.pixels.layer().is_some_and(|layer| Arc::ptr_eq(layer, buf)))?;
        if let Some(clear) = &e.clear {
            return Some(clear.clone());
        }
        // (a byte for 4 KB of pixels: the next check of the budget is soon enough)
        let clear = Arc::new(ClearTiles::new(&buf.img));
        e.bytes = e.bytes.saturating_add(clear.size());
        g.bytes = g.bytes.saturating_add(clear.size());
        if !e.reused {
            g.unused = g.unused.saturating_add(clear.size());
        }
        e.clear = Some(clear.clone());
        Some(clear)
    }

    /// Whether a buffer of `pixels` pixels is small enough to be kept.
    pub(crate) fn keeps(&self, pixels: usize) -> bool {
        pixels.saturating_mul(std::mem::size_of::<effectcraft_raster::Px>()) <= self.budget() / 4
    }

    /// Drop the pictures only the job that just ended could use, and all made of them (a Render
    /// Queue run keeps its cache for the next output).
    pub fn forget_job(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.forget_mattes();
            let keys: Vec<u64> = g.map.iter().filter(|(_, e)| e.files.is_unkeyed()).map(|(k, _)| *k).collect();
            for key in keys {
                g.take(key);
            }
            g.too_large.clear();
        }
    }

    /// Drop inserts while `gate` is set. A render whose GPU readbacks are still in flight (the
    /// browser's deferred readbacks, see [`crate::Accelerator::pass_missed`]) computes some
    /// buffers from placeholders; the accelerator raises the gate from its first missing
    /// readback to the end of the pass, so none of them is kept (in memory or on disk).
    pub fn set_gate(&self, gate: Option<Arc<std::sync::atomic::AtomicBool>>) {
        if let Ok(mut g) = self.gate.lock() {
            *g = gate;
        }
    }

    fn gated(&self) -> bool {
        self.gate.lock().ok().and_then(|g| g.as_ref().map(|g| g.load(std::sync::atomic::Ordering::Relaxed))).unwrap_or(false)
    }

    /// Attach (or detach) the disk cache. It is used at once: its entries check their own
    /// source files when read, so nothing has to be looked at first.
    pub fn set_disk(&self, disk: Option<Arc<crate::disk_cache::DiskCache>>) {
        if let Ok(mut d) = self.disk.lock() {
            *d = disk;
        }
    }

    /// The attached disk cache, if any.
    pub fn disk(&self) -> Option<Arc<crate::disk_cache::DiskCache>> {
        self.disk.lock().ok()?.clone()
    }

    /// Attach (or detach) a [`LayerStore`] used when no disk cache is attached (the browser's
    /// Origin Private File System through a [`PrefetchStore`]).
    pub fn set_store(&self, store: Option<Arc<dyn LayerStore>>) {
        if let Ok(mut s) = self.store.lock() {
            *s = store;
        }
    }

    /// Size and content hash of files served from memory (the browser file table): what a
    /// persistent entry keeps for them and checks them against.
    pub fn set_virtual_id(&self, id: Option<SharedVirtualFileId>) {
        if let Ok(mut v) = self.virtual_id.lock() {
            *v = id;
        }
    }

    /// The attached virtual-file identity lookup, if any.
    fn virtual_id(&self) -> Option<SharedVirtualFileId> {
        self.virtual_id.lock().ok()?.clone()
    }

    /// The persistent store behind the memory: the disk cache, else the other store.
    pub(super) fn persistent(&self) -> Option<Arc<dyn LayerStore>> {
        if let Some(dc) = self.disk.lock().ok()?.as_ref() {
            return Some(dc.clone() as Arc<dyn LayerStore>);
        }
        self.store.lock().ok()?.clone()
    }

    /// The buffer kept under `key` and the source files it was made of (see [`crate::reads`]).
    /// A buffer from the disk cache or another store comes with the files its entry lists, after
    /// they were found unchanged. A buffer made of a file dropped since its reads began (File ▸
    /// Reload Footage) is never served: it is forgotten, and the lookup is a miss.
    pub fn get(&self, key: u64) -> Option<(Arc<Buf>, Arc<ReadFiles>)> {
        match self.kept(key, true) {
            Some(found) => Some(found),
            None => {
                let mut g = self.inner.lock().ok()?;
                g.misses += 1;
                if g.unused_dropped.remove(&key).is_some() {
                    g.unused_limit = g.unused_limit.map(|limit| limit.saturating_mul(2));
                    g.batches_kept = BATCHES_KEPT;
                }
                // (made again shortly after it was let go of: a refill)
                if let Some(at) = g.evicted.iter().position(|k| *k == key) {
                    g.evicted.remove(at);
                    g.refills += 1;
                    // Revert to normal LRU after one cacheful of unrelated misses.
                    g.scan_until = g.misses.saturating_add(g.map.len().min(EVICTED_KEPT) as u64);
                }
                drop(g);
                let store = self.persistent();
                // (before the entry is read: what it is made of may be dropped meanwhile)
                let since = store.as_ref().map_or(0, |s| s.drop_generation());
                if let Ok(mut g) = self.inner.lock() {
                    if g.missed_at.len() > 4096 {
                        g.missed_at.clear();
                    }
                    g.missed_at.insert(key, web_time::Instant::now());
                }
                // Disk cache: a hit comes back into memory, read at generation `since`.
                let store = store?;
                let id = self.virtual_id();
                let read = web_time::Instant::now();
                let (buf, mut files) = store.get_layer(layer_disk_key(key), id.as_deref())?;
                files.note_since(since);
                let files = Arc::new(files);
                Some(self.insert_mem(key, buf, files, Some(read.elapsed())))
            }
        }
    }

    /// Keep `buf` under `key`, and return the buffer the cache holds for it: the one kept first
    /// when another render of the same layer got there before (#1812: preview workers starting
    /// together each rendered every layer; sharing the first buffer, the GPU compositor uploads
    /// and packs it once instead of once per worker, which ran it out of memory). Renders don't
    /// wait for each other: on the frame workers' shared thread pool a wait can end up under
    /// the very work it waits for. `files`: the source files `buf` was made of (see
    /// [`crate::reads`]); a buffer whose files can't all be named stays in memory. The files
    /// returned are the ones the returned buffer was made of.
    ///
    /// The drop generation `buf`'s reads started at comes with `files` ([`ReadFiles::since`],
    /// from [`LayerCache::drop_generation`] when the render began): a buffer made of a file
    /// dropped since (File ▸ Reload Footage while it rendered) is kept neither on disk nor in
    /// memory. A list that doesn't say counts as made before every drop. A buffer made of values
    /// its key doesn't capture ([`ReadFiles::is_unkeyed`]) stays in memory.
    pub fn insert(&self, key: u64, buf: Arc<Buf>, files: Arc<ReadFiles>) -> (Arc<Buf>, Arc<ReadFiles>) {
        if self.gated() {
            return (buf, files);
        }
        if let Some(kept) = self.kept(key, false) {
            return kept;
        }
        let store = self.persistent();
        let since = files.since().unwrap_or(0);
        // (before the miss's time is taken: it may time another render of the key)
        if store.as_ref().is_some_and(|s| s.dropped_since(&files, since)) {
            return (buf, files);
        }
        let started = self.inner.lock().ok().and_then(|mut g| g.missed_at.remove(&key));
        if let Some(store) = store {
            let id = self.virtual_id();
            // (an incomplete list, or a file from memory without its identity: not stored)
            if let Some(t) = started
                && !files.is_unkeyed()
                && t.elapsed().as_secs_f64() * 1e3 >= store.min_layer_ms() as f64
                && let Some(entry) = EntryFiles::of(&files, id.as_deref())
            {
                store.put_layer(layer_disk_key(key), &buf, &entry, since);
            }
        }
        self.insert_mem(key, buf, files, started.map(|t| t.elapsed()))
    }

    /// The buffer kept in memory under `key` with its files, if it is not made of a file dropped
    /// since its reads began (one that is, is forgotten). `hit`: count it as a hit and as just
    /// used. (A render that started before a drop may publish its buffer after the drop's
    /// purge, Reload Footage clearing the cache while the buffer was being written: the check
    /// here, not the order of the two, keeps it from being served.)
    /// Whether a buffer is kept in memory under `key` (a peek: no hit, no miss, no disk read).
    pub(crate) fn holds(&self, key: u64) -> bool {
        self.kept(key, false).is_some()
    }

    /// Is there nothing to gain from making `key`'s buffer ahead: it is held, or it was made and
    /// is too large to be?
    pub(crate) fn settled(&self, key: u64) -> bool {
        self.holds(key) || self.inner.lock().is_ok_and(|g| g.too_large.contains(&key))
    }

    fn kept(&self, key: u64, hit: bool) -> Option<(Arc<Buf>, Arc<ReadFiles>)> {
        let (pixels, files) = self.kept_pixels(key, hit)?;
        let CachedPixels::Layer(buf) = pixels else { return None };
        Some((buf, files))
    }

    fn kept_pixels(&self, key: u64, hit: bool) -> Option<(CachedPixels, Arc<ReadFiles>)> {
        let found = {
            let mut g = self.inner.lock().ok()?;
            g.clock += 1;
            let now = g.clock;
            let e = g.map.get(&key)?;
            let found = (e.pixels.clone(), e.files.clone());
            if hit {
                g.touch(key, now);
            }
            found
        };
        if self.made_before_a_drop(&found.1) {
            if let Ok(mut g) = self.inner.lock()
                && g.map.get(&key).is_some_and(|e| Arc::ptr_eq(&e.files, &found.1))
            {
                g.take(key);
            }
            return None;
        }
        if hit && let Ok(mut g) = self.inner.lock() {
            g.hits += 1;
        }
        Some(found)
    }

    /// Whether a buffer made of `files` holds a file as it was before a drop that came after its
    /// reads began ([`ReadFiles::since`]; a list that doesn't say counts as made before every
    /// drop).
    fn made_before_a_drop(&self, files: &ReadFiles) -> bool {
        self.persistent().is_some_and(|s| s.dropped_since(files, files.since().unwrap_or(0)))
    }

    /// The persistent store's drop generation now ([`LayerStore::drop_generation`]), taken by a
    /// render before it starts reading (`None` without a store).
    pub fn drop_generation(&self) -> Option<u64> {
        self.persistent().map(|s| s.drop_generation())
    }

    /// See [`LayerCache::insert`]: the buffer kept under `key` and its files (`buf` and `files`,
    /// unless one was kept first or `buf` is too large to keep).
    /// `took`: what making it took (`None`: not timed; a typical cost is assumed,
    /// [`crate::memory::DEFAULT_LAYER_US_PER_MB`]).
    fn insert_mem(&self, key: u64, buf: Arc<Buf>, files: Arc<ReadFiles>, took: Option<std::time::Duration>) -> (Arc<Buf>, Arc<ReadFiles>) {
        match self.insert_pixels(key, CachedPixels::Layer(buf.clone()), &files, took) {
            Some((CachedPixels::Layer(prior), reads)) => (prior, reads),
            _ => (buf, files),
        }
    }

    // Return a pre-existing entry, if any. A refused insert leaves the
    // caller's own pixels usable for the current draw.
    fn insert_pixels(
        &self,
        key: u64,
        pixels: CachedPixels,
        files: &Arc<ReadFiles>,
        took: Option<std::time::Duration>,
    ) -> Option<(CachedPixels, Arc<ReadFiles>)> {
        let bytes = match &pixels {
            CachedPixels::Layer(buf) => buf_bytes(buf),
            CachedPixels::Glyph(glyph) => glyph.bytes(),
            CachedPixels::Pcm(pcm) => size_of::<Pcm>() + pcm.proof.len() + size_of_val(pcm.samples.as_ref()),
            CachedPixels::Backdrop(px) => px.capacity().checked_mul(size_of::<[u8; 4]>())?,
        };
        let cost_us = took.map_or_else(
            || crate::memory::default_cost(bytes, crate::memory::DEFAULT_LAYER_US_PER_MB),
            |t| u64::try_from(t.as_micros()).unwrap_or(u64::MAX).max(1),
        );
        let mut g = self.inner.lock().ok()?;
        if bytes > g.budget / 4 {
            if files.is_unkeyed() {
                g.too_large.insert(key);
            }
            return None;
        }
        g.clock += 1;
        let now = g.clock;
        if let Some(e) = g.map.get(&key) {
            // (one made before a drop gives way: see [`LayerCache::kept`])
            if !self.made_before_a_drop(&e.files) {
                let kept = (e.pixels.clone(), e.files.clone());
                g.touch(key, now);
                return Some(kept);
            }
            g.take(key);
        }
        // (checked again just before it is published: a drop may have come since `insert`
        // checked; one that comes later is caught when the buffer is looked up)
        if self.made_before_a_drop(files) {
            return None;
        }
        if g.scan_until != 0 && g.misses <= g.scan_until {
            // Make only the space needed. Publish afterwards so other workers
            // can still share this render, even when it was cheap to produce.
            while g.bytes > g.budget - bytes {
                let Some(victim) = g.scan_victim() else { break };
                g.evict(victim);
            }
        } else if g.bytes > g.budget - bytes
            && let Some(victim) = g.window_victim()
        {
            g.evict(victim);
        }
        g.put(key, Entry { pixels, files: files.clone(), bytes, last_use: now, used: crate::memory::tick(), cost_us, reused: false, whole: None, clear: None });
        g.evict_unused();
        if g.bytes > g.budget {
            // Evict least-recently used entries down to 3/4 of the budget.
            let target = g.budget / 4 * 3;
            g.evict_to(target);
        }
        drop(g);
        // (with the lock released: the accountant asks every cache for its bytes)
        crate::memory::Accountant::global().note_growth(bytes);
        None
    }

    /// The memory budget in bytes.
    pub fn budget(&self) -> usize {
        self.inner.lock().map(|g| g.budget).unwrap_or(0)
    }

    /// Change the memory budget (evicts least-recently used entries when shrinking).
    pub fn set_budget(&self, budget: usize) {
        let Ok(mut g) = self.inner.lock() else { return };
        if budget < g.budget {
            g.forget_mattes();
            #[cfg(not(target_arch = "wasm32"))]
            self.discard_queue_blur();
        }
        g.budget = budget;
        g.evict_to(budget);
    }

    pub fn clear(&self) {
        if let Ok(mut g) = self.inner.lock() {
            #[cfg(not(target_arch = "wasm32"))]
            self.discard_queue_blur();
            if let Some(policy) = &mut g.cas {
                **policy = Default::default();
            }
            g.map.clear();
            g.mattes.clear();
            g.order.clear();
            g.evicted.clear();
            g.scan_until = 0;
            g.bytes = 0;
            g.unused = 0;
        }
    }

    pub fn stats(&self) -> CacheStats {
        self.inner.lock().map(|g| CacheStats { entries: g.map.len() + g.mattes.len(), bytes: g.bytes, hits: g.hits, misses: g.misses }).unwrap_or_default()
    }
}

/// Persistent storage of layer buffers behind a [`LayerCache`] (keys:
/// [`crate::disk_cache::layer_disk_key`]). Every entry keeps the source files its buffer was made
/// of and is used only while they are unchanged (#3184).
pub trait LayerStore: Send + Sync {
    /// A stored buffer whose source files are unchanged, with those files (synchronous:
    /// mid-render). An entry whose files changed, or damaged, is a miss and is dropped, so the
    /// buffer rendered again replaces it. `virtual_id` names files served from memory.
    fn get_layer(&self, key: u128, virtual_id: Option<VirtualFileId<'_>>) -> Option<(Arc<Buf>, ReadFiles)>;
    /// Keep a buffer that was slow to render, with the source files it was made of (shared, so
    /// a store can encode it off the render thread). `since`: the
    /// [`LayerStore::drop_generation`] when its render started (a buffer made of a file dropped
    /// after that is refused).
    fn put_layer(&self, key: u128, buf: &Arc<Buf>, files: &EntryFiles, since: u64);
    /// How many times files were dropped from the store (File ▸ Reload Footage,
    /// [`crate::disk_cache::DiskCache::drop_files`]); `0` for a store that never drops.
    fn drop_generation(&self) -> u64 {
        0
    }
    /// Whether one of `files` was dropped after generation `since`: what was made of them is
    /// from before the drop. `false` for a store that never drops.
    fn dropped_since(&self, _files: &ReadFiles, _since: u64) -> bool {
        false
    }
    /// Buffers faster to render than this (ms) are not stored.
    fn min_layer_ms(&self) -> u64 {
        0
    }
}

/// Layers buffers rendered slower than this go to the browser's disk cache (ms).
pub const PREFETCH_MIN_LAYER_MS: u64 = 20;

/// A [`LayerStore`] over storage that can't be read in the middle of a render (the browser's
/// Origin Private File System, read asynchronously). Lookups are served from buffers fetched
/// before the frame ([`PrefetchStore::provide`]), once the files their entries list are found
/// unchanged; the keys a render looked up and didn't find are recorded
/// ([`PrefetchStore::take_misses`]) so the transport can fetch them before the next frame;
/// buffers to store queue up as sealed entries ([`PrefetchStore::take_writes`]) for the
/// transport to write after the frame. Fetched buffers are kept least recently used first, up
/// to a byte budget.
pub struct PrefetchStore {
    st: Mutex<Prefetched>,
    budget: usize,
    min_ms: u64,
}

/// A fetched entry: the buffer, the source files it was made of, its last use.
struct Fetched {
    buf: Arc<Buf>,
    files: Arc<EntryFiles>,
    used: u64,
}

/// The memory a buffer's pixels take, in bytes.
fn buf_bytes(b: &Buf) -> usize {
    b.img.data.len().saturating_mul(std::mem::size_of::<effectcraft_raster::Px>())
}

#[derive(Default)]
struct Prefetched {
    ready: HashMap<u128, Fetched>,
    bytes: usize,
    clock: u64,
    misses: Vec<u128>,
    hits: Vec<u128>,
    writes: Vec<(u128, Vec<u8>)>,
    /// Keys stored or queued (not written twice).
    known: std::collections::HashSet<u128>,
}

impl Prefetched {
    /// Records a missed key for prefetching, up to a fixed bound.
    fn note_miss(&mut self, key: u128) {
        if !self.misses.contains(&key) && self.misses.len() < 1024 {
            self.misses.push(key);
        }
    }

    /// Drops the prefetched entry for `key` and frees its bytes.
    fn remove(&mut self, key: u128) {
        if let Some(f) = self.ready.remove(&key) {
            self.bytes = self.bytes.saturating_sub(buf_bytes(&f.buf));
        }
    }
}

impl Default for PrefetchStore {
    fn default() -> Self {
        PrefetchStore::new(256 << 20)
    }
}

impl PrefetchStore {
    pub fn new(budget: usize) -> PrefetchStore {
        PrefetchStore { st: Mutex::new(Prefetched::default()), budget, min_ms: PREFETCH_MIN_LAYER_MS }
    }

    /// Store buffers that took at least `ms` to render (default [`PREFETCH_MIN_LAYER_MS`]).
    pub fn with_min_ms(mut self, ms: u64) -> PrefetchStore {
        self.min_ms = ms;
        self
    }

    /// Whether `key`'s buffer is here.
    pub fn has(&self, key: u128) -> bool {
        self.st.lock().is_ok_and(|s| s.ready.contains_key(&key))
    }

    /// A fetched entry (sealed bytes, [`crate::disk_cache::layer_entry`]) for `key`; `false`
    /// when damaged or of another format. Its files are checked when the buffer is used.
    pub fn provide(&self, key: u128, entry: &[u8]) -> bool {
        let Some((buf, files)) = crate::disk_cache::read_layer_entry(entry) else { return false };
        let buf = Arc::new(buf);
        let bytes = buf_bytes(&buf);
        let Ok(mut s) = self.st.lock() else { return false };
        s.clock += 1;
        let used = s.clock;
        s.remove(key);
        s.ready.insert(key, Fetched { buf, files: Arc::new(files), used });
        s.bytes = s.bytes.saturating_add(bytes);
        s.known.insert(key);
        while s.bytes > self.budget {
            let Some(oldest) = s.ready.iter().min_by_key(|(_, f)| f.used).map(|(k, _)| *k) else { break };
            s.remove(oldest);
        }
        true
    }

    /// Keys looked up and not found since the last call (each once).
    pub fn take_misses(&self) -> Vec<u128> {
        self.st.lock().map(|mut s| std::mem::take(&mut s.misses)).unwrap_or_default()
    }

    /// Keys served since the last call (each once).
    pub fn take_hits(&self) -> Vec<u128> {
        self.st.lock().map(|mut s| std::mem::take(&mut s.hits)).unwrap_or_default()
    }

    /// Entries to write: (key, sealed bytes).
    pub fn take_writes(&self) -> Vec<(u128, Vec<u8>)> {
        self.st.lock().map(|mut s| std::mem::take(&mut s.writes)).unwrap_or_default()
    }

    /// Forget everything (Empty Disk Cache, Purge).
    pub fn clear(&self) {
        if let Ok(mut s) = self.st.lock() {
            *s = Prefetched::default();
        }
    }
}

impl LayerStore for PrefetchStore {
    /// The prefetched layer for `key` with its read files, or `None` when it is not ready.
    fn get_layer(&self, key: u128, virtual_id: Option<VirtualFileId<'_>>) -> Option<(Arc<Buf>, ReadFiles)> {
        let found = {
            let mut s = self.st.lock().ok()?;
            s.clock += 1;
            let now = s.clock;
            match s.ready.get_mut(&key) {
                Some(f) => {
                    f.used = now;
                    Some((f.buf.clone(), f.files.clone()))
                }
                None => {
                    s.note_miss(key);
                    None
                }
            }
        };
        let (buf, files) = found?;
        // (looked at without the lock: one call of the hook, or one `metadata`, per file)
        let unchanged = files.unchanged(virtual_id);
        let mut s = self.st.lock().ok()?;
        if !unchanged {
            // Made of files that changed since: forgotten, so the buffer rendered again is
            // written over its entry.
            s.remove(key);
            s.known.remove(&key);
            s.note_miss(key);
            return None;
        }
        if !s.hits.contains(&key) {
            s.hits.push(key);
        }
        Some((buf, files.to_read_files()))
    }

    /// Queues the layer for writing to the persistent store the first time `key` is seen.
    fn put_layer(&self, key: u128, buf: &Arc<Buf>, files: &EntryFiles, _since: u64) {
        let Ok(mut s) = self.st.lock() else { return };
        if s.known.insert(key) {
            s.writes.push((key, crate::disk_cache::layer_entry(buf, files)));
        }
    }

    fn min_layer_ms(&self) -> u64 {
        self.min_ms
    }
}

/// A hasher of cache keys, also fed by `Debug` output.
trait KeyState: Hasher + std::fmt::Write {
    /// The key it ends in.
    type Key: std::hash::Hash + Copy + PartialEq;
    fn start() -> Self;
    fn key(&self) -> Self::Key;
}

/// FNV-1a style 64-bit hasher fed by `Debug` output (exact float formatting) and raw values.
struct KeyHasher(u64);

impl KeyState for KeyHasher {
    type Key = u64;
    fn start() -> Self {
        KeyHasher(0xcbf2_9ce4_8422_2325)
    }
    fn key(&self) -> u64 {
        self.0
    }
}

impl Hasher for KeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= b as u64;
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
    }
}

impl std::fmt::Write for KeyHasher {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        Hasher::write(self, s.as_bytes());
        Ok(())
    }
}

fn hash_debug<H: KeyState>(h: &mut H, v: &impl std::fmt::Debug) {
    let _ = write!(h, "{v:?}");
    h.write_u8(0xff);
}

/// The varying part of a plain artwork key within one shutter. The frame
/// key already covers structure, switches and keyframe history. The caller
/// rules out inherited motion and overrides. Keep dependency graphs, mask
/// timing and composition-space effects on the full key path.
pub(super) fn shutter_values(layer: &Layer) -> Option<impl Fn(&EvalCtx) -> u64 + '_> {
    if !matches!(layer.source, LayerSource::Shape | LayerSource::Text)
        || layer.switches.adjustment
        || layer.effects().is_some_and(|g| !g.children.is_empty())
        || layer.masks().is_some_and(|g| !g.children.is_empty())
    {
        return None;
    }
    let clock = time_dependent(layer, false);
    Some(move |ctx: &EvalCtx| {
        let mut h = KeyHasher::start();
        for c in &layer.props.children {
            if let Node::Group(g) = c
                && g.match_id != "transform"
                && g.match_id != effectcraft_project::styles::GROUP
            {
                hash_values(&mut h, ctx, layer, g);
            }
        }
        if clock {
            layer.layer_time(ctx.time).0.hash(&mut h);
        }
        h.finish()
    })
}

/// A sufficient condition for identical shape/text keys across the shutter. Only
/// transform keys may vary, and without effects they are applied after the source.
pub(super) fn static_content(layer: &Layer) -> bool {
    // Fixed masks and local blurs cannot add motion to fixed artwork.
    // Composition-space effects also see the transform, so in this case
    // require every property to be stationary, including placement.
    if layer.effects().is_some_and(|g| !g.children.is_empty()) || layer.masks().is_some_and(|g| !g.children.is_empty()) {
        return !layer.props.any_animated() && super::pipeline::local_blur_stack(layer) && !time_dependent(layer, false);
    }
    layer.props.children.iter().all(|node| match node {
        Node::Group(g) if g.match_id == "transform" => !has_expression(g),
        Node::Group(g) => !g.any_animated(),
        Node::Prop(p) => !p.is_animated() && !p.has_expression(),
    }) && !time_dependent(layer, false)
}

/// Time-based layer content: does any part of the source/effects read the clock directly
/// (rather than through property values)?
/// `effects: false` ignores the effects (a key of the source and masks only).
fn time_dependent(layer: &Layer, effects: bool) -> bool {
    if effects
        && layer.switches.effects
        && let Some(fx) = layer.effects()
    {
        for g in fx.groups() {
            if let effectcraft_project::GroupKind::Effect { effect } = &g.kind
                && g.enabled
                && effectcraft_effects::is_time_dependent(effect)
            {
                return true;
            }
            // Clone strokes reading another layer or another time.
            if g.enabled && effectcraft_effects::paint::is_paint(g) && effectcraft_effects::paint::cache_key(g, 0.0).1 {
                return true;
            }
        }
    }
    if matches!(layer.source, LayerSource::Shape)
        && let Some(c) = layer.props.sub("contents")
    {
        return group_has(c, "wiggle") || group_has(c, "wiggler");
    }
    // Wiggly selectors move with time; Expression selectors evaluate per character (their
    // property value alone doesn't capture the result).
    if matches!(layer.source, LayerSource::Text)
        && let Some(t) = layer.props.sub("text")
    {
        return group_has(t, "wigglySelector") || group_has(t, "expressionSelector");
    }
    false
}

/// A text layer with an Expression Selector: its amount is evaluated per character, and the
/// layer's key holds only the first character's (see [`crate::reads::ReadFiles::is_unkeyed`]).
pub(crate) fn per_character_expressions(layer: &Layer) -> bool {
    matches!(layer.source, LayerSource::Text) && layer.props.sub("text").is_some_and(|t| group_has(t, "expressionSelector"))
}

fn group_has(g: &PropGroup, match_id: &str) -> bool {
    g.children.iter().any(|c| match c {
        Node::Group(sub) => sub.match_id == match_id || group_has(sub, match_id),
        Node::Prop(_) => false,
    })
}

/// A frame-blended layer's pixels also depend on how far its source runs during the comp frame:
/// a fast-conformed clip mixes every source frame the comp frame spans (#3180), so a time
/// stretch or remap change can alter the pixels at an unchanged source time.
fn hash_blend_spans(h: &mut KeyHasher, ctx: &EvalCtx, layer: &Layer) {
    if crate::frames::frame_blend_mode(ctx, layer) != effectcraft_project::FrameBlend::Off {
        crate::frames::blend_spans(ctx, layer).hash(h);
    }
}

/// Mix the collapsed-instance overrides that target `layer` into a cache key. They replace values
/// without editing the layer, so a key without them would reuse another instance's buffer.
fn hash_overrides(h: &mut KeyHasher, ctx: &EvalCtx, layer: &Layer) {
    // hash_values sees only the first character. Later characters can branch on textIndex
    // and read any sibling's replacement media or overridden key history. Two instances
    // can share a layer tick while the expression sees different composition times.
    if per_character_expressions(layer) {
        ctx.time.0.hash(h);
        ctx.expr.is_some().hash(h);
        hash_debug(h, &ctx.property_overrides);
        hash_debug(h, &ctx.media_overrides);
    }
    for o in ctx.property_overrides.iter().filter(|o| o.layer == layer.id) {
        o.prop.hash(h);
        o.font.hash(h);
        hash_debug(h, &o.value);
        hash_debug(h, &o.keys);
        // The stored value belongs to the outer context. The nested layer can be compared with
        // its previous frame while that value stays fixed, so hash the effective value at the
        // target layer's exact time as well.
        if let Some(prop) = layer.props.find(o.prop) {
            hash_debug(h, &o.value_at_layer_time(prop, layer.layer_time(ctx.time)));
        }
    }
    for m in ctx.media_overrides.iter().filter(|m| m.layer == layer.id) {
        m.item.hash(h);
    }
}

/// Feed every property of `g` that can change over time (keyframes or expression) as its value
/// at the context time. The static structure is hashed separately.
fn hash_values<H: KeyState>(h: &mut H, ctx: &EvalCtx, layer: &Layer, g: &PropGroup) {
    for c in &g.children {
        match c {
            Node::Prop(p) => {
                if !p.keys.is_empty() || p.has_expression() {
                    p.uid.hash(h);
                    hash_debug(h, &ctx.value(layer, p));
                }
            }
            Node::Group(sub) => hash_values(h, ctx, layer, sub),
        }
    }
}

#[cfg(test)]
std::thread_local! {
    pub(crate) static LAYER_KEYS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Cache key for the processed (source → masks → effects) buffer of `layer` at the context
/// time, or `None` when the layer must not be cached (movie footage, precomps, cameras, adjustment
/// layers…).
pub fn layer_key(ctx: &EvalCtx, layer: &Layer, scale: f64, draft: bool, blur: bool) -> Option<u64> {
    #[cfg(test)]
    LAYER_KEYS.with(|n| n.set(n.get() + 1));
    // Time effects (and stepped particle systems' Birth Rate and producer history) see property
    // values at other times. Keyframes are part of the hashed structure (and the layer time is folded in), but
    // expressions may read other layers at those times, which the key cannot see: such layers
    // are not cached.
    if history_unkeyable(layer, None) {
        return None;
    }
    key_with(ctx, layer, scale, draft, blur)
}

/// Cache key for a layer's *input* at the context time: source → masks → its first `effects`
/// effects (see `Renderer::layer_input`). Unlike [`layer_key`], footage layers are cached here
/// (keyed by item and source time), since Time effects read many neighbouring frames.
pub fn input_key(ctx: &EvalCtx, layer: &Layer, scale: f64, draft: bool, blur: bool, effects: usize) -> Option<u64> {
    if layer.switches.adjustment || history_unkeyable(layer, Some(effects)) {
        return None;
    }
    let base = key_any(ctx, layer, scale, draft, blur, Sources::Footage, EffectScope::First(effects))?;
    let mut h = KeyHasher(base ^ 0x5bd1_e995_7a3c_11d3);
    effects.hash(&mut h);
    Some(h.finish())
}

/// Does the layer run (among its first `effects` effects, all when `None`) an effect that reads
/// the layer at other times (Echo, Timewarp…) or its own parameters' history (stepped particle
/// systems' Birth Rate and producer position, #1373)?
fn reads_other_times(layer: &Layer, effects: Option<usize>) -> bool {
    layer.switches.effects
        && layer.effects().is_some_and(|fx| {
            fx.groups().take(effects.unwrap_or(usize::MAX)).any(|g| {
                g.enabled
                    && matches!(&g.kind, effectcraft_project::GroupKind::Effect { effect }
                        if effect.starts_with("ec.time.")
                            || effectcraft_effects::reads_param_history(effect)
                            || (!effect.starts_with("ec.") && effectcraft_effects::plugin::reads_other_times(effect)))
            })
        })
}

/// The layer reads values at other times (see [`reads_other_times`]) and has expressions
/// (outside Transform), whose results at those times the key can't see.
fn history_unkeyable(layer: &Layer, effects: Option<usize>) -> bool {
    reads_other_times(layer, effects) && layer.props.children.iter().any(|c| matches!(c, Node::Group(g) if g.match_id != "transform" && has_expression(g)))
}

/// Footage whose processed layer is cached (keyed by item and source time for all but stills):
/// - a still image (no proxy): its layer is cached like a text or shape layer, so the GPU
///   compositor uploads it once, not every frame (#1812: four 21120 px plates re-uploaded by
///   every preview worker ran the GPU out of memory);
/// - an OpenEXR sequence (no proxy, #3271): each frame is a file read whole and its effects
///   (EXtractoR, Cryptomatte, depth effects) are costly, so a processed frame is worth keeping in
///   RAM and on disk. Its entries list the frame file they read, so Reload Footage and a changed
///   file drop them as any other.
///
/// Movies and other sequences stay in the media pool only.
fn cached_footage(ctx: &EvalCtx, item: effectcraft_project::ItemId) -> bool {
    ctx.project.item(item).is_some_and(|it| {
        it.proxy.is_none()
            && matches!(&it.kind, ItemKind::Footage(f) if f.kind == FootageKind::Still
                || (f.kind == FootageKind::Sequence && f.sequence.first().is_some_and(|p| p.to_ascii_lowercase().ends_with(".exr"))))
    })
}

/// Does the layer have an animated mask that motion blur may draw at other times (Layer ▸ Mask ▸
/// Motion Blur On, or Same As Layer with the layer blurred)? Not gated by the comp's own Enable
/// Motion Blur switch: a nested comp may follow the switch of the comp it is rendered in
/// (`Renderer::comp_motion_blur`), which this key does not see, so it stays conservative.
fn mask_motion_blur(layer: &Layer, blur: bool) -> bool {
    use effectcraft_project::{GroupKind, MaskMotionBlur};
    fn animated(g: &PropGroup) -> bool {
        g.children.iter().any(|c| match c {
            Node::Prop(p) => !p.keys.is_empty() || p.has_expression(),
            Node::Group(sub) => animated(sub),
        })
    }
    layer.masks().is_some_and(|m| {
        m.groups().any(|g| match g.kind {
            GroupKind::Mask { motion_blur, .. } => (motion_blur == MaskMotionBlur::On || (motion_blur == MaskMotionBlur::SameAsLayer && blur)) && animated(g),
            _ => false,
        })
    })
}

pub(crate) fn has_expression(g: &PropGroup) -> bool {
    g.children.iter().any(|c| match c {
        Node::Prop(p) => p.has_expression(),
        Node::Group(sub) => has_expression(sub),
    })
}

/// Which layers get a cache key, beside those whose source is drawn from the project alone.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sources {
    /// Those of stills and image sequences ([`cached_footage`]).
    Stills,
    /// Those of any footage.
    Footage,
    /// A precomp layer, whose picture of its comp has this key.
    Nested(u64),
}

/// How far the effect stack reaches into a cache key. [`EffectScope::Footprint`] keys an
/// adjustment layer's footprint — its source through its masks, without any effects — so the
/// stack must not reach the key at all (#687).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum EffectScope {
    /// The whole stack (the processed layer).
    All,
    /// Only the first `n` effects (a layer's input, see [`input_key`]).
    First(usize),
    /// None of it (an adjustment layer's footprint).
    Footprint,
}

/// Cache key for an adjustment layer's footprint (its source through its masks, see
/// `Renderer::adjustment_footprint`): the GPU compositor then uploads it once, not every frame.
pub fn footprint_key(ctx: &EvalCtx, layer: &Layer, scale: f64, draft: bool, blur: bool) -> Option<u64> {
    // The footprint is the source through the masks, without the effects: a time-dependent
    // effect (Noise on a finishing adjustment layer) must not re-key it every frame (on the GPU,
    // a full-frame re-upload per frame). Shutter, paint, the comp scene and effect dependencies
    // stay out of this key too; a mask still does.
    Some(derive(key_any(ctx, layer, scale, draft, blur, Sources::Stills, EffectScope::Footprint)?, 0xf007_9417))
}

fn key_with(ctx: &EvalCtx, layer: &Layer, scale: f64, draft: bool, blur: bool) -> Option<u64> {
    if layer.switches.adjustment {
        return None;
    }
    key_any(ctx, layer, scale, draft, blur, Sources::Stills, EffectScope::All)
}

// Keep the same Debug representation as cloning the group and removing later effects.
// Direct properties belong to every prefix, even after the last retained group.
fn effect_prefix(g: &PropGroup, n: usize) -> PropGroup {
    let mut seen = 0;
    let children = g
        .children
        .iter()
        .filter(|node| {
            if matches!(node, Node::Prop(_)) {
                return true;
            }
            seen += 1;
            seen <= n
        })
        .cloned()
        .collect();
    PropGroup {
        uid: g.uid,
        match_id: g.match_id.clone(),
        name: g.name.clone(),
        kind: g.kind.clone(),
        enabled: g.enabled,
        label: g.label,
        polystar_created_as_star: g.polystar_created_as_star,
        merge_created_as_add: g.merge_created_as_add,
        children,
    }
}

#[test]
fn effect_prefix_preserves_debug_key_material() {
    let mut stack = PropGroup::new(1, "effects", "Stack");
    stack.enabled = false;
    let mut disabled = PropGroup::new(2, "first", "First");
    disabled.enabled = false;
    stack.children.push(disabled.into());
    stack.children.push(effectcraft_project::Property::new(3, "direct", "Direct", effectcraft_keyframe::Value::Scalar(-0.0)).into());
    stack.children.push(PropGroup::new(4, "second", "Second").into());
    for n in [0, 1, 2, usize::MAX] {
        let mut expected = stack.clone();
        if n < 2 {
            expected.children.remove(2);
        }
        if n == 0 {
            expected.children.remove(0);
        }
        assert_eq!(format!("{:?}", effect_prefix(&stack, n)), format!("{expected:?}"));
    }
}

/// `blur`: the layer is motion blurred in this render (`Renderer::mb_on`). `effects`: how far
/// the effect stack reaches into the key (see [`EffectScope`]).
fn key_any(ctx: &EvalCtx, layer: &Layer, scale: f64, draft: bool, blur: bool, sources: Sources, effects: EffectScope) -> Option<u64> {
    let mut h = KeyHasher(0xcbf2_9ce4_8422_2325);
    ctx.comp.frame_rate.as_f64().to_bits().hash(&mut h);
    ctx.comp.enable_frame_blending.hash(&mut h);
    dependencies::hash(&mut h, ctx, layer, effects)?;
    match &layer.source {
        LayerSource::Solid { item } => {
            let it = ctx.project.item(*item)?;
            let ItemKind::Solid(s) = &it.kind else { return None };
            hash_debug(&mut h, s);
        }
        LayerSource::Text | LayerSource::Shape => {}
        LayerSource::Footage { item } if sources == Sources::Footage || cached_footage(ctx, ctx.media_item(layer, *item)) => {
            let item = ctx.media_item(layer, *item);
            let it = ctx.project.item(item)?;
            let ItemKind::Footage(f) = &it.kind else { return None };
            hash_debug(&mut h, f);
            // A proxy (and its Use Proxy switch) changes the pixels.
            hash_debug(&mut h, &it.proxy);
            item.hash(&mut h);
            // A still is the same at every time (unless a proxy, which may be a movie, stands in).
            if f.kind != FootageKind::Still || it.proxy.is_some() {
                // A sequence frame without frame blending or fields shows one file for its whole
                // frame duration: keyed by its frame, so times within it (a faster comp, a
                // stretched layer) share the entry (#3271).
                let whole_frames = f.kind == FootageKind::Sequence
                    && it.proxy.is_none()
                    && f.fields == effectcraft_project::FieldOrder::Off
                    && crate::frames::frame_blend_mode(ctx, layer) == effectcraft_project::FrameBlend::Off;
                if whole_frames {
                    0x5e9_u16.hash(&mut h);
                    crate::frames::frame_position(ctx.source_time(layer), f.frame_rate).0.hash(&mut h);
                } else {
                    ctx.source_time(layer).0.hash(&mut h);
                }
            }
            // Frame blending mixes neighbouring source frames.
            ctx.comp.enable_frame_blending.hash(&mut h);
            hash_blend_spans(&mut h, ctx, layer);
        }
        LayerSource::Comp { .. } => match sources {
            Sources::Nested(picture) => picture.hash(&mut h),
            _ => return None,
        },
        _ => return None,
    }
    // Bit depth and colour management change the pixels.
    crate::color::Pipe::of(&ctx.project.settings).key().hash(&mut h);
    ctx.comp_id.hash(&mut h);
    ctx.comp.width.hash(&mut h);
    ctx.comp.height.hash(&mut h);
    if effects != EffectScope::Footprint && ctx.effects_in_comp(layer) {
        // Shape pixels enter the effect stack after the layer and parent transforms.
        // The tag also separates these buffers from persistent layer-space entries.
        0x7368_6170_6566_7831_u64.hash(&mut h);
        hash_debug(&mut h, &ctx.world_matrix(layer));
    }
    scale.to_bits().hash(&mut h);
    draft.hash(&mut h);
    layer.id.hash(&mut h);
    // Collapsed-instance overrides replace values without editing the nested layer, so mix them
    // into the key: a Font override, effect parameter or any other source-affecting override
    // must not reuse another instance's processed buffer.
    hash_overrides(&mut h, ctx, layer);
    hash_debug(&mut h, &layer.source);
    // (Audio, Lock and Shy don't change pixels.)
    hash_debug(&mut h, &layer.switches.pixels());
    // Mask motion blur and effects that read the shutter depend on whether the layer is motion
    // blurred in this render and on the comp's shutter. A footprint has no effects, so only its
    // masks put the shutter in the key.
    if layer.masks().is_some_and(|m| !m.children.is_empty()) || (effects != EffectScope::Footprint && layer.effects().is_some_and(|fx| !fx.children.is_empty()))
    {
        blur.hash(&mut h);
        ctx.comp.enable_motion_blur.hash(&mut h);
        ctx.comp.shutter_angle.to_bits().hash(&mut h);
        ctx.comp.shutter_phase.to_bits().hash(&mut h);
        ctx.comp.motion_blur_samples.hash(&mut h);
    }
    for c in &layer.props.children {
        // Transform is applied later; Layer Styles are keyed separately (see [`styles_key`]).
        if let Node::Group(g) = c
            && (g.match_id == "transform" || g.match_id == effectcraft_project::styles::GROUP)
        {
            continue;
        }
        // A footprint is its source through its masks: the effect stack is not in it at all.
        // A layer's input runs only its first effects: the later ones (a Puppet whose pins are
        // dragged, #212) don't change it, so it stays cached.
        if let Node::Group(g) = c
            && g.match_id == "effects"
        {
            if effects == EffectScope::Footprint {
                continue;
            }
            if let EffectScope::First(n) = effects {
                let first = effect_prefix(g, n);
                hash_debug(&mut h, &first);
                hash_values(&mut h, ctx, layer, &first);
                continue;
            }
        }
        // Static structure: values, keyframes, expressions, enabled flags, effect ids, modes.
        hash_debug(&mut h, c);
        if let Node::Group(g) = c {
            hash_values(&mut h, ctx, layer, g);
        }
    }
    // Paint strokes appear and disappear with their Duration spans (not property values).
    // A footprint does not include them.
    if effects != EffectScope::Footprint
        && layer.switches.effects
        && let Some(fx) = layer.effects()
    {
        let lt = layer.layer_time(ctx.time).seconds();
        for g in fx.groups().filter(|g| g.enabled && effectcraft_effects::paint::is_paint(g)) {
            effectcraft_effects::paint::cache_key(g, lt).0.hash(&mut h);
        }
    }
    // Mask motion blur draws animated masks at the shutter's other times too: their values at
    // this time don't tell two frames apart (a hold before a move).
    if mask_motion_blur(layer, blur) {
        layer.layer_time(ctx.time).0.hash(&mut h);
    }
    if time_dependent(layer, effects != EffectScope::Footprint) {
        layer.layer_time(ctx.time).0.hash(&mut h);
        // Effects also see the layer's time mapping.
        layer.start_time.0.hash(&mut h);
        layer.stretch.to_bits().hash(&mut h);
    }
    // Effects that see the comp camera or lights (#397) change when they or the layer move.
    if effects != EffectScope::Footprint && reads_comp_scene(layer) {
        hash_debug(&mut h, &crate::comp_scene(ctx, layer));
    }
    Some(h.finish())
}

/// Does the layer read another layer through an enabled effect's layer parameter (Gradient Wipe,
/// Set Matte…)? Those layers are drawn by the reading layer's renderer, so the switches it
/// passes down belong in the key (`Renderer::nested_look`).
pub(crate) fn reads_layers(ctx: &EvalCtx, layer: &Layer) -> bool {
    /// Whether any enabled layer-valued property of `layer` points at another layer.
    fn reads(ctx: &EvalCtx, layer: &Layer, g: &PropGroup, depth: usize) -> bool {
        depth < 32
            && g.children.iter().any(|n| match n {
                Node::Prop(p) => matches!(p.value, Value::Layer(_)) && ctx.value(layer, p).as_layer().is_some_and(|id| id != layer.id.0),
                Node::Group(sub) => sub.enabled && reads(ctx, layer, sub, depth + 1),
            })
    }
    layer.switches.effects && layer.effects().is_some_and(|fx| fx.groups().any(|g| g.enabled && reads(ctx, layer, g, 0)))
}

/// Does the layer run an effect that reads the comp camera or lights (Card Dance, CC Particle
/// World…)?
fn reads_comp_scene(layer: &Layer) -> bool {
    layer.switches.effects
        && layer.effects().is_some_and(|fx| {
            fx.groups().any(|g| {
                g.enabled
                    && matches!(&g.kind, effectcraft_project::GroupKind::Effect { effect } if effectcraft_effects::READS_COMP_SCENE.contains(&effect.as_str()))
            })
        })
}

/// Cache key for the styled layer (content key + the layer's blend mode, which decides whether
/// the outside of a Stroke is in the body or a pass + the Layer Styles group: structure, eye
/// switches, values, keyframes, expressions and their values at the context time — Global Light
/// included, as every layer mirrors it in its Blending Options).
pub fn styles_key(ctx: &EvalCtx, layer: &Layer, content_key: u64) -> u64 {
    let mut h = KeyHasher(content_key ^ 0x9e37_79b9_7f4a_7c15);
    layer.blend_mode.hash(&mut h);
    if let Some(g) = layer.layer_styles() {
        hash_debug(&mut h, g);
        hash_values(&mut h, ctx, layer, g);
    }
    h.finish()
}

/// A sub-key of `key` (styled layer passes, flattened buffer).
pub fn derive(key: u64, i: u64) -> u64 {
    let mut h = KeyHasher(key);
    i.hash(&mut h);
    h.finish()
}

enum Victim {
    Layer(u64),
    Matte(usize),
}

/// The layer cache in the common memory budget (#3271, #3298): each buffer is worth what
/// rendering it took (or reading it from the disk cache), per byte.
impl crate::memory::MemoryHolder for LayerCache {
    fn name(&self) -> &'static str {
        "layer cache"
    }
    fn bytes(&self) -> usize {
        self.inner.lock().map(|g| g.bytes).unwrap_or(0)
    }
    /// Its least recently used buffer nobody else holds (dropping one a render holds would free
    /// nothing yet), with what rendering it took.
    fn oldest(&self) -> Option<crate::memory::Candidate> {
        Some(self.inner.lock().ok()?.oldest_free()?.1)
    }
    fn drop_oldest(&self) -> usize {
        let Ok(mut g) = self.inner.lock() else { return 0 };
        match g.oldest_free() {
            Some((Victim::Layer(k), _)) => g.evict(k),
            Some((Victim::Matte(i), _)) => g.drop_matte(i),
            None => 0,
        }
    }
    fn refills(&self) -> u64 {
        self.inner.lock().map(|g| g.refills).unwrap_or(0)
    }
}

#[cfg(test)]
mod shared_insert_tests {
    use std::sync::Arc;

    use super::LayerCache;
    use effectcraft_effects::Buf;
    use effectcraft_raster::Image;

    /// Bytes are made for a picture that is used again, are counted, and leave with it.
    #[test]
    fn pictures_used_again_are_kept_in_bytes_too() {
        let cache = LayerCache::new(1 << 20);
        let mut img = Image::new(40, 4);
        img.set(3, 2, [0.2, 0.4, 0.0, 1.0]);
        let buf = Arc::new(Buf { img, offset: [0.0; 2], scale: 1.0 });
        cache.insert(7, buf.clone(), Default::default());
        assert!(cache.bytes_of(7, &buf).is_none(), "nobody asked for it again");
        let before = cache.stats().bytes;
        cache.get(7);
        assert!(cache.bytes_of(7, &Arc::new((*buf).clone())).is_none(), "another picture");
        let bytes = cache.bytes_of(7, &buf).expect("it holds whole steps");
        assert_eq!(cache.stats().bytes, before + bytes.size());
        cache.set_budget(0);
        assert_eq!(cache.stats().bytes, 0);
    }

    #[test]
    fn a_repeated_layer_scan_over_budget_keeps_reusable_pixels() {
        let bytes = 4 * 4 * std::mem::size_of::<effectcraft_raster::Px>();
        let cache = LayerCache::new(16 * bytes);
        for pass in 0..3 {
            let before = cache.stats().hits;
            for layer in 0..40 {
                let key = if pass == 2 && layer == 39 { 100 } else { layer };
                let (buf, _) = cache.get(key).unwrap_or_else(|| {
                    let mut img = Image::new(4, 4);
                    img.set(0, 0, [key as f32, 0.0, 0.0, 1.0]);
                    let buf = Arc::new(Buf { img, offset: [0.0; 2], scale: 1.0 });
                    cache.insert_mem(key, buf, Default::default(), Some(std::time::Duration::from_micros(20)))
                });
                assert_eq!(buf.img.data[0][0], key as f32);
                assert!(cache.stats().bytes <= cache.budget());
            }
            if pass > 0 {
                assert!(cache.stats().hits - before >= 8, "at least half a cacheful survives a scan");
            }
        }
        cache.set_budget(4 * bytes);
        assert!(cache.stats().bytes <= 4 * bytes);
        cache.clear();
        assert_eq!(cache.stats().entries, 0);
        assert_eq!(cache.inner.lock().unwrap().scan_until, 0);
    }

    #[test]
    fn buffers_not_asked_for_again_keep_to_their_limit_until_they_are_missed() {
        let bytes = 4 * 4 * std::mem::size_of::<effectcraft_raster::Px>();
        let cache = LayerCache::new(64 * bytes);
        cache.limit_unused(4 * bytes);
        let draw = |key| {
            cache.get(key).unwrap_or_else(|| cache.insert(key, Arc::new(Buf { img: Image::new(4, 4), offset: [0.0; 2], scale: 1.0 }), Default::default()))
        };
        // A still layer among layers drawn once: it stays, they go.
        for frame in 1..=30 {
            draw(0);
            draw(frame);
        }
        assert!(cache.holds(0) && cache.holds(30) && !cache.holds(10));
        assert!(cache.stats().bytes <= 5 * bytes);
        // The same frames over and over: soon all of them are kept.
        for _ in 0..6 {
            (1..=30).for_each(|frame| drop(draw(frame)));
        }
        let hits = cache.stats().hits;
        (1..=30).for_each(|frame| drop(draw(frame)));
        assert_eq!(cache.stats().hits, hits + 30);
        // What a batch of frames shared goes once later batches do without it; what they all use
        // stays.
        let cache = LayerCache::new(64 * bytes);
        cache.limit_unused(4 * bytes);
        let draw = |key| {
            cache.get(key).unwrap_or_else(|| cache.insert(key, Arc::new(Buf { img: Image::new(4, 4), offset: [0.0; 2], scale: 1.0 }), Default::default()))
        };
        for batch in 1..=30 {
            cache.next_batch();
            for _ in 0..3 {
                draw(0);
                draw(batch);
            }
        }
        assert!(cache.holds(0) && cache.holds(30) && !cache.holds(10));
        // Also a loop longer than the keys kept to tell a refill.
        let cache = LayerCache::new(1000 * bytes);
        cache.limit_unused(4 * bytes);
        let lap = || {
            (0..400)
                .filter(|key| cache.get(*key).is_none())
                .for_each(|key| drop(cache.insert(key, Arc::new(Buf { img: Image::new(4, 4), offset: [0.0; 2], scale: 1.0 }), Default::default())))
        };
        (0..3).for_each(|_| lap());
        let misses = cache.stats().misses;
        lap();
        assert_eq!(cache.stats().misses, misses);
    }

    #[test]
    fn short_protection_keeps_the_previous_batch_and_backs_off_on_a_loop() {
        let bytes = 4 * 4 * std::mem::size_of::<effectcraft_raster::Px>();
        for short in [false, true] {
            let cache = LayerCache::new(64 * bytes);
            if short {
                cache.set_unused_limit(bytes, 1);
            } else {
                cache.limit_unused(bytes);
            }
            let draw = |key| {
                cache.get(key).unwrap_or_else(|| {
                    let buf = Arc::new(Buf { img: Image::new(4, 4), offset: [0.0; 2], scale: 1.0 });
                    cache.insert(key, buf, Default::default())
                })
            };
            // Each batch shares one moving picture and touches the same still. Each is
            // asked for twice in a row, so it counts as reused before the next new
            // picture arrives: interleaving the first asks would evict each other
            // under the one-picture unused limit and trip the loop back-off (the
            // limit doubles when a dropped picture is asked for again), which is
            // the behaviour exercised separately below.
            for batch in 1..=3 {
                cache.next_batch();
                if batch == 3 {
                    assert!(cache.holds(1), "an old picture still fits until another needs the space");
                }
                for _ in 0..2 {
                    draw(0);
                }
                for _ in 0..2 {
                    draw(batch);
                }
            }
            assert!(cache.holds(0) && cache.holds(2) && cache.holds(3));
            assert_eq!(cache.holds(1), !short);
            if short {
                // Loop back to the dropped picture. Two new single-use pictures now fit,
                // and batch two's picture survives despite two batches without a touch.
                draw(1);
                draw(1);
                for batch in 4..=5 {
                    cache.next_batch();
                    draw(batch);
                }
                assert!(cache.holds(2) && cache.holds(4) && cache.holds(5));
            }
        }
    }

    #[test]
    fn scan_eviction_prefers_expensive_layers_and_returns_to_lru() {
        let bytes = 4 * 4 * std::mem::size_of::<effectcraft_raster::Px>();
        let cache = LayerCache::new(4 * bytes);
        let put = |key, micros| {
            assert!(cache.get(key).is_none());
            let buf = Arc::new(Buf { img: Image::new(4, 4), offset: [0.0; 2], scale: 1.0 });
            cache.insert_mem(key, buf, Default::default(), Some(std::time::Duration::from_micros(micros)));
        };
        // Overflow to three entries. A refill of 1 signals a scan.
        for key in 1..=5 {
            put(key, if key == 3 { 1000 } else { 1 });
        }
        put(1, 1);
        put(2, 1);
        assert!(cache.holds(3), "the oldest, expensive layer survives the refill");
        for key in 6..=15 {
            put(key, 1);
        }
        assert!(!cache.holds(3), "the old working set gives way to new layers");
    }

    /// #3301 review: the memory accountant is offered only buffers nobody else holds; dropping
    /// one a render still holds would free nothing, and its bytes would be counted as freed.
    #[test]
    fn a_buffer_held_elsewhere_is_not_offered_to_the_accountant() {
        use crate::memory::MemoryHolder;
        let cache = LayerCache::default();
        let buf = || Arc::new(Buf { img: Image::new(4, 4), offset: [0.0; 2], scale: 1.0 });
        let held = cache.insert(1, buf(), Default::default()).0;
        drop(cache.insert(2, buf(), Default::default()));
        let bytes = cache.bytes();
        let freed = cache.drop_oldest();
        assert!(freed > 0 && cache.get(1).is_some() && cache.get(2).is_none(), "the free one goes, the held one stays");
        assert_eq!(cache.bytes(), bytes - freed);
        assert!(cache.oldest().is_none() && cache.drop_oldest() == 0, "only a held buffer left");
        drop(held);
        assert!(cache.drop_oldest() > 0, "let go: offered");
    }

    /// Two renders of one layer kept under one key: the buffer kept first stays in the cache.
    #[test]
    fn the_later_insert_does_not_replace_the_stored_buffer() {
        let cache = LayerCache::default();
        let buf = || Arc::new(Buf { img: Image::new(4, 4), offset: [0.0; 2], scale: 1.0 });
        let (a, b) = (buf(), buf());
        cache.insert(3, a.clone(), Default::default());
        cache.insert(3, b, Default::default());
        assert!(Arc::ptr_eq(&cache.get(3).unwrap().0, &a));
    }

    /// The browser's store (#3184): a fetched entry is used only while the files it lists are
    /// unchanged (here from memory, through the hook), and comes with them; one made of files
    /// that changed is dropped and counts as a miss, so the buffer rendered again is queued over
    /// it. A buffer whose files can't all be named is not queued at all.
    #[test]
    fn the_prefetch_store_checks_the_files_of_its_entries() {
        use super::{LayerStore, PrefetchStore};
        use crate::disk_cache::{EntryFiles, layer_disk_key, layer_entry};
        use crate::reads::{FileStamp, ReadFile, ReadFiles};
        let buf = || Buf { img: Image::new(2, 2), offset: [0.0; 2], scale: 1.0 };
        let files: ReadFiles = [ReadFile::new("/v.png", FileStamp::Virtual)].into_iter().collect();
        let (one, two) = (|_: &str| Some((3, 1)), |_: &str| Some((3, 2)));
        let entry = layer_entry(&buf(), &EntryFiles::of(&files, Some(&one)).unwrap());
        let store = PrefetchStore::new(1 << 20).with_min_ms(0);
        assert!(store.provide(5, &entry));
        assert!(!store.provide(6, b"damaged"));
        let (_, got) = store.get_layer(5, Some(&one)).unwrap();
        assert_eq!(got, files);
        assert_eq!(store.take_hits(), [5]);
        // The file changed: a miss, forgotten, and the new buffer is queued over it.
        assert!(store.get_layer(5, Some(&two)).is_none());
        assert!(!store.has(5));
        assert_eq!(store.take_misses(), [5]);
        store.put_layer(5, &Arc::new(buf()), &EntryFiles::of(&files, Some(&two)).unwrap(), 0);
        assert_eq!(store.take_writes().len(), 1, "written over the changed entry");
        // Through the layer cache: a hit reports its files; incomplete lists are not queued.
        let cache = LayerCache::default();
        let store = Arc::new(PrefetchStore::new(1 << 20).with_min_ms(0));
        cache.set_store(Some(store.clone()));
        cache.set_virtual_id(Some(Arc::new(one)));
        assert!(store.provide(layer_disk_key(9), &entry));
        let (_, from_store) = cache.get(9).unwrap();
        assert!(*from_store == files && from_store.is_complete());
        let mut incomplete = files.clone();
        incomplete.mark_incomplete();
        assert!(cache.get(10).is_none());
        cache.insert(10, Arc::new(buf()), Arc::new(incomplete));
        assert!(cache.get(11).is_none());
        cache.insert(11, Arc::new(buf()), Arc::new(files.clone()));
        let written: Vec<u128> = store.take_writes().into_iter().map(|w| w.0).collect();
        assert_eq!(written, [layer_disk_key(11)], "only the buffer whose files are all named");
    }

    /// A layer buffer whose render started before Reload Footage dropped its file (#3184) is
    /// not written to the disk cache when it is kept afterwards; one whose render started after
    /// the drop is.
    #[test]
    fn a_buffer_rendered_across_a_drop_is_not_written() {
        use crate::disk_cache::{DiskCache, Kind, layer_disk_key};
        use crate::reads::{FileStamp, ReadFile, ReadLog};
        let dir = tempfile::tempdir().unwrap();
        let dc = DiskCache::open(dir.path(), 1 << 30).unwrap();
        dc.set_min_layer_ms(0);
        let cache = LayerCache::default();
        cache.set_disk(Some(dc.clone()));
        let buf = || Arc::new(Buf { img: Image::new(2, 2), offset: [0.0; 2], scale: 1.0 });
        // A render's files, read after it took the drop generation (`Renderer::recorded`).
        let render = || {
            let log = ReadLog::starting_at(cache.drop_generation().unwrap());
            move || {
                log.note(ReadFile::new("/a.png", FileStamp::Native { len: 3, modified: Some(1) }));
                Arc::new(log.into_files())
            }
        };
        // The miss starts the render; the file is reloaded before the buffer is kept.
        assert!(cache.get(1).is_none());
        let a = render();
        dc.drop_files(["/a.png"]);
        dc.flush();
        // Another render of the same key starts after the drop, while the first one still runs
        // (its miss must not lend the first render its generation).
        assert!(cache.get(1).is_none());
        let b = render();
        let (stale, _) = cache.insert(1, buf(), a());
        dc.flush();
        assert!(!dc.contains(Kind::Layer, layer_disk_key(1)), "made of the file as it was before the drop");
        // Not kept in memory either: the second render keeps its own buffer, and writes it.
        let fresh = buf();
        let (kept, _) = cache.insert(1, fresh.clone(), b());
        assert!(Arc::ptr_eq(&kept, &fresh) && !Arc::ptr_eq(&kept, &stale));
        // A render of another key after the drop.
        assert!(cache.get(2).is_none());
        cache.insert(2, buf(), render()());
        dc.flush();
        assert!(dc.contains(Kind::Layer, layer_disk_key(1)), "the render after the drop");
        assert!(dc.contains(Kind::Layer, layer_disk_key(2)));
        // A list that doesn't say when its reads began counts as made before the drop.
        assert!(cache.get(3).is_none());
        cache.insert(3, buf(), Arc::new([ReadFile::new("/a.png", FileStamp::Native { len: 3, modified: Some(1) })].into_iter().collect()));
        dc.flush();
        assert!(!dc.contains(Kind::Layer, layer_disk_key(3)));
        drop((cache, dc));
    }

    /// A disk cache whose layer writes stop at a barrier until the test lets them go on.
    struct PausedWrites {
        dc: Arc<crate::disk_cache::DiskCache>,
        arrived: std::sync::Barrier,
        go_on: std::sync::Barrier,
    }

    impl super::LayerStore for PausedWrites {
        fn get_layer(&self, key: u128, virtual_id: Option<crate::disk_cache::VirtualFileId<'_>>) -> Option<(Arc<Buf>, crate::reads::ReadFiles)> {
            super::LayerStore::get_layer(&*self.dc, key, virtual_id)
        }
        fn put_layer(&self, key: u128, buf: &Arc<Buf>, files: &crate::disk_cache::EntryFiles, since: u64) {
            self.arrived.wait();
            self.go_on.wait();
            super::LayerStore::put_layer(&*self.dc, key, buf, files, since);
        }
        fn drop_generation(&self) -> u64 {
            self.dc.drop_generation()
        }
        fn dropped_since(&self, files: &crate::reads::ReadFiles, since: u64) -> bool {
            self.dc.dropped_since(files, since)
        }
    }

    /// Reload Footage while a render from before it is writing its buffer: the cache is cleared
    /// and the file dropped after the buffer passed its check, before it is kept. The buffer
    /// then reaches memory after the purge, but it is never served, and a render after the drop
    /// keeps its own buffer (#3191 review).
    #[test]
    fn a_buffer_kept_after_the_purge_of_a_reload_is_not_served() {
        use crate::reads::{FileStamp, ReadFile, ReadLog};
        let dir = tempfile::tempdir().unwrap();
        let dc = crate::disk_cache::DiskCache::open(dir.path(), 1 << 30).unwrap();
        let store = Arc::new(PausedWrites { dc: dc.clone(), arrived: std::sync::Barrier::new(2), go_on: std::sync::Barrier::new(2) });
        let cache = Arc::new(LayerCache::default());
        cache.set_store(Some(store.clone()));
        let buf = || Arc::new(Buf { img: Image::new(2, 2), offset: [0.0; 2], scale: 1.0 });
        let files = |cache: &LayerCache| {
            let log = ReadLog::starting_at(cache.drop_generation().unwrap());
            log.note(ReadFile::new("/a.png", FileStamp::Native { len: 3, modified: Some(1) }));
            Arc::new(log.into_files())
        };
        // The old render: a miss, its reads, then its insert, which stops in the disk write.
        assert!(cache.get(1).is_none());
        let old_files = files(&cache);
        let old = buf();
        let writer = {
            let (cache, old) = (cache.clone(), old.clone());
            std::thread::spawn(move || cache.insert(1, old, old_files))
        };
        store.arrived.wait();
        // Reload Footage meanwhile: the layer cache is purged and the file dropped.
        cache.clear();
        dc.drop_files(["/a.png"]);
        dc.flush();
        store.go_on.wait();
        let _ = writer.join().unwrap();
        dc.flush();
        assert!(!dc.contains(crate::disk_cache::Kind::Layer, crate::disk_cache::layer_disk_key(1)), "not on disk");
        assert!(cache.get(1).is_none(), "the old pixels are not served from memory");
        // A render after the drop keeps its own buffer.
        let fresh = buf();
        let new_files = files(&cache);
        let mut kept = None;
        std::thread::scope(|s| {
            s.spawn(|| {
                store.arrived.wait();
                store.go_on.wait();
            });
            kept = Some(cache.insert(1, fresh.clone(), new_files).0);
        });
        let kept = kept.unwrap();
        assert!(Arc::ptr_eq(&kept, &fresh) && !Arc::ptr_eq(&kept, &old));
        assert!(Arc::ptr_eq(&cache.get(1).unwrap().0, &fresh));
    }

    /// A render that gets another render's buffer gets that buffer's files too (#3184): when a
    /// file changed between the two reads, its frame lists the file with both identities, so the
    /// list is incomplete and the frame is not kept on disk with the new identity and the old
    /// pixels.
    #[test]
    fn the_buffer_kept_first_brings_its_files() {
        use crate::reads::{FileStamp, ReadFile, ReadFiles, ReadLog};
        use crate::{NoFootage, RenderOpts, Renderer};
        let cache = LayerCache::default();
        let buf = || Arc::new(Buf { img: Image::new(4, 4), offset: [0.0; 2], scale: 1.0 });
        let files = |len| Arc::new([ReadFile::new("/a.png", FileStamp::Native { len, modified: Some(1) })].into_iter().collect::<ReadFiles>());
        let (first, second) = (files(1), files(2));
        let a = buf();
        cache.insert(3, a.clone(), first.clone());
        let project = effectcraft_project::Project::default();
        let log = ReadLog::new();
        let mut r = Renderer::new(&project, &NoFootage, RenderOpts::default());
        r.cache = Some(&cache);
        r.reads = Some(&log);
        // (what `Renderer::recorded` noted for the second render)
        log.note_all(&second);
        let (kept, kept_files) = r.keep(Some(3), buf(), &second);
        assert!(Arc::ptr_eq(&kept, &a));
        assert_eq!(kept_files, first);
        assert!(!log.files().is_complete());
        // The same files: nothing changes.
        let same = ReadLog::new();
        r.reads = Some(&same);
        same.note_all(&first);
        let _ = r.keep(Some(3), buf(), &files(1));
        assert!(same.files().is_complete());
    }
}
