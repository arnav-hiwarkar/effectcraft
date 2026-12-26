//! Measurement only (never merged): bytes moved in 64x64 blocks that hold what an earlier picture
//! of the same size held there.
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Mutex;

type Seen = HashMap<(usize, u32, u32), (u64, Vec<Vec<u64>>)>;

static COPY_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Time spent copying textures out of their mapped buffers.
pub(crate) fn timed<T>(f: impl FnOnce() -> T) -> T {
    let t = std::time::Instant::now();
    let out = f();
    COPY_US.fetch_add(t.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
    out
}

#[derive(Default)]
pub(crate) struct Regions {
    seen: Mutex<Seen>,
    /// Pictures, bytes, bytes unchanged; per direction (uploads, planes).
    count: Mutex<[[u64; 3]; 2]>,
}

impl Regions {
    /// `keep`: how many earlier contents of a block count as seen.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn see(&self, kind: usize, w: u32, h: u32, data: &[u8], stride: usize, sample: usize, keep: usize) {
        let (wb, h, tile) = (w as usize * sample, h as usize, 64 * sample);
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        let (pictures, tiles) = seen.entry((kind, w, h as u32)).or_default();
        *pictures += 1;
        let across = wb.div_ceil(tile);
        tiles.resize(across * h.div_ceil(64), vec![]);
        let (mut all, mut same) = (0, 0);
        for (i, held) in tiles.iter_mut().enumerate() {
            let (x, y) = (i % across * tile, i / across * 64);
            let mut hash = std::hash::DefaultHasher::new();
            let mut n = 0;
            for row in y..(y + 64).min(h) {
                let r = &data[row * stride + x..row * stride + (x + tile).min(wb)];
                r.hash(&mut hash);
                n += r.len() as u64;
            }
            let hash = hash.finish();
            all += n;
            if held.contains(&hash) {
                same += n;
            } else {
                if held.len() >= keep {
                    held.remove(0);
                }
                held.push(hash);
            }
        }
        let (a, b) = if kind == 1 { (3, 2) } else { (1, 1) };
        let mut c = self.count.lock().unwrap_or_else(|e| e.into_inner());
        for (to, v) in c[kind].iter_mut().zip([1, all * a / b, same * a / b]) {
            *to += v;
        }
    }

    pub(crate) fn report(&self) -> String {
        let c = self.count.lock().unwrap_or_else(|e| e.into_inner());
        let line = |c: &[u64; 3]| format!("{} pictures {} bytes, {} unchanged ({}%)", c[0], c[1], c[2], c[2] * 100 / c[1].max(1));
        format!("uploads {}; planes {}; texture copies {} ms", line(&c[0]), line(&c[1]), COPY_US.load(std::sync::atomic::Ordering::Relaxed) / 1000)
    }
}
