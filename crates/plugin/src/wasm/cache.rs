//! Process-local wasmi translations. Never retain a store, instance or guest memory.
use std::collections::VecDeque;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Mutex;

use wasmi::Module;

// Source bytes are an admission weight, not a measurement of wasmi's heap usage.
pub(super) static MODULES: Cache = Cache::new(16, 8 << 20);

struct Entry {
    hash: u64,
    bytes: Box<[u8]>,
    module: Module,
}

pub(super) struct Cache {
    entries: Mutex<VecDeque<Entry>>,
    slots: usize,
    budget: usize,
}

impl Cache {
    pub(super) const fn new(slots: usize, budget: usize) -> Self {
        Self { entries: Mutex::new(VecDeque::new()), slots, budget }
    }

    pub(super) fn key(&self, bytes: &[u8]) -> Option<u64> {
        (bytes.len() <= self.budget).then(|| {
            let mut h = DefaultHasher::new();
            bytes.hash(&mut h);
            h.finish()
        })
    }

    pub(super) fn get(&self, hash: u64, bytes: &[u8]) -> Option<Module> {
        let mut entries = self.entries.lock().ok()?;
        // A hash collision must never select another effect.
        let pos = entries.iter().position(|e| e.hash == hash && &*e.bytes == bytes)?;
        let entry = entries.remove(pos)?;
        let module = entry.module.clone();
        entries.push_front(entry);
        Some(module)
    }

    // Called only after a successful load. Compilation and guest calls run outside the lock.
    pub(super) fn admit(&self, hash: u64, bytes: &[u8], module: &Module) {
        let Ok(mut entries) = self.entries.lock() else { return };
        if entries.iter().any(|e| e.hash == hash && &*e.bytes == bytes) {
            return;
        }
        let mut weight = entries.iter().map(|e| e.bytes.len()).sum::<usize>() + bytes.len();
        while entries.len() >= self.slots || weight > self.budget {
            let Some(old) = entries.pop_back() else { return };
            weight -= old.bytes.len();
        }
        entries.push_front(Entry { hash, bytes: bytes.into(), module: module.clone() });
    }
}
