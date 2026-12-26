//! Opt-in Linux MOV sample cache. EFFECTCRAFT_SEGMENT_CACHE must name an
//! absolute, trusted private directory. EFFECTCRAFT_SEGMENT_VERIFY=1 makes
//! every would-be hit render and encode again, failing on a byte mismatch.
//!
//! Use the same local directory and executable across exports. This stores
//! video content in effectcraft-prores-v1 (512 MiB, at most 8192 samples).
//! No cache for sinks, MCP, or targets without the Linux build fingerprint.
//! A strict CPU-only composition of independent solids and shapes can skip
//! rendering. Everything else still renders and keys on final RGBA. Audio,
//! muxing, progress, cancellation and publication stay with the movie job.
//! Inter codecs need independent GOPs and a rate-control contract before
//! they can participate. Never replay a P/B sample through this path.

mod key;
mod store;

use std::collections::VecDeque;
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use effectcraft_project::Comp;
use rayon::prelude::*;
use sha2::{Digest, Sha256};

use self::key::{Key, Keys};
use self::store::Store;
use super::{Batch, Packet, Pixels, independent_sample};
use crate::{Cx, ExportError, OutputFormat, Result};

#[cfg(test)]
mod tests;

// Hash the running image, even after an in-place upgrade of the application.
// This also separates different renderer/codec builds of the same app version.
fn running_build() -> Option<Key> {
    static BUILD: std::sync::OnceLock<Option<Key>> = std::sync::OnceLock::new();
    *BUILD.get_or_init(|| {
        let mut file = std::fs::File::open("/proc/self/exe").ok()?;
        let mut hash = Sha256::new();
        let mut buf = vec![0; 64 << 10];
        loop {
            let n = file.read(&mut buf).ok()?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
        }
        Some(hash.finalize().into())
    })
}

pub(super) struct Cache {
    keys: Keys,
    store: Store,
    verify: bool,
    early: AtomicU64,
    late: AtomicU64,
}

impl Cache {
    pub fn configured(job: &Cx, comp: &Comp, size: (u32, u32)) -> Option<Arc<Self>> {
        if job.output.format != OutputFormat::ProRes || job.sink.is_some() {
            return None;
        }
        let root = PathBuf::from(std::env::var_os("EFFECTCRAFT_SEGMENT_CACHE")?);
        if !root.is_absolute() || std::env::args_os().any(|arg| arg == "mcp" || arg.as_encoded_bytes().starts_with(b"--automation-")) {
            return None;
        }
        let verify = std::env::var("EFFECTCRAFT_SEGMENT_VERIFY").as_deref() == Ok("1");
        let keys = Keys::new(job, comp, size, running_build()?)?;
        let store = Store::open(&root, 512 << 20).map_err(|e| log::warn!("ProRes segment cache unavailable: {e}")).ok()?;
        Some(Arc::new(Self { keys, store, verify, early: AtomicU64::new(0), late: AtomicU64::new(0) }))
    }

    fn lookup(&self, key: Key, counter: &AtomicU64) -> Slot {
        let Some(data) = self.store.get(key) else { return Slot::Encode(key, None) };
        counter.fetch_add(1, Ordering::Relaxed);
        if self.verify { Slot::Encode(key, Some(data)) } else { Slot::Hit(data) }
    }

    pub async fn batch(self: &Arc<Self>, job: &Cx, comp: &Comp, ks: Vec<u64>, render: impl AsyncFnOnce(Vec<u64>) -> Vec<Arc<Pixels>>) -> Batch {
        let count = ks.len();
        let mut pending = Vec::new();
        let mut slots = VecDeque::new();
        let mut frames = Vec::new();
        let planned: Vec<_> =
            ks.par_iter().map(|&k| self.keys.before_render(job.settings.frame_time(comp, k)).map(|key| self.lookup(key, &self.early))).collect();
        if let Some(planned) = planned.into_iter().collect::<Option<Vec<_>>>() {
            for (k, slot) in ks.into_iter().zip(planned) {
                if matches!(slot, Slot::Encode(..)) {
                    pending.push(k);
                }
                slots.push_back(slot);
            }
            if !pending.is_empty() {
                frames = render(pending).await;
            }
        } else {
            // No assumptions about external state. Compare final pixels
            // after the ordinary renderer has reported any read failures.
            let rendered = render(ks).await;
            let planned: Vec<_> = rendered
                .par_iter()
                .map(|px| match &**px {
                    Pixels::Rgba(rgba) => Some(self.lookup(self.keys.pixels(rgba), &self.late)),
                    Pixels::Yuv420(_) => None,
                })
                .collect();
            if planned.iter().any(Option::is_none) {
                return Batch::plain(rendered);
            }
            for (px, slot) in rendered.into_iter().zip(planned.into_iter().flatten()) {
                if matches!(slot, Slot::Encode(..)) {
                    frames.push(px);
                }
                slots.push_back(slot);
            }
        }
        Batch { frames, plan: Some(Plan { cache: self.clone(), slots, count, store: job.complete_frames() }) }
    }
}

impl Drop for Cache {
    fn drop(&mut self) {
        log::info!(
            target: "effectcraft_export",
            "ProRes cache hits before render={}, after render={}, verify={}",
            self.early.load(Ordering::Relaxed),
            self.late.load(Ordering::Relaxed),
            self.verify
        );
    }
}

enum Slot {
    Hit(Vec<u8>),
    Encode(Key, Option<Vec<u8>>),
}

pub(super) struct Plan {
    cache: Arc<Cache>,
    slots: VecDeque<Slot>,
    count: usize,
    store: bool,
}

impl Plan {
    pub fn check(&self, n: usize) -> Result<()> {
        if self.slots.len() != self.count || self.slots.iter().filter(|s| matches!(s, Slot::Encode(..))).count() != n {
            return Err(ExportError::Encode("incomplete ProRes render batch".into()));
        }
        Ok(())
    }

    // Drain cached samples up to the next fresh one. The MOV writer still
    // assigns every timestamp and interleaves audio on the original grid.
    fn drain(&mut self, emit: &mut impl FnMut(Vec<Packet>) -> Result<()>) -> Result<()> {
        while matches!(self.slots.front(), Some(Slot::Hit(_)))
            && let Some(Slot::Hit(data)) = self.slots.pop_front()
        {
            emit(vec![Packet { data, key: true, cto: 0 }])?;
        }
        Ok(())
    }

    pub fn fresh(&mut self, packets: Vec<Packet>, emit: &mut impl FnMut(Vec<Packet>) -> Result<()>) -> Result<()> {
        self.drain(emit)?;
        let Some(Slot::Encode(key, expected)) = self.slots.pop_front() else {
            return Err(ExportError::Encode("unexpected extra ProRes sample".into()));
        };
        if !independent_sample(&packets) {
            return Err(ExportError::Encode("expected an independent ProRes sample".into()));
        }
        let data = &packets[0].data;
        if let Some(cached) = expected {
            if &cached != data {
                self.cache.store.invalidate(key);
                return Err(ExportError::Encode("cached ProRes sample differs from fresh encode".into()));
            }
        } else if self.store
            && let Err(e) = self.cache.store.put(key, data)
        {
            log::warn!("could not cache ProRes sample: {e}");
        }
        emit(packets)
    }

    pub fn finish(mut self, mut emit: impl FnMut(Vec<Packet>) -> Result<()>) -> Result<()> {
        self.drain(&mut emit)?;
        if !self.slots.is_empty() {
            return Err(ExportError::Encode("missing ProRes sample".into()));
        }
        Ok(())
    }
}
