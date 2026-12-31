//! The decoded animated GIFs and WebPs of a pool, by path. Each is held whole (up to
//! [`MAX_BYTES`](crate::gif_anim::MAX_BYTES)) outside the frame cache's budget.
//!
//! With the opt-in memory governor ([`effectcraft_render::memory::governor_enabled`]) the store
//! also registers with the memory accountant. A decode is then charged at the size its headers
//! promise before it starts, so the other caches make room first and a second decode sees it. Under
//! pressure animations go like any other cached item, except those in use: a frame needs its whole
//! animation, so dropping one that plays would decode the file again for every frame.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use effectcraft_render::memory::{Accountant, Candidate, MemoryHolder, tick};
use effectcraft_render::reads::ReadFile;

use crate::Result;
use crate::gif_anim::Anim;
use crate::pool::lock;

/// An animation used this recently (in [`tick`]'s microseconds) is in use.
const IN_USE: u64 = 2_000_000;

/// What a load gave: the animation (or why not) and the file it was read from.
type Loaded = (std::result::Result<Arc<Anim>, String>, ReadFile);

#[derive(Default)]
struct Entry {
    loaded: OnceLock<Loaded>,
    /// What the decode in progress is charged, until `loaded` is there.
    pending: AtomicUsize,
    used: AtomicU64,
    cost_us: AtomicU64,
}

impl Entry {
    // One or the other, never both or neither: publishing the animation retires the estimate.
    fn bytes(&self) -> usize {
        match self.loaded.get() {
            Some((Ok(anim), _)) => anim.bytes(),
            Some((Err(_), _)) => 0,
            None => self.pending.load(Ordering::Relaxed),
        }
    }
}

#[derive(Default)]
pub(crate) struct AnimStore {
    entries: Mutex<HashMap<Arc<str>, Arc<Entry>>>,
    /// The accountant decodes are charged to (`None`: the governor is off).
    accountant: Option<&'static Accountant>,
}

impl AnimStore {
    /// A store registered with `accountant`.
    pub(crate) fn governed(accountant: &'static Accountant) -> Arc<Self> {
        let store = Arc::new(Self { entries: Mutex::default(), accountant: Some(accountant) });
        let holder: Arc<dyn MemoryHolder> = store.clone();
        accountant.register(&holder);
        store
    }

    /// The animation at `path`. The first caller reads and decodes it, outside the map's lock;
    /// callers asking for the same file meanwhile wait for that. A failure is kept too.
    pub(crate) fn get(&self, path: &Arc<str>, read: impl FnOnce() -> (Result<Arc<[u8]>>, ReadFile)) -> Loaded {
        let entry = lock(&self.entries).entry(path.clone()).or_default().clone();
        let mut decoded = false;
        let loaded = entry.loaded.get_or_init(|| {
            decoded = true;
            let (bytes, file) = read();
            if let (Some(accountant), Ok(bytes)) = (self.accountant, &bytes) {
                self.make_room(accountant, path, &entry, Anim::promised_bytes(bytes));
            }
            let started = tick();
            let loaded = bytes.and_then(|bytes| Anim::load(&bytes)).map(Arc::new).map_err(|e| {
                log::warn!("media: cannot decode {path}: {e}");
                e.to_string()
            });
            entry.cost_us.store(tick().saturating_sub(started), Ordering::Relaxed);
            (loaded, file)
        });
        entry.used.store(tick(), Ordering::Relaxed);
        if decoded && let Some(accountant) = self.accountant {
            // (the headers may have promised less)
            accountant.note_growth(entry.bytes().saturating_sub(entry.pending.load(Ordering::Relaxed)));
        }
        // Cloned while `entry` is still held: `evictable` sees one or the other.
        loaded.clone()
    }

    /// Charge a decode of `bytes`, then let the caches give way. The footage has to be shown
    /// even when they can't free enough, so that is reported and the decode goes on.
    fn make_room(&self, accountant: &Accountant, path: &str, entry: &Entry, bytes: usize) {
        entry.pending.store(bytes, Ordering::Relaxed);
        accountant.balance();
        let (total, budget) = (accountant.total(), accountant.budget());
        if total > budget {
            log::info!(target: "effectcraft_media", "memory governor: decoding {path} ({bytes} bytes) with the caches {} bytes over their budget", total - budget);
        }
    }

    pub(crate) fn forget(&self, path: &str) {
        lock(&self.entries).remove(path);
    }

    pub(crate) fn clear(&self) {
        lock(&self.entries).clear();
    }

    /// The least recently used animation nobody uses at `now`.
    fn evictable(entries: &HashMap<Arc<str>, Arc<Entry>>, now: u64) -> Option<(&Arc<str>, Candidate)> {
        entries
            .iter()
            .filter_map(|(path, entry)| {
                let (Ok(anim), _) = entry.loaded.get()? else { return None };
                let used = entry.used.load(Ordering::Relaxed);
                let idle = Arc::strong_count(entry) == 1 && Arc::strong_count(anim) == 1 && now.saturating_sub(used) > IN_USE;
                idle.then(|| (path, Candidate::new(used, anim.bytes(), entry.cost_us.load(Ordering::Relaxed))))
            })
            .min_by_key(|(_, c)| c.used)
    }

    fn drop_idle(&self, now: u64) -> usize {
        let mut entries = lock(&self.entries);
        let Some((path, candidate)) = Self::evictable(&entries, now).map(|(p, c)| (p.clone(), c)) else { return 0 };
        entries.remove(&path);
        candidate.bytes
    }
}

impl MemoryHolder for AnimStore {
    fn name(&self) -> &'static str {
        "Animated images"
    }

    fn bytes(&self) -> usize {
        lock(&self.entries).values().map(|e| e.bytes()).fold(0, usize::saturating_add)
    }

    fn oldest(&self) -> Option<Candidate> {
        Self::evictable(&lock(&self.entries), tick()).map(|(_, c)| c)
    }

    fn drop_oldest(&self) -> usize {
        self.drop_idle(tick())
    }
}

#[cfg(test)]
mod tests {
    use effectcraft_render::reads::FileStamp;

    use super::*;

    /// A `w` by `w` GIF of `frames` frames.
    fn gif(w: u16, frames: usize) -> Arc<[u8]> {
        let mut out = Vec::new();
        {
            let mut enc = gif::Encoder::new(&mut out, w, w, &[]).unwrap();
            for i in 0..frames {
                let mut f = gif::Frame::from_rgb(w, w, &[i as u8, 0, 0].repeat(usize::from(w) * usize::from(w)));
                f.delay = 5;
                enc.write_frame(&f).unwrap();
            }
        }
        out.into()
    }

    fn load(store: &AnimStore, path: &str, bytes: &Arc<[u8]>) -> Arc<Anim> {
        store.get(&path.into(), || (Ok(bytes.clone()), ReadFile::new("a.gif", FileStamp::Virtual))).0.unwrap()
    }

    /// Another cache, holding one item that costs nothing to make again.
    struct Idle(AtomicUsize);

    impl MemoryHolder for Idle {
        fn name(&self) -> &'static str {
            "idle"
        }
        fn bytes(&self) -> usize {
            self.0.load(Ordering::Relaxed)
        }
        fn oldest(&self) -> Option<Candidate> {
            (self.bytes() > 0).then(|| Candidate::new(0, self.bytes(), 0))
        }
        fn drop_oldest(&self) -> usize {
            self.0.swap(0, Ordering::Relaxed)
        }
    }

    #[test]
    fn a_decode_is_charged_and_makes_room_before_it_starts() {
        static ACCOUNTANT: Accountant = Accountant::new(usize::MAX);
        let bytes = gif(16, 4);
        let promised = Anim::promised_bytes(&bytes);
        let idle = Arc::new(Idle(AtomicUsize::new(promised)));
        let holder: Arc<dyn MemoryHolder> = idle.clone();
        ACCOUNTANT.register(&holder);
        let store = AnimStore::governed(&ACCOUNTANT);
        // Room for either, not both.
        ACCOUNTANT.set_budget(promised + promised / 2);
        assert!(idle.bytes() > 0);
        let entry = lock(&store.entries).entry("a.gif".into()).or_default().clone();
        store.make_room(&ACCOUNTANT, "a.gif", &entry, promised);
        assert_eq!(idle.bytes(), 0, "the idle cache gave way before the decode");
        assert_eq!(ACCOUNTANT.total(), promised);
        drop(entry);
        let anim = load(&store, "a.gif", &bytes);
        assert_eq!(ACCOUNTANT.total(), anim.bytes(), "the estimate retired with the decode");
    }

    #[test]
    fn only_animations_nobody_uses_are_dropped_the_oldest_first() {
        static ACCOUNTANT: Accountant = Accountant::new(usize::MAX);
        let store = AnimStore::governed(&ACCOUNTANT);
        let (small, large) = (gif(8, 2), gif(8, 5));
        let first = load(&store, "first.gif", &small);
        let second = load(&store, "second.gif", &large).bytes();
        assert_eq!(store.drop_idle(tick()), 0, "both were just used");
        let later = tick() + 2 * IN_USE;
        assert_eq!(store.drop_idle(later), second, "the older one is still borrowed");
        let bytes = first.bytes();
        drop(first);
        assert_eq!(store.drop_idle(later), bytes);
        assert_eq!(store.bytes(), 0);
        assert_eq!(load(&store, "first.gif", &small).bytes(), bytes, "a dropped animation loads again");
    }

    #[test]
    fn a_file_that_cannot_be_decoded_leaves_no_charge() {
        static ACCOUNTANT: Accountant = Accountant::new(usize::MAX);
        let store = AnimStore::governed(&ACCOUNTANT);
        let mut bytes = gif(8, 3).to_vec();
        bytes.truncate(20);
        assert!(store.get(&"cut.gif".into(), || (Ok(bytes.into()), ReadFile::new("a.gif", FileStamp::Virtual))).0.is_err());
        assert_eq!(ACCOUNTANT.total(), 0);
    }
}
