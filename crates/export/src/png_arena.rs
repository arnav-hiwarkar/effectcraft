//! Opt-in, job-local RGB8 packing scratch. No buffer is shared with a writer
//! or a held frame. The cap applies to idle capacity across all workers.
use std::sync::Mutex;

const IDLE_BYTES: usize = 64 << 20;

#[derive(Default)]
struct Idle {
    slots: Vec<Vec<[u8; 3]>>,
    bytes: usize,
    hits: usize,
}

#[derive(Default)]
pub(crate) struct Arena(Mutex<Idle>);

impl Arena {
    pub fn configured() -> Option<Self> {
        (!cfg!(target_arch = "wasm32") && std::env::var_os("EFFECTCRAFT_PNG_RGB_ARENA").as_deref() == Some("1".as_ref())).then(Self::default)
    }

    fn take(&self, count: usize) -> Vec<[u8; 3]> {
        if let Ok(mut idle) = self.0.lock()
            && let Some(i) = idle.slots.iter().position(|v| v.capacity() == count)
        {
            let v = idle.slots.swap_remove(i);
            idle.bytes -= v.capacity() * 3;
            idle.hits += 1;
            return v;
        }
        Vec::new()
    }

    fn put(&self, v: Vec<[u8; 3]>) {
        let bytes = v.capacity() * 3;
        if bytes >= 64 << 10
            && let Ok(mut idle) = self.0.lock()
            && bytes <= IDLE_BYTES - idle.bytes
        {
            idle.bytes += bytes;
            idle.slots.push(v);
        }
    }

    pub fn with_rgb<T>(&self, px: &[u8], parallel: bool, write: impl FnOnce(&[u8]) -> T) -> T {
        let pixels = px.as_chunks::<4>().0;
        let mut rgb = self.take(pixels.len());
        let pack = |p: &[u8; 4]| [p[0], p[1], p[2]];
        if parallel {
            use rayon::prelude::*;
            pixels.par_iter().with_min_len(16 * 1024).map(pack).collect_into_vec(&mut rgb);
        } else {
            rgb.clear();
            rgb.extend(pixels.iter().map(pack));
        }
        let result = write(rgb.as_flattened());
        self.put(rgb);
        result
    }
}

impl Drop for Arena {
    fn drop(&mut self) {
        if let Ok(idle) = self.0.get_mut() {
            use std::io::Write;
            let _ = writeln!(std::io::stderr(), "png_rgb_arena hits={} idle_bytes={}", idle.hits, idle.bytes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_writer_cannot_steal_live_pixels_and_later_frames_replace_every_byte() {
        let arena = Arena::default();
        let n = 257 * 129;
        let a = [1, 2, 3, 0].repeat(n);
        let b = [5, 6, 7, 255].repeat(n);
        arena.with_rgb(&a, false, |first| {
            arena.with_rgb(&b, true, |second| assert_eq!(second, [5, 6, 7].repeat(n)));
            assert_eq!(first, [1, 2, 3].repeat(n));
        });
        arena.with_rgb(&b, true, |next| assert_eq!(next, [5, 6, 7].repeat(n)));
        assert!(arena.0.lock().unwrap().hits > 0);
    }

    #[test]
    fn mismatched_sizes_and_over_budget_returns_are_rejected() {
        let arena = Arena::default();
        arena.put(Vec::with_capacity(65536));
        assert!(arena.take(65535).capacity() == 0);
        arena.0.lock().unwrap().bytes = IDLE_BYTES;
        arena.put(Vec::with_capacity(65535));
        assert!(arena.take(65535).capacity() == 0);
        assert!(arena.take(65536).capacity() > 0);
    }
}
