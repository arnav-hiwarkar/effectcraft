//! Guarded export only. A window and its stage permit describe the same
//! storage. Check both ledgers independently, never sum their live counts.
//! Resident holders may also own Retain credits, so only debit those holders
//! from the window ceiling. The pool checks its own live permits.
use super::{FrameCost, Mutex, PoisonError, Pool, Window, batch_size};

pub(super) fn reserve<'a>(reserved: &'a Mutex<u128>, pool: &'static Pool, cost: &FrameCost<'_>, group: u64, shared: u64, ceiling: usize) -> Option<Window<'a>> {
    let mut frames = if cost.remux { 1 } else { group };
    let mut used = reserved.lock().unwrap_or_else(PoisonError::into_inner);
    let room = u128::from(shared).saturating_sub(*used);
    loop {
        // Include fixed costs (delayed inputs and whole WebM clusters)
        // even when splitting a group. Pool acquisition is a try-lock, so
        // no wait on the stage ledger while holding the window lock.
        if let Some(request) = cost.request(frames, group) {
            let bytes = request.iter().map(|&(_, n)| n as u128).sum::<u128>();
            if bytes <= room
                && let Some(permit) = pool.acquire(&request, ceiling)
            {
                *used += bytes;
                return Some(Window { reserved, bytes, frames, group, permit: Some(permit), unfunded: None, shared_excess_at_admission: 0 });
            }
        }
        if frames == 1 {
            return None;
        }
        frames = batch_size(group, frames - 1, cost.output.format.is_movie());
    }
}

#[cfg(test)]
mod tests {
    use super::super::{OutputFormat, OutputModule};
    use super::*;
    use crate::credits::Stage;

    fn charge(cost: &FrameCost<'_>, frames: u64, group: u64) -> usize {
        cost.request(frames, group).unwrap().iter().map(|&(_, n)| n).sum()
    }

    #[test]
    fn overlapping_windows_share_one_charge_and_preserve_cluster_boundaries() {
        static POOL: Pool = Pool::new(usize::MAX);
        let used = Mutex::new(0);
        let output = OutputModule::for_format(OutputFormat::WebM);
        let cost = FrameCost { remux: false, decode: 64, composite: 128, rgba: 16, output: &output };
        let pair = charge(&cost, 2, 5);
        let one = charge(&cost, 1, 5);
        let retained = POOL.acquire(&[(Stage::Retain, one)], usize::MAX).unwrap();
        let shared = pair + one;
        let admit = || reserve(&used, &POOL, &cost, 5, shared as u64, shared + one);
        // Bound the first grant separately to leave space for a second job.
        let first = reserve(&used, &POOL, &cost, 5, pair as u64, shared + one).unwrap();
        assert_eq!(first.frames, 2);
        assert_eq!(first.movie_end(4, 9), 5);
        let second = admit().unwrap();
        assert_eq!(second.frames, 1);
        assert_eq!(second.next_end(0, 9), Some(5));
        assert_eq!(*used.lock().unwrap(), shared as u128);
        assert_eq!(POOL.receipt().live, shared + one);
        assert!(admit().is_none());
        drop((first, second));
        assert_eq!(POOL.receipt().live, one);
        drop(retained);
        assert_eq!(POOL.receipt().live, 0);
        assert_eq!(used.into_inner().unwrap(), 0);
    }

    #[test]
    fn peak_contraction_blocks_even_remux_without_fallback_or_leak() {
        static POOL: Pool = Pool::new(usize::MAX);
        let used = Mutex::new(0);
        let output = OutputModule::for_format(OutputFormat::H264);
        let cost = FrameCost { remux: true, decode: 0, composite: 0, rgba: 64, output: &output };
        let bytes = charge(&cost, 1, 7) as u64;
        let admit = || reserve(&used, &POOL, &cost, 7, u64::MAX, usize::MAX);
        POOL.set_peak_room(bytes);
        let window = admit().unwrap();
        assert_eq!(window.next_end(0, 10), Some(7));
        POOL.set_peak_room(bytes - 1);
        drop(window);
        assert!(admit().is_none());
        assert_eq!(POOL.receipt().fallbacks, 0);
        assert_eq!(POOL.receipt().live, 0);
        assert_eq!(used.into_inner().unwrap(), 0);
    }
}
