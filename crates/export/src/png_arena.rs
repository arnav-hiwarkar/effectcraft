//! Opt-in, job-local RGB8 packing scratch. No buffer is shared with a writer
//! or a held frame. The cap applies to idle capacity across all workers.
use std::sync::{Arc, Mutex};

use effectcraft_render::memory::{Accountant, MemoryHolder};

use crate::reuse::Reservation;

const IDLE_BYTES: usize = 64 << 20;

struct Slot {
    pixels: Vec<[u8; 3]>,
    _reservation: Arc<dyn MemoryHolder>,
}

#[derive(Default)]
struct Idle {
    slots: Vec<Slot>,
    bytes: usize,
    hits: usize,
    window_checks: usize,
    window_declines: usize,
}

#[derive(Default)]
pub(crate) struct Arena(Mutex<Idle>, Option<usize>);

impl Arena {
    pub fn configured(cache_budget: Option<usize>) -> Option<Self> {
        (!cfg!(target_arch = "wasm32") && std::env::var_os("EFFECTCRAFT_PNG_RGB_ARENA").as_deref() == Some("1".as_ref()))
            .then(|| Self(Mutex::default(), cache_budget))
    }

    fn take(&self, count: usize) -> Vec<[u8; 3]> {
        if let Ok(mut idle) = self.0.lock()
            && let Some(i) = idle.slots.iter().position(|v| v.pixels.capacity() == count)
        {
            let v = idle.slots.swap_remove(i).pixels;
            idle.bytes -= v.capacity() * 3;
            idle.hits += 1;
            return v;
        }
        Vec::new()
    }

    fn put(&self, v: Vec<[u8; 3]>) {
        let reserved = if std::env::var_os("EFFECTCRAFT_PNG_ARENA_HEADROOM").is_some_and(|v| v == "1") { crate::admission::reserved_bytes() } else { 0 };
        self.put_with_reserved(v, Accountant::global(), reserved);
    }

    fn put_with_reserved(&self, v: Vec<[u8; 3]>, accountant: &Accountant, reserved: u128) {
        let bytes = v.capacity() * 3;
        // Only idle scratch is cached. Admission failure simply frees the
        // finished writer's buffer. Serialize the aggregate check and insert.
        let limit = self.1.unwrap_or(crate::CACHE_BUDGET).min(IDLE_BYTES);
        if bytes < 64 << 10 || bytes > limit {
            return;
        }
        // Count only finite-budget checks reached with a live reservation.
        // Keep the accountant census outside the arena lock.
        let mut window_fit = None;
        let reservation = Reservation::admit_with_reserved(bytes, self.1, accountant, reserved, |fits| window_fit = Some(fits));
        let Ok(mut idle) = self.0.lock() else { return };
        if let Some(fits) = window_fit {
            idle.window_checks += 1;
            idle.window_declines += usize::from(!fits);
        }
        if let Some(reservation) = reservation
            && bytes <= limit.saturating_sub(idle.bytes)
        {
            idle.bytes += bytes;
            idle.slots.push(Slot { pixels: v, _reservation: reservation });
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
            let _ = writeln!(
                std::io::stderr(),
                "png_rgb_arena hits={} idle_bytes={} window_checks={} window_declines={}",
                idle.hits,
                idle.bytes,
                idle.window_checks,
                idle.window_declines
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_scratch_yields_to_render_windows_and_recovers_after_drain() {
        let arena = Arena::default();
        let pixels = vec![[0; 3]; 256 * 128];
        let count = pixels.capacity();
        let bytes = count * 3;
        let accountant = Accountant::new(3 * bytes);
        let other = Reservation::admit_with_reserved(bytes, None, &accountant, 0, |_| {}).unwrap();
        let counts = || {
            let idle = arena.0.lock().unwrap();
            (idle.window_checks, idle.window_declines)
        };
        let window = bytes as u128;
        arena.put_with_reserved(pixels, &accountant, window + 1);
        assert_eq!(counts(), (1, 1));
        assert_eq!(accountant.total(), other.bytes());
        assert_eq!(arena.take(count).capacity(), 0);
        arena.put_with_reserved(Vec::with_capacity(count), &accountant, window);
        assert_eq!(counts(), (2, 1));
        assert_eq!(accountant.total(), other.bytes() + bytes);
        let scratch = arena.take(count);
        assert_eq!(scratch.capacity(), count);
        arena.put_with_reserved(scratch, &accountant, u128::MAX);
        assert_eq!(accountant.total(), other.bytes());
        arena.put_with_reserved(Vec::with_capacity(count), &accountant, 0);
        assert_eq!(arena.take(count).capacity(), count);
        assert_eq!(accountant.total(), other.bytes());
        assert_eq!(counts(), (3, 2));
        accountant.set_budget(usize::MAX);
        arena.put_with_reserved(Vec::with_capacity(count), &accountant, u128::MAX);
        assert_eq!(arena.take(count).capacity(), count);
        assert_eq!(counts(), (3, 2));
    }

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
    fn idle_capacity_shares_one_job_limit_and_releases_credit_on_checkout() {
        let pixels = vec![[1, 2, 3]; 256 * 128];
        let count = pixels.capacity();
        let bytes = count * 3;
        let disabled = Arena(Mutex::default(), Some(0));
        disabled.put(pixels.clone());
        assert!(disabled.0.lock().unwrap().slots.is_empty());

        let arena = Arena(Mutex::default(), Some(bytes));
        arena.put(pixels);
        arena.put(Vec::with_capacity(count));
        {
            let idle = arena.0.lock().unwrap();
            assert_eq!(idle.slots.len(), 1);
            assert_eq!(idle.slots[0]._reservation.bytes(), bytes);
        }
        let checked_out = arena.take(count);
        assert_eq!(checked_out.capacity(), count);
        // The global accountant may transiently borrow a reservation during a
        // concurrent census. Check that the arena itself released its slot.
        assert!(arena.0.lock().unwrap().slots.is_empty());
        arena.put(checked_out);
        assert_eq!(arena.take(count).capacity(), count);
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
