//! Frame writes cannot be evicted once accepted. Register their input and
//! compression workspace together, including the job already off the queue.
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use crate::memory::{Accountant, Candidate, MemoryHolder};

struct Writes(AtomicUsize);

impl MemoryHolder for Writes {
    fn name(&self) -> &'static str {
        "frame writes"
    }
    fn bytes(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
    fn oldest(&self) -> Option<Candidate> {
        None
    }
    fn drop_oldest(&self) -> usize {
        0
    }
}

pub(super) struct Charge {
    writes: Arc<Writes>,
    bytes: usize,
}

impl Drop for Charge {
    fn drop(&mut self) {
        self.writes.0.fetch_sub(self.bytes, Ordering::SeqCst);
    }
}

impl Writes {
    fn register(accountant: &Accountant) -> Arc<Self> {
        let writes = Arc::new(Self(AtomicUsize::new(0)));
        accountant.register(&(writes.clone() as Arc<dyn MemoryHolder>));
        writes
    }

    fn reserve(self: &Arc<Self>, accountant: &Accountant, bytes: usize) -> Option<Charge> {
        // Publish before sampling the other holders. Competing producers
        // can both decline, but cannot both spend the same headroom.
        let mut prior = self.bytes();
        let projected = loop {
            let next = prior.checked_add(bytes).filter(|&n| n <= accountant.budget())?;
            match self.0.compare_exchange_weak(prior, next, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => break next,
                Err(held) => prior = held,
            }
        };
        let charge = Charge { writes: self.clone(), bytes };
        let total = accountant.total();
        let budget = accountant.budget();
        // L0 keeps the ordinary queue limit. As projected usage crosses
        // 70/80/90%, cap all writers together, always allowing a lone job
        // that fits. L4 declines only the optional cache write.
        let tenth = budget / 10;
        let limit = if total > budget {
            return None; // L4
        } else if total > budget - tenth {
            0 // L3: one at a time
        } else if total > budget - 2 * tenth {
            budget / 8 // L2
        } else if total > budget - 3 * tenth {
            budget / 4 // L1
        } else {
            budget // L0
        };
        (prior == 0 || projected <= limit).then_some(charge)
    }
}

/// Reserve before copying borrowed pixels or handing owned pixels to the writer.
/// The estimate covers the input capacity, F16 planar conversion and two
/// simultaneous compressed buffers (encoding, attaching files or sealing).
pub(super) fn reserve(capacity: usize, raw: usize, half: bool, files: &super::EntryFiles) -> Result<Option<Charge>, ()> {
    static WRITES: OnceLock<Option<Arc<Writes>>> = OnceLock::new();
    let accountant = Accountant::global();
    let writes = WRITES.get_or_init(|| {
        let enabled = std::env::var("EFFECTCRAFT_FRAME_WRITE_GOVERNOR").as_deref() == Ok("1");
        enabled.then(|| Writes::register(accountant))
    });
    let Some(writes) = writes else { return Ok(None) };
    if raw > super::MAX_ENTRY_BYTES {
        return Err(());
    }
    let metadata = super::file_list_len(files).ok_or(())?;
    let entry = lz4_flex::block::get_maximum_output_size(raw).checked_add(64).and_then(|n| n.checked_add(metadata)).ok_or(())?;
    // with_files leaves 64 bytes for the list. A longer list can double
    // that buffer's capacity while the original pixels are still live.
    let scratch = entry.checked_mul(if metadata > 64 { 3 } else { 2 }).ok_or(())?;
    let bytes = capacity.checked_add(if half { raw } else { 0 }).and_then(|n| n.checked_add(scratch)).ok_or(())?;
    writes.reserve(accountant, bytes).map(Some).ok_or(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_stores_progressively_reduce_write_depth_and_releasing_them_restores_it() {
        let acc = Accountant::new(1000);
        let writes = Writes::register(&acc);
        let other = Writes::register(&acc);
        let depth = |cached| {
            other.0.store(cached, Ordering::SeqCst);
            let grants: Vec<_> = (0..10).map_while(|_| writes.reserve(&acc, 50)).collect();
            assert_eq!(acc.total(), cached + grants.len() * 50);
            grants.len()
        };
        let levels = [0, 500, 700, 900, 960].map(depth);
        assert!(levels.windows(2).all(|pair| pair[0] > pair[1]), "{levels:?}");
        assert_eq!(levels[3], 1);
        assert_eq!(levels[4], 0);
        assert_eq!(depth(0), levels[0]);
        assert_eq!(acc.total(), 0);
    }

    #[test]
    fn concurrent_dispatch_cannot_spend_the_same_bytes_or_revoke_a_live_charge() {
        let acc = Accountant::new(100);
        let writes = Writes::register(&acc);
        let grants = std::thread::scope(|scope| {
            let jobs: Vec<_> = (0..8).map(|_| scope.spawn(|| writes.reserve(&acc, 60))).collect();
            jobs.into_iter().filter_map(|j| j.join().unwrap()).collect::<Vec<_>>()
        });
        assert_eq!(grants.len(), 1);
        acc.set_budget(20);
        assert_eq!(acc.total(), 60);
        assert!(writes.reserve(&acc, 1).is_none());
        drop(grants);
        assert!(writes.reserve(&acc, 20).is_some());
        assert_eq!(acc.total(), 0);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn frame_writes_reserve_before_dispatch_and_preserve_exact_pixels() {
        use super::super::{DiskCache, Job};
        use crate::reads::ReadFiles;

        // Isolate the process-wide switch and budget from parallel tests.
        const CHILD: &str = "EFFECTCRAFT_TEST_FRAME_WRITES";
        if std::env::var_os(CHILD).is_none() {
            for switch in ["0", "1"] {
                let output = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", std::thread::current().name().unwrap(), "--nocapture"])
                    .env(CHILD, "1")
                    .env("EFFECTCRAFT_FRAME_WRITE_GOVERNOR", switch)
                    .output()
                    .unwrap();
                let log = String::from_utf8_lossy(&output.stderr);
                assert!(output.status.success() && log.contains("verified frame writes"), "{log}");
            }
            return;
        }
        let enabled = std::env::var("EFFECTCRAFT_FRAME_WRITE_GOVERNOR").unwrap() == "1";
        let dir = tempfile::tempdir().unwrap();
        let cache = DiskCache::open(dir.path(), 1 << 30).unwrap();
        let acc = Accountant::global();
        let files = ReadFiles::default();
        acc.set_budget(1);
        assert_eq!(cache.put_frame(1, 1, 1, &[7; 4], &files, None, 0), !enabled);
        assert_eq!(cache.put_frame_f16(2, 1, 1, &[9; 4], &files, None, 0), !enabled);
        cache.flush();
        assert_eq!(acc.total(), 0);
        assert_eq!(cache.get_frame(1, None).is_some(), !enabled);
        assert_eq!(cache.get_frame_f16(2, None).is_some(), !enabled);

        acc.set_budget(4096);
        let mut pixels = Vec::with_capacity(8192);
        pixels.extend([1, 2, 3, 4]);
        assert_eq!(cache.put_frame_owned(3, 1, 1, pixels, &files, None, 0), !enabled);
        cache.flush();
        // Take the writer's next job to observe the charge after dequeue.
        cache.queue.0.lock().unwrap().purges += 1;
        let bits = [0x3c00, 0x8000, 0x7e01, 0x0001];
        assert!(cache.put_frame_f16(4, 1, 1, &bits, &files, None, 0));
        let job = cache.queue.0.lock().unwrap().pop().unwrap();
        assert_eq!(acc.total() > std::mem::size_of_val(&bits), enabled);
        let Job::Write(kind, key, format, payload) = job else { panic!("missing frame") };
        payload.write(&cache, kind, key, format);
        assert_eq!(acc.total(), 0);
        assert_eq!(cache.get_frame_f16(4, None).unwrap().0.rgba, bits);
        cache.queue.0.lock().unwrap().purges -= 1;
        assert!(!cache.put_frame(4, 1, 1, &[7; 3], &files, None, 0), "a hit cannot excuse the wrong size");
        cache.set_max_bytes(1);
        assert!(!cache.put_frame(5, 1, 1, &[7; 4], &files, None, 0));
        assert_eq!(acc.total(), 0);
        eprintln!("verified frame writes");
    }
}
