//! Layers can sample several positions of one clip on every output frame.
//! Keep verified CPU windows in the space otherwise reserved for prediction.
//! No window owns a device surface, process permit or software cursor.
use std::sync::Arc;

use craft_frame::VideoFrame;
use craft_media::isobmff::Track;
use effectcraft_time::Tick;

use super::{Batch, Format, INITIAL_FRAMES, INPUT_LIMIT, Route, Transfer, WINDOW_LIMIT, stats};

// Four small demand windows fit the existing combined 256 MiB ceiling.
// Larger windows and tight source budgets reduce this count.
const MAX_PARKED: usize = 3;

// Track source ordinals for synchronous VAAPI reverse reads and native
// forward reads. A hold does not establish or interrupt a stride.
pub(super) struct Scan {
    last: usize,
    backward: usize,
    // Native only. Updated on verified publication or an exact cache hit.
    native_step: Option<usize>,
    // Source ordinals per slot in the active verified window. It can
    // differ from the latest movement as soon as the user changes speed.
    spacing: usize,
    held: Option<Held>,
}

struct Held {
    ordinal: usize,
    frame: Arc<VideoFrame>,
}

impl Drop for Held {
    fn drop(&mut self) {
        stats::evicted(1);
    }
}

impl Scan {
    fn advance(&mut self, target: usize) -> usize {
        if self.last == target {
            return 0;
        }
        if let Some(step) = &mut self.native_step {
            *step = target.saturating_sub(self.last);
            self.last = target;
            return 0;
        }
        let step = self.last.saturating_sub(target);
        let continued = step == self.backward && step <= INITIAL_FRAMES;
        self.last = target;
        self.backward = step;
        if continued { step } else { 0 }
    }
}

#[derive(Default)]
pub(super) struct Window {
    first: usize,
    used: u64,
    frames: Vec<Arc<VideoFrame>>,
}

impl Drop for Window {
    fn drop(&mut self) {
        stats::evicted(self.frames.len() as u64);
    }
}

impl Window {
    fn contains(&self, target: usize) -> bool {
        target.checked_sub(self.first).is_some_and(|i| i < self.frames.len())
    }

    // A native window is dense and has at most 64 frames. Keep the
    // source origin and use mask aligned when a byte limit splits it.
    fn clip(&mut self, skip: usize, keep: usize) {
        let removed = self.frames.len() - keep;
        if removed == 0 {
            return;
        }
        self.frames.drain(..skip);
        self.frames.truncate(keep);
        self.first += skip;
        self.used = (self.used >> skip) & (u64::MAX >> (u64::BITS as usize - keep));
        stats::evicted(removed as u64);
    }

    fn exchange(&mut self, first: &mut usize, used: &mut u64, frames: &mut Vec<Arc<VideoFrame>>) {
        std::mem::swap(&mut self.first, first);
        std::mem::swap(&mut self.used, used);
        std::mem::swap(&mut self.frames, frames);
    }
}

impl Batch {
    // Decode only the prefix already required by this request. From the
    // requested tail, walk back in source steps without crossing its IDR.
    fn stepped_reverse(format: Format, track: &Track, target: usize, room: usize, slots: usize, step: usize) -> Option<Self> {
        let mut run = Self::plan(format, track, target, room, slots.min(1), Transfer::SingleGopSurface)?;
        let capacity = slots.min(INITIAL_FRAMES).min(room.min(WINDOW_LIMIT) / format.bytes());
        let earlier = ((target - run.start) / step).min(capacity.checked_sub(1)?);
        if earlier > 0 {
            run.target = target - earlier * step;
            run.download = run.target;
            run.step = step;
        }
        Some(run)
    }

    fn reverse(format: Format, track: &Track, target: usize, room: usize, slots: usize, sustained: bool) -> Option<Self> {
        // First prove the requested picture can be reached from its own IDR.
        let mut run = Self::plan(format, track, target, room, slots.min(1), Transfer::PooledSurface)?;
        let (frames, bytes) = if sustained { (u64::BITS as usize, 4 * WINDOW_LIMIT) } else { (INITIAL_FRAMES, WINDOW_LIMIT) };
        let count = slots.min(frames).min(room.min(bytes) / format.bytes());
        let first = run.end.saturating_sub(count);
        if sustained && first < run.start {
            // Include earlier complete GOPs only when we can keep every
            // added picture. All-IDR footage otherwise pays a launch per hit.
            let mut remaining = INPUT_LIMIT;
            for i in (first..run.end).rev() {
                let sample = &track.samples[i];
                let Some(left) = remaining.checked_sub(sample.size as usize) else { break };
                remaining = left;
                if sample.is_sync {
                    run.start = i;
                }
            }
        }
        run.target = run.start.max(first);
        run.download = run.target;
        Some(run)
    }
}

impl Route {
    // An overlapping IDR prefix can serve multiple forward requests in one
    // session. Only extend a step already seen between two verified pictures
    // in this GOP. A miss after a turn, clear or rate change starts over.
    pub(super) fn native_stride(&self, track: &Track, target: usize) -> Option<usize> {
        let scan = self.sync_scan.as_ref()?;
        let step = scan.native_step?;
        if !(2..=8).contains(&step) || scan.last.checked_add(step)? != target {
            return None;
        }
        (scan.last.checked_sub(step)? >= track.sync_sample_before(target)).then_some(step)
    }

    pub(super) fn native_sparse(&self) -> bool {
        self.sync_scan.as_ref().is_some_and(|scan| scan.native_step.is_some() && scan.spacing > 1)
    }

    // The ordinary planner gets the first 120 inputs of each GOP. Native
    // pooling must survive this path too, including SequentialSurface (which
    // otherwise bypasses the generic pool altogether).
    fn native_short(&mut self, format: Format, track: &Track, target: usize, room: usize, slots: usize, transfer: Transfer) -> Option<Batch> {
        let stride = self.scrub.reverse_stride(format, room, slots);
        let reverse = !self.frames.is_empty() && target < self.first && (target + 1 == self.first || stride);
        let available = self.native_slots(track, target, format, room, slots);
        let batch = if reverse {
            let sustained = stride || (self.descending && self.used.count_ones() as usize == self.frames.len());
            Batch::reverse(format, track, target, room, available, sustained)?
        } else if let Some(step) = self.native_stride(track, target) {
            // Budget the selected outputs first. The dense planner bounds
            // the intervening compressed samples, including the IDR prefix.
            let count = available.min(room.min(WINDOW_LIMIT) / format.bytes()).min(4);
            let span = count.checked_sub(1)? * step + 1;
            let mut sparse = Batch::plan(format, track, target, span * format.bytes(), span, Transfer::SequentialGop)?;
            sparse.step = step;
            sparse
        } else {
            let keep = if self.native_jump(target) { available.min(1) } else { available };
            Batch::plan(format, track, target, room, keep, transfer)?
        };
        let mut run = self.replace_native(batch, reverse, room, slots, batch.step);
        if reverse && run.download > batch.download {
            // A sustained reverse scan can include complete earlier GOPs.
            // After clipping against a verified neighbor, submit only the
            // IDR chain needed by the first remaining output. The input
            // builder still checks that the new start really is an IDR.
            run.start = track.sync_sample_before(run.download);
        }
        Some(run)
    }

    pub(super) fn replace_native(&mut self, mut batch: Batch, reverse: bool, room: usize, slots: usize, interval: usize) -> Batch {
        // A demand miss can bridge a gap between verified runs. Stop at
        // the closest occupied ordinal without cutting the IDR prefix. The
        // request itself is at the opposite end and already missed lookup.
        let mut neighbor = None;
        for (i, window) in self.parked.iter().enumerate() {
            let end = window.first + window.frames.len();
            if reverse && batch.target < end && end < batch.end {
                batch.target = end;
                batch.download = end;
                neighbor = Some(i);
            } else if !reverse && batch.target < window.first && window.first < batch.end {
                batch.end = window.first;
                neighbor = Some(i);
            }
        }

        // Stop at a requested ordinal even when a neighbor or input cap
        // truncates a step. Extended runs still download the entire gap.
        if interval > 1 {
            batch.end -= (batch.end - batch.target - 1) % interval;
            if batch.end == batch.target + 1 {
                batch.step = 1;
            }
        }

        // Reserve the incoming run first. A neighbor that shortened the
        // download has priority even when only one spare slot remains.
        let capacity = slots.min(room.min(4 * WINDOW_LIMIT) / batch.format.bytes());
        let mut free = capacity.saturating_sub(batch.retained().len());
        let next = neighbor.map(|index| self.parked.remove(index));
        // Parked windows are dense. Never reinterpret a stepped active
        // window as its intervening source ordinals on a later rollback.
        if self.native_sparse() {
            self.clear_active();
        }
        if !self.frames.is_empty() {
            let mut window = Window::default();
            window.exchange(&mut self.first, &mut self.used, &mut self.frames);
            self.parked.insert(0, window);
        }
        if let Some(window) = next {
            self.parked.insert(0, window);
        }

        let (mut low, mut high) = (batch.target, batch.end);
        let mut remaining = MAX_PARKED;
        self.parked.retain_mut(|window| {
            let end = window.first + window.frames.len();
            if free == 0 || remaining == 0 || (window.first < batch.end && end > batch.target) {
                return false;
            }
            let before = end == low;
            let after = window.first == high;
            let (left, right) = if before || after {
                (0, window.frames.len())
            } else if window.used != 0 {
                // An unrelated seek earns no speculative tail. Keep only
                // the span between the outermost requested ordinals.
                (window.used.trailing_zeros() as usize, (u64::BITS - window.used.leading_zeros()) as usize)
            } else {
                return false;
            };
            let keep = free.min(right - left);
            let skip = if end <= batch.target { right - keep } else { left };
            window.clip(skip, keep);
            if before {
                low = window.first;
            } else if after {
                high = window.first + keep;
            }
            free -= keep;
            remaining -= 1;
            true
        });
        self.clear_active();
        self.descending = reverse;
        let last = if reverse { batch.end - 1 } else { batch.target };
        self.sync_scan.get_or_insert(Scan { last, backward: 0, native_step: Some(0), spacing: 1, held: None });
        batch
    }

    pub(super) fn mac_transfer(&self, target: usize, pool: bool) -> Transfer {
        let transfer = Transfer::surface(self.first, self.frames.len(), self.used, target);
        if pool && !(self.forward && matches!(transfer, Transfer::SequentialSurface)) { Transfer::PooledSurface } else { transfer }
    }

    pub(super) fn prediction(&self, format: Format, track: &Track, room: usize, slots: usize) -> Option<Batch> {
        if !self.descending {
            let batch = Batch::ahead(format, track, self.first, self.frames.len(), room, slots)?;
            return (!self.parked.iter().any(|window| window.contains(batch.target))).then_some(batch);
        }
        // Predict the same run a completed reverse window would earn. Never
        // split it to fit speculation or evict another layer's seek history.
        if !self.parked.is_empty() {
            return None;
        }
        let batch = Batch::reverse(format, track, self.first.checked_sub(1)?, room, slots, true)?;
        let kept = batch.end - batch.target;
        let combined = self.frames.len() + kept;
        let bytes = format.bytes();
        (combined <= slots && combined * bytes <= room.min(4 * WINDOW_LIMIT) && kept * bytes <= 2 * WINDOW_LIMIT).then_some(batch)
    }

    // Most recently visited first. Charge the incoming window before keeping
    // any old pictures, so a miss never needs to wait for cache space.
    fn fit_parked(&mut self, batch: Batch, room: usize, slots: usize) {
        let capacity = slots.min(room.min(4 * WINDOW_LIMIT) / batch.format.bytes());
        let mut free = capacity.saturating_sub(batch.end - batch.target);
        // Reserve at most one window for a proven short loop. Ties prefer
        // the most recent position. Keep the list in its original order so
        // an expired preference cannot manufacture recency on the next miss.
        let preferred = self
            .parked
            .iter()
            .enumerate()
            .filter(|(_, window)| window.frames.len() <= free)
            .filter_map(|(i, window)| Some((self.scrub.reuse_distance(window.first, window.used)?, i)))
            .min()
            .map(|(_, i)| i);
        let mut remaining = MAX_PARKED;
        if let Some(i) = preferred {
            free -= self.parked[i].frames.len();
            remaining -= 1;
        }
        let mut index = 0;
        self.parked.retain(|window| {
            let protected = Some(index) == preferred;
            index += 1;
            if protected {
                return true;
            }
            if remaining == 0 || window.frames.len() > free {
                return false;
            }
            remaining -= 1;
            free -= window.frames.len();
            true
        });
    }

    pub(super) fn lookup(&mut self, target: usize, pool: bool) -> Option<(Arc<VideoFrame>, bool)> {
        let moved = pool && self.scrub.observe(target);
        let (hit, forward) = self.cached(target)?;
        let len = self.frames.len();
        let reverse = moved && self.descending && len >= 4 && self.used.count_ones() as usize == (len * 3).div_ceil(4);
        Some((hit, forward || reverse))
    }

    fn active_index(&self, target: usize) -> Option<usize> {
        let distance = target.checked_sub(self.first)?;
        let spacing = self.sync_scan.as_ref().map_or(1, |scan| scan.spacing);
        if spacing == 1 {
            return Some(distance);
        }
        distance.is_multiple_of(spacing).then_some(distance / spacing)
    }

    pub(super) fn cached(&mut self, target: usize) -> Option<(Arc<VideoFrame>, bool)> {
        if let Some(i) = self.active_index(target)
            && let Some(hit) = self.frames.get(i).cloned()
        {
            if let Some(scan) = &mut self.sync_scan {
                scan.advance(target);
            }
            return Some((hit, self.record_hit(i)));
        }
        if let Some(scan) = &mut self.sync_scan
            && scan.native_step.is_none()
        {
            let held = scan.held.as_ref().filter(|h| h.ordinal == target)?;
            let hit = held.frame.clone();
            scan.advance(target);
            self.forward = false;
            self.descending = false;
            return Some((hit, false));
        }
        let position = self.parked.iter().position(|window| window.contains(target))?;
        let mut window = self.parked.remove(position);
        let i = target - window.first;
        let hit = window.frames.get(i)?.clone();
        if self.native_sparse() {
            self.clear_active();
        }
        if let Some(scan) = &mut self.sync_scan {
            scan.advance(target);
            scan.spacing = 1;
        }
        self.pending = None;
        self.forward = false;
        self.descending = false;
        window.exchange(&mut self.first, &mut self.used, &mut self.frames);
        if !window.frames.is_empty() {
            self.parked.insert(0, window);
        }
        self.used |= 1 << i;
        Some((hit, false))
    }

    // Four untouched suffixes suggest isolated seeks. Keep only the next
    // requested picture until an adjacent request or a reused suffix proves
    // otherwise. A single-picture probe must not suppress a resumed scan.
    fn scattered(&self, target: usize) -> bool {
        self.used == 1
            && target != self.first + 1
            && self.parked.len() == MAX_PARKED
            && self.parked.iter().all(|window| window.used == 1 && target != window.first + 1)
    }

    // A one-picture GOP otherwise costs one helper process per request.
    // Group only adjacent IDRs after consuming the previous window. A reverse
    // scan still feeds the decoder in source order and returns the last frame.
    fn adjacent_idrs(&self, format: Format, track: &Track, target: usize, room: usize, slots: usize) -> Option<Batch> {
        let len = self.frames.len();
        if len == 0 || self.used.count_ones() as usize != len {
            return None;
        }
        let backwards = target + 1 == self.first;
        let previous = if backwards && (len == 1 || self.descending) {
            self.first
        } else if self.forward && target == self.first + len {
            target - 1
        } else {
            return None;
        };
        if !track.samples.get(previous)?.is_sync {
            return None;
        }

        // The fragment builder independently checks every access unit against
        // the container's sync flags before a helper can see any of them.
        let count = slots.min(INITIAL_FRAMES).min(room.min(WINDOW_LIMIT) / format.bytes());
        let mut remaining = INPUT_LIMIT;
        let mut kept = 0;
        for offset in 0..count {
            let i = if backwards { target.checked_sub(offset) } else { target.checked_add(offset) };
            let Some(sample) = i.and_then(|index| track.samples.get(index)) else { break };
            if !sample.is_sync || sample.size as usize > remaining {
                break;
            }
            remaining -= sample.size as usize;
            kept += 1;
        }
        if kept < 2 {
            return None;
        }
        let start = if backwards { target + 1 - kept } else { target };
        Some(Batch { format, start, download: start, target: start, end: start + kept, step: 1 })
    }

    // Two held layers can alternate disjoint offsets indefinitely. Retain
    // only the previously requested picture, never its speculative suffix.
    // The caller clears the remaining active frames before starting a decode.
    fn sync_demand(&mut self, format: Format, track: &Track, target: usize, room: usize, slots: usize) -> Option<Batch> {
        let scan = self.sync_scan.get_or_insert(Scan { last: target, backward: 0, native_step: None, spacing: 1, held: None });
        let previous = scan.last;
        let step = scan.advance(target);
        let dense = scan.spacing == 1;
        let held = scan.held.take();
        if step > 1 {
            return Batch::stepped_reverse(format, track, target, room, slots, step);
        }
        // A held hit updates scan.last without moving the active window.
        // Its stale edge is not evidence of a sequential IDR scan.
        if dense
            && held.as_ref().is_none_or(|h| h.ordinal != previous)
            && let Some(run) = self.adjacent_idrs(format, track, target, room, slots)
        {
            return Some(run);
        }
        if step == 1 {
            return Batch::reverse(format, track, target, room, slots, false);
        }
        // The first step back keeps the ordinary forward suffix for a return.
        let mut run = Batch::plan(format, track, target, room, slots, Transfer::SingleGopSurface)?;
        let capacity = slots.min(INITIAL_FRAMES).min(room.min(WINDOW_LIMIT) / format.bytes());
        if capacity < 2 || previous.abs_diff(target) <= 1 || (target..run.end).contains(&previous) {
            return Some(run);
        }
        let candidate = if held.as_ref().is_some_and(|h| h.ordinal == previous) {
            held
        } else if self.used.count_ones() == 1
            && let Some(i) = self.active_index(previous)
            && i < self.frames.len()
        {
            self.used = 0;
            Some(Held { ordinal: previous, frame: self.frames.swap_remove(i) })
        } else {
            None
        };
        if let Some(picture) = candidate {
            run.end = run.end.min(target + capacity - 1);
            self.sync_scan.as_mut()?.held = Some(picture);
        }
        Some(run)
    }

    pub(super) fn trim_hold(&mut self, format: Format, room: usize, slots: usize) {
        if let Some(scan) = &mut self.sync_scan
            && scan.held.is_some()
            && self.frames.len() >= slots.min(room.min(WINDOW_LIMIT) / format.bytes())
        {
            scan.held = None;
        }
    }

    // Every synchronous miss starts a fresh fragment at the preceding
    // IDR. Amortize that prefix only after a fully consumed, dense window.
    // Keep first reads, jumps, independent IDRs and held layers unchanged.
    pub(super) fn forward_transfer(&self, track: &Track, target: usize, ordinary: Transfer) -> Transfer {
        if matches!(ordinary, Transfer::TrimPreroll | Transfer::SingleGopSurface)
            && self.forward
            && matches!(Transfer::surface(self.first, self.frames.len(), self.used, target), Transfer::SequentialSurface)
            && self.sync_scan.as_ref().is_none_or(|scan| scan.spacing == 1 && scan.held.is_none() && scan.last + 1 == target)
            && track.samples.get(target).is_some_and(|sample| !sample.is_sync)
        {
            Transfer::SequentialGop
        } else {
            ordinary
        }
    }

    // Called on a demand miss after the old prediction has been retired.
    pub(super) fn demand(&mut self, format: Format, track: &Track, target: usize, room: usize, slots: usize, transfer: Transfer) -> Option<Batch> {
        if self.ready.as_ref().is_some_and(|(_, install)| install.native && install.pool) {
            return self.native_short(format, track, target, room, slots, transfer);
        }
        let pool = matches!(transfer, Transfer::PooledSurface);
        let stride = pool && self.scrub.reverse_stride(format, room, slots);
        let reverse = pool && !self.frames.is_empty() && target < self.first && (target + 1 == self.first || stride);
        let batch = if matches!(transfer, Transfer::SequentialGop) {
            let batch = Batch::plan(format, track, target, room, slots, transfer)?;
            if let Some(scan) = &mut self.sync_scan {
                scan.advance(target);
            }
            batch
        } else if matches!(transfer, Transfer::SingleGopSurface) {
            self.sync_demand(format, track, target, room, slots)?
        } else if reverse {
            let sustained = stride || (self.descending && self.used.count_ones() as usize == self.frames.len());
            Batch::reverse(format, track, target, room, slots, sustained)?
        } else {
            let keep = if pool && self.scattered(target) { slots.min(1) } else { slots };
            Batch::plan(format, track, target, room, keep, transfer)?
        };

        // Bypass the recency list on a continuous scan. Do not let a
        // one-use exhausted window displace another layer's active offset.
        let exhausted = self.forward && target == self.first + self.frames.len() && self.used.count_ones() as usize == self.frames.len();
        if !pool {
            self.parked.clear();
        } else {
            if !self.frames.is_empty() && !reverse && !exhausted {
                let mut window = Window::default();
                window.exchange(&mut self.first, &mut self.used, &mut self.frames);
                self.parked.insert(0, window);
            }
            self.fit_parked(batch, room, slots);
        }
        self.clear_active();
        self.descending = reverse || batch.target < target;
        Some(batch)
    }

    pub(super) fn publish(&mut self, batch: Batch, track: &Track, target: usize, pictures: Vec<VideoFrame>) -> Option<Arc<VideoFrame>> {
        if pictures.len() != batch.retained().len() {
            return None;
        }
        let distance = target.checked_sub(batch.target)?;
        if target >= batch.end || !distance.is_multiple_of(batch.step) {
            return None;
        }
        let offset = distance / batch.step;
        if let Some(scan) = &mut self.sync_scan {
            if scan.native_step.is_some() {
                scan.advance(target);
            }
            scan.spacing = batch.step;
        }
        self.first = batch.target;
        self.forward = !self.descending && !self.native_sparse();
        self.used = 1 << offset;
        self.frames = pictures
            .into_iter()
            .zip(batch.retained())
            .map(|(mut frame, index)| {
                let sample = &track.samples[index];
                frame.pts = Tick::from_units(sample.pts, i64::from(track.timescale));
                Arc::new(frame)
            })
            .collect();
        self.frames.get(offset).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::{Arc, Batch, Format, Route, Tick, Track, Transfer, VideoFrame, WINDOW_LIMIT};
    use crate::craft_source::hardware::{Codec, INPUT_LIMIT, MAX_FRAMES, isobmff, output, prefetch::Pending};
    use crate::craft_source::tests::generated_h264_movie;
    use craft_frame::PixelData;

    // Simulate the verified pipe boundary with one distinct NV12 luma per
    // source ordinal. Exercise the real planner, cache and timestamp mapping.
    fn publish(route: &mut Route, track: &Track, batch: Batch, target: usize) -> Arc<VideoFrame> {
        let bytes: Vec<_> = batch.downloads().flat_map(|i| [i as u8; 6]).collect();
        let pictures = output::read(batch, &bytes[..]).unwrap().frames;
        route.publish(batch, track, target, pictures).unwrap()
    }

    fn check(track: &Track, target: usize, frame: &VideoFrame) {
        assert_eq!(frame.pts, Tick::from_units(track.samples[target].pts, i64::from(track.timescale)));
        let PixelData::Yuv8 { planes, .. } = &frame.data else { panic!("expected NV12") };
        assert!(planes.iter().flat_map(|plane| plane.iter()).all(|&code| usize::from(code) == target));
    }

    #[test]
    fn native_forward_steps_share_one_idr_chain_and_never_serve_a_hole() {
        let movie = generated_h264_movie(130, 64, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let format = Format { width: 2, height: 2, codec: Codec::Avc, ten: false };
        for step in [3, 4, 8] {
            let mut route = Route::default();
            let mut inputs = 0;
            let mut independent = 0;
            let room = 2 * format.bytes();
            for target in (76..128).step_by(step) {
                let start = track.sync_sample_before(target);
                independent += target + 1 - start;
                let frame = if let Some((hit, _)) = route.lookup(target, true) {
                    hit
                } else {
                    let transfer = route.mac_transfer(target, true);
                    let run = route.native_short(format, track, target, room, 64, transfer).unwrap();
                    assert_eq!(run.start, start);
                    assert!(run.end <= 128 && run.retained().len() * format.bytes() <= room);
                    assert_eq!(run.downloads().last(), Some(run.end - 1));
                    inputs += run.end - run.start;
                    let frame = publish(&mut route, track, run, target);
                    if run.step > 1 {
                        assert_eq!(run.step, step);
                        assert!(route.cached(target + 1).is_none());
                    }
                    frame
                };
                check(track, target, &frame);
                assert!(Arc::ptr_eq(&frame, &route.lookup(target, true).unwrap().0));
            }
            assert!(inputs < independent);
            assert!(route.native_stride(track, 128).is_none());
        }
    }

    #[test]
    fn native_sparse_rollback_restores_dense_indices_and_keeps_the_source_clock() {
        let movie = generated_h264_movie(128, 64, 0);
        let mut file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &mut file.tracks[0];
        // Exercise mapping independently. Nonzero track origins are still
        // refused by the production admission gate.
        for sample in &mut track.samples {
            sample.pts += 91;
            sample.dts += 91;
        }
        assert!(!super::super::regular(track));
        let format = Format { width: 2, height: 2, codec: Codec::Avc, ten: false };
        let mut route = Route::default();
        let miss = |route: &mut Route, target, slots| {
            assert!(route.lookup(target, true).is_none());
            let transfer = route.mac_transfer(target, true);
            route.native_short(format, track, target, WINDOW_LIMIT, slots, transfer).unwrap()
        };
        for target in [72, 76] {
            let run = miss(&mut route, target, 1);
            check(track, target, &publish(&mut route, track, run, target));
        }
        let run = miss(&mut route, 80, 6);
        assert_eq!(run.downloads().collect::<Vec<_>>(), [80, 84, 88, 92]);
        // The helper sees ordinals since the IDR, never movie PTS or the
        // index into the sparse vector. Each miniature frame is six equal
        // bytes, so its two Adler terms are 6 and 21 times the byte.
        let bytes: Vec<_> = run.downloads().flat_map(|i| [i as u8; 6]).collect();
        let mut receipt = String::from("#hardware 0: videotoolbox\n#tb 0: 1/25\n#codec_id 0: rawvideo\n#dimensions 0: 2x2\n#sar 0: 1/1\n");
        for i in run.downloads() {
            use std::fmt::Write;
            let ordinal = i - 64;
            let sum = ((21 * i) << 16) | (6 * i);
            writeln!(receipt, "0,{ordinal},{ordinal},1,6,0x{sum:08x}").unwrap();
        }
        let verify = |text: &str| output::read(run, &bytes[..])?.verify_native(format, text.as_bytes());
        assert!(verify(&receipt.replace("0,20,20,", "0,17,17,")).is_err());
        let old = Arc::downgrade(&route.publish(run, track, 80, verify(&receipt).unwrap()).unwrap());
        check(track, 84, &route.lookup(84, true).unwrap().0);
        check(track, 76, &route.lookup(76, true).unwrap().0);
        assert!(old.upgrade().is_none());
        assert!(route.native_stride(track, 80).is_none());
        let gap = miss(&mut route, 81, 6);
        assert_eq!(gap.downloads().collect::<Vec<_>>(), [81]);
        check(track, 81, &publish(&mut route, track, gap, 81));
        route.clear();
        assert!(route.lookup(81, true).is_none() && route.native_stride(track, 86).is_none());
    }

    #[test]
    fn native_extended_forward_seeks_only_buy_complete_dense_intervals() {
        let movie = generated_h264_movie(156, 148, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let format = Format { width: 3840, height: 2160, codec: Codec::Hevc, ten: true };
        let tiny = Format { width: 2, height: 2, codec: Codec::Avc, ten: false };
        let trace = |slots: usize, room: usize| {
            let mut route = Route::default();
            let mut inputs = 0;
            let mut outputs = 0;
            for target in (120..148).step_by(4) {
                let frame = if let Some((hit, _)) = route.lookup(target, true) {
                    hit
                } else {
                    let slots = if target == 120 { 1 } else { slots };
                    let batch = route.native_window(format, track, target, room, slots, true).unwrap();
                    let count = batch.downloads().len();
                    assert!(matches!(count, 1 | 5));
                    assert_eq!(batch.step, 1);
                    assert_eq!(batch.start, track.sync_sample_before(target));
                    assert!(batch.end <= 148 && count <= slots && count * format.bytes() <= room);
                    if target <= 124 || target == 144 {
                        assert_eq!(count, 1, "no established stride or next step crosses the IDR");
                    }
                    inputs += batch.end - batch.start;
                    outputs += count;
                    publish(&mut route, track, Batch { format: tiny, ..batch }, target)
                };
                check(track, target, &frame);
            }
            (inputs, outputs)
        };
        let room = 5 * format.bytes();
        let tight = trace(4, room);
        assert_eq!(tight, trace(5, room - 1));
        let covered = trace(5, room);
        assert!(covered.0 < tight.0);
        assert!(covered.1 > tight.1, "dense coverage must charge its intervening pixels");
    }

    #[test]
    fn native_reverse_bridge_omits_whole_gops_but_preserves_required_references() {
        let movie = generated_h264_movie(80, 8, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let format = Format { width: 2, height: 2, codec: Codec::Avc, ten: false };
        // Bridge to an existing frame just before an IDR or partway
        // through either of the final two GOPs in the expanded run.
        for anchor in [39, 41, 50] {
            let mut route = Route::default();
            let request = |route: &mut Route, target, slots| {
                assert!(route.lookup(target, true).is_none());
                let transfer = route.mac_transfer(target, true);
                let run = route.native_short(format, track, target, WINDOW_LIMIT, slots, transfer).unwrap();
                let frame = publish(route, track, run, target);
                check(track, target, &frame);
                (run, Arc::downgrade(&frame))
            };
            let (_, parked) = request(&mut route, anchor, 1);
            request(&mut route, 64, 64);
            let (previous, _) = request(&mut route, 63, 64);
            for target in (previous.target..63).rev() {
                check(track, target, &route.lookup(target, true).unwrap().0);
            }
            let target = previous.target - 1;
            let expanded = Batch::reverse(format, track, target, WINDOW_LIMIT, 64, true).unwrap();
            let (bridge, _) = request(&mut route, target, 64);
            assert!(bridge.start > expanded.start);
            assert_eq!(bridge.start, track.sync_sample_before(anchor + 1));
            assert_eq!(bridge.download..bridge.end, anchor + 1..target + 1);
            for ordinal in (anchor + 1..target).rev() {
                check(track, ordinal, &route.lookup(ordinal, true).unwrap().0);
            }
            assert!(Arc::ptr_eq(&parked.upgrade().unwrap(), &route.lookup(anchor, true).unwrap().0));
        }
    }

    #[test]
    fn native_repeated_idr_crossings_displace_speculation_before_verified_seam_pictures() {
        let movie = generated_h264_movie(144, 128, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let format = Format { width: 2, height: 2, codec: Codec::Avc, ten: false };
        let bytes = format.bytes();
        // Enter from either side. The first turn has no history and can
        // fill the pool. The return must keep the opposite edge resident.
        for (sequence, width) in [(&[127, 127, 128, 127][..], 2), (&[128, 127, 128], 2), (&[126, 127, 128, 129, 128, 127], 4)] {
            for (slots, room) in [(width, WINDOW_LIMIT), (64, (width + 1) * bytes - 1)] {
                let mut route = Route::default();
                for &target in sequence {
                    let frame = if let Some((hit, _)) = route.lookup(target, true) {
                        hit
                    } else {
                        let transfer = route.mac_transfer(target, true);
                        let run = route
                            .native_short(format, track, target, room, slots, transfer)
                            .or_else(|| route.native_window(format, track, target, room, slots, true))
                            .unwrap();
                        assert_eq!(run.start, track.sync_sample_before(target));
                        let parked = route.parked.iter().map(|w| w.frames.len()).sum::<usize>();
                        assert!(parked + run.retained().len() <= width);
                        publish(&mut route, track, run, target)
                    };
                    check(track, target, &frame);
                }
                let edge = 128 - width / 2..128 + width / 2;
                let originals: Vec<_> = edge.clone().map(|target| route.lookup(target, true).expect("seam fits").0).collect();
                for target in edge.clone().rev().chain(edge.clone()) {
                    let (hit, _) = route.lookup(target, true).unwrap();
                    check(track, target, &hit);
                    assert!(Arc::ptr_eq(&hit, &originals[target - edge.start]));
                }
            }
        }
    }

    #[test]
    fn native_first_crossing_and_one_slot_still_request_the_available_run() {
        let movie = generated_h264_movie(32, 16, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let format = Format { width: 2, height: 2, codec: Codec::Avc, ten: false };
        for slots in [1, 2] {
            let mut route = Route::default();
            for target in [16, 16, 16, 15, 16] {
                if let Some((hit, _)) = route.lookup(target, true) {
                    check(track, target, &hit);
                    continue;
                }
                let transfer = route.mac_transfer(target, true);
                let run = route.native_short(format, track, target, WINDOW_LIMIT, slots, transfer).unwrap();
                if target == 15 || slots == 1 {
                    assert_eq!(run.retained().len(), slots);
                }
                check(track, target, &publish(&mut route, track, run, target));
            }
            assert_eq!(route.lookup(15, true).is_some(), slots > 1);
        }
    }

    #[test]
    fn native_seek_keeps_long_preroll_off_the_pipe_and_restores_reverse_pts() {
        let movie = generated_h264_movie(132, 128, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let format = Format { width: 2, height: 2, codec: Codec::Avc, ten: false };
        let mut route = Route::default();
        assert!(Batch::plan(format, track, 120, WINDOW_LIMIT, 16, Transfer::Surface).is_none());
        assert!(route.native_long_seek(format, track, 120, format.bytes() - 1, 16).is_none());
        assert!(route.native_long_seek(format, track, 120, WINDOW_LIMIT, 0).is_none());
        let first = route.native_long_seek(format, track, 120, format.bytes(), 16).unwrap();
        assert_eq!(first.downloads().collect::<Vec<_>>(), [120]);
        check(track, 120, &publish(&mut route, track, first, 120));

        let end = route.native_long_seek(format, track, 125, WINDOW_LIMIT, 16).unwrap();
        assert_eq!(end.start, 0);
        assert_eq!(end.downloads().collect::<Vec<_>>(), [125, 126, 127]);
        check(track, 125, &publish(&mut route, track, end, 125));
        let back = route.native_long_seek(format, track, 124, WINDOW_LIMIT, 3).unwrap();
        assert_eq!(back.downloads().collect::<Vec<_>>(), [122, 123, 124]);
        check(track, 124, &publish(&mut route, track, back, 124));
        check(track, 122, &route.lookup(122, false).unwrap().0);
        assert!(route.lookup(121, false).is_none());
        assert!(route.native_long_seek(format, track, 128, WINDOW_LIMIT, 16).is_none());
    }

    #[test]
    fn native_turns_reuse_verified_neighbors_without_shortening_the_decode() {
        let movie = generated_h264_movie(160, 160, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let format = Format { width: 2, height: 2, codec: Codec::Avc, ten: false };
        let bytes = format.bytes();
        let trace = |pool, slots, room| {
            let mut route = Route::default();
            let mut inputs = 0;
            let mut starts = 0;
            let mut original = None;
            for target in [135, 134, 135, 134, 135] {
                let frame = if let Some((hit, _)) = route.lookup(target, pool) {
                    if target == 135 {
                        assert!(Arc::ptr_eq(&hit, original.as_ref().unwrap()));
                    }
                    hit
                } else {
                    let run = route.native_window(format, track, target, room, slots, pool).unwrap();
                    let retained: usize = route.parked.iter().map(|w| w.frames.len()).sum();
                    let total = retained + run.retained().len();
                    assert!(total <= slots && total * bytes <= room);
                    assert_eq!(run.downloads().len(), super::INITIAL_FRAMES);
                    starts += 1;
                    inputs += run.end - run.start;
                    publish(&mut route, track, run, target)
                };
                check(track, target, &frame);
                original.get_or_insert(frame);
            }
            (starts, inputs)
        };
        let baseline = trace(false, 18, 18 * bytes);
        for (slots, room) in [(17, 18 * bytes), (18, 17 * bytes)] {
            let (starts, inputs) = trace(true, slots, room);
            assert!(starts < baseline.0 && inputs < baseline.1);
        }
        assert_eq!(trace(true, 16, 18 * bytes), baseline);
        assert_eq!(trace(true, 18, 17 * bytes - 1), baseline);

        // On a forward miss retain the *last* ordinals of the old run.
        // An unrequested picture must not inherit a clipped use bit.
        let mut route = Route::default();
        let first = route.native_window(format, track, 120, WINDOW_LIMIT, 18, true).unwrap();
        let far = Arc::downgrade(&publish(&mut route, track, first, 120));
        let near = Arc::downgrade(&route.lookup(135, true).unwrap().0);
        let next = route.native_window(format, track, 136, WINDOW_LIMIT, 18, true).unwrap();
        assert!(far.upgrade().is_none());
        check(track, 136, &publish(&mut route, track, next, 136));
        assert!(route.lookup(133, true).is_none());
        assert!(Arc::ptr_eq(&near.upgrade().unwrap(), &route.lookup(135, true).unwrap().0));
        assert_eq!(route.used.count_ones(), 1);
        check(track, 134, &route.lookup(134, true).unwrap().0);
        route.clear();
        assert!(near.upgrade().is_none());
    }

    #[test]
    fn native_ping_pong_crosses_multiple_verified_windows_and_clips_the_farthest_edge() {
        let movie = generated_h264_movie(192, 192, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let format = Format { width: 2, height: 2, codec: Codec::Avc, ten: false };
        let bytes = format.bytes();
        // Three full windows and a partial fourth. Exercise both limits
        // without requiring a Mac or an actual decoder process.
        for (slots, room) in [(50, 64 * bytes), (64, 51 * bytes - 1)] {
            let mut route = Route::default();
            let mut originals = Vec::new();
            for target in 120..184 {
                let frame = if let Some((hit, _)) = route.lookup(target, true) {
                    hit
                } else {
                    let batch = route.native_window(format, track, target, room, slots, true).unwrap();
                    assert_eq!(batch.download, target);
                    publish(&mut route, track, batch, target)
                };
                check(track, target, &frame);
                originals.push(Arc::downgrade(&frame));
                let count = route.frames.len() + route.parked.iter().map(|window| window.frames.len()).sum::<usize>();
                assert!(count <= slots && count * bytes <= room && route.parked.len() <= super::MAX_PARKED);
            }
            assert!(originals[..14].iter().all(|frame| frame.upgrade().is_none()));
            for target in (134..184).rev().chain(134..184).chain((134..184).rev()) {
                let (hit, _) = route.lookup(target, true).expect("the entire turn fits");
                check(track, target, &hit);
                assert!(Arc::ptr_eq(&hit, &originals[target - 120].upgrade().unwrap()));
            }
            route.clear();
            assert!(originals.iter().all(|frame| frame.upgrade().is_none()));
        }
    }

    #[test]
    fn native_isolated_jumps_keep_exact_endpoints_without_reading_a_suffix() {
        let movie = generated_h264_movie(192, 192, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let format = Format { width: 2, height: 2, codec: Codec::Avc, ten: false };
        let mut route = Route::default();
        let mut starts = 0;
        for target in [123, 171, 148, 171, 123, 148, 123, 171] {
            let frame = if let Some((hit, _)) = route.lookup(target, true) {
                hit
            } else {
                let run = route.native_window(format, track, target, WINDOW_LIMIT, 3, true).unwrap();
                if starts > 0 {
                    assert_eq!(run.download..run.end, target..target + 1);
                }
                starts += 1;
                publish(&mut route, track, run, target)
            };
            check(track, target, &frame);
        }
        assert_eq!(starts, 3);
        assert!(route.lookup(124, true).is_none());
        let resumed = route.native_window(format, track, 172, WINDOW_LIMIT, 3, true).unwrap();
        assert!(resumed.end > 173);
    }

    #[test]
    fn native_turns_survive_both_planners_and_forward_window_growth() {
        let movie = generated_h264_movie(160, 160, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let format = Format { width: 2, height: 2, codec: Codec::Avc, ten: false };
        let mut route = Route::default();
        let miss = |route: &mut Route, target| {
            assert!(route.lookup(target, true).is_none());
            let transfer = route.mac_transfer(target, true);
            let batch = route
                .native_short(format, track, target, WINDOW_LIMIT, 96, transfer)
                .or_else(|| route.native_window(format, track, target, WINDOW_LIMIT, 96, true))
                .unwrap();
            let frame = publish(route, track, batch, target);
            check(track, target, &frame);
            (batch, Arc::downgrade(&frame))
        };
        let (_, high) = miss(&mut route, 136);
        let (back, edge) = miss(&mut route, 135);
        for target in (back.target..135).rev() {
            check(track, target, &route.lookup(target, true).unwrap().0);
        }
        let (ordinary, _) = miss(&mut route, back.target - 1);
        assert!(ordinary.end - ordinary.start <= MAX_FRAMES);
        for target in back.target..=136 {
            check(track, target, &route.lookup(target, true).unwrap().0);
        }
        assert!(edge.upgrade().is_some() && high.upgrade().is_some());

        route.clear();
        let (first, original) = miss(&mut route, 40);
        for target in 41..first.end {
            check(track, target, &route.lookup(target, true).unwrap().0);
        }
        let (grown, _) = miss(&mut route, first.end);
        assert!(grown.retained().len() > first.retained().len());
        assert!(Arc::ptr_eq(&original.upgrade().unwrap(), &route.lookup(40, true).unwrap().0));
        let (jump, _) = miss(&mut route, 13);
        assert_eq!(jump.download..jump.end, 13..14);
    }

    #[test]
    fn native_gap_download_stops_at_the_verified_endpoint_in_either_direction() {
        let movie = generated_h264_movie(170, 170, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let format = Format { width: 2, height: 2, codec: Codec::Avc, ten: false };
        for (anchor, other, target) in [(150, 135, 136), (135, 150, 149)] {
            let mut route = Route::default();
            let seed = route.native_window(format, track, anchor, WINDOW_LIMIT, 1, true).unwrap();
            let original = Arc::downgrade(&publish(&mut route, track, seed, anchor));
            let jump = route.native_window(format, track, other, WINDOW_LIMIT, 15, true).unwrap();
            publish(&mut route, track, jump, other);
            let bridge = route.native_window(format, track, target, WINDOW_LIMIT, 15, true).unwrap();
            assert_eq!(bridge.download..bridge.end, 136..150);
            assert_eq!(bridge.start, track.sync_sample_before(target));
            check(track, target, &publish(&mut route, track, bridge, target));
            assert!(route.lookup(other, true).is_none());
            let hit = route.lookup(anchor, true).unwrap().0;
            assert!(Arc::ptr_eq(&original.upgrade().unwrap(), &hit));
            check(track, anchor, &hit);
        }
    }

    #[test]
    fn native_long_scans_replay_less_preroll_only_after_consuming_the_window() {
        let movie = generated_h264_movie(153, 152, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let tiny = Format { width: 2, height: 2, codec: Codec::Avc, ten: false };
        for ten in [false, true] {
            let format = Format { width: 3840, height: 2160, codec: Codec::Hevc, ten };
            let scan = |reverse: bool, room: usize| {
                let mut route = Route::default();
                if reverse {
                    // Step back from the next IDR so the first miss ends at 151.
                    let seed = route.demand(tiny, track, 152, room, 1, Transfer::Surface).unwrap();
                    publish(&mut route, track, seed, 152);
                }
                let mut inputs = 0;
                let mut outputs = 0;
                for i in 0..32 {
                    let target = if reverse { 151 - i } else { 120 + i };
                    if let Some((hit, _)) = route.lookup(target, false) {
                        check(track, target, &hit);
                        continue;
                    }
                    let run = route.native_long_seek(format, track, target, room, 64).unwrap();
                    assert_eq!(run.start, track.sync_sample_before(target));
                    assert!(run.end <= 152 && run.downloads().len() <= 16);
                    assert!(run.downloads().len() * format.bytes() <= room);
                    if reverse {
                        assert_eq!(run.end, target + 1);
                    } else {
                        assert_eq!(run.download, target);
                    }
                    inputs += run.end - run.start;
                    outputs += run.downloads().len();
                    // Preserve the UHD plan but label miniature planes by source ordinal.
                    let frame = publish(&mut route, track, Batch { format: tiny, ..run }, target);
                    check(track, target, &frame);
                }
                (inputs, outputs)
            };
            for reverse in [false, true] {
                let (baseline, _) = scan(reverse, WINDOW_LIMIT);
                let (inputs, outputs) = scan(reverse, 4 * WINDOW_LIMIT);
                assert!(inputs < baseline);
                if !reverse {
                    assert_eq!(outputs, 32);
                }
            }

            let mut route = Route::default();
            let first = route.native_long_seek(format, track, 120, 4 * WINDOW_LIMIT, 64).unwrap();
            publish(&mut route, track, Batch { format: tiny, ..first }, 120);
            check(track, 120, &route.lookup(120, false).unwrap().0);
            let skipped = route.native_long_seek(format, track, first.end, 4 * WINDOW_LIMIT, 64).unwrap();
            assert!(skipped.downloads().len() * format.bytes() <= WINDOW_LIMIT);
        }
    }

    #[test]
    fn sequential_windows_reduce_repeated_prefixes_without_crossing_idrs_or_changing_pts() {
        let movie = generated_h264_movie(64, 60, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let end = track.samples.iter().enumerate().skip(1).find(|(_, s)| s.is_sync).unwrap().0;
        for ordinary in [Transfer::TrimPreroll, Transfer::SingleGopSurface] {
            for ten in [false, true] {
                let format = Format { width: 3840, height: 2160, codec: Codec::Hevc, ten };
                let scan = |grow: bool, slots: usize| {
                    let mut route = Route::default();
                    let mut inputs = 0;
                    for target in 0..end {
                        if let Some((hit, _)) = route.lookup(target, false) {
                            check(track, target, &hit);
                            continue;
                        }
                        let transfer = if grow { route.forward_transfer(track, target, ordinary) } else { ordinary };
                        let batch = route.demand(format, track, target, 4 * WINDOW_LIMIT, slots, transfer).unwrap();
                        assert_eq!(batch.start, track.sync_sample_before(target));
                        assert!(batch.end <= end && batch.download == target && batch.retained().len() <= slots);
                        inputs += batch.end - batch.start;
                        // Keep the UHD planning costs but publish tiny labelled test planes.
                        let tiny = Batch { format: Format { width: 2, height: 2, ten: false, ..format }, ..batch };
                        check(track, target, &publish(&mut route, track, tiny, target));
                        assert!(!matches!(route.forward_transfer(track, batch.end, ordinary), Transfer::SequentialGop));
                    }
                    assert!(!matches!(route.forward_transfer(track, end, ordinary), Transfer::SequentialGop));
                    inputs
                };
                assert!(scan(true, 64) < scan(false, 64));
                assert_eq!(scan(true, 1), scan(false, 1));
            }
        }
    }

    #[test]
    fn synchronous_holds_share_verified_pictures_across_gops_and_release_them_on_clear() {
        let movie = generated_h264_movie(64, 16, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let format = Format { width: 2, height: 2, codec: Codec::Avc, ten: false };
        // Include a backward jump, a jump within a long GOP when only
        // two slots are available, and the final picture of the track.
        for (a, b, slots) in [(0, 32, 16), (63, 16, 2), (13, 3, 2)] {
            let mut route = Route::default();
            let mut originals = Vec::new();
            for step in 0..64 {
                let target = [a, b][step % 2];
                let frame = if let Some((hit, predict)) = route.cached(target) {
                    assert!(!predict);
                    hit
                } else {
                    let run = route.demand(format, track, target, WINDOW_LIMIT, slots, Transfer::SingleGopSurface).unwrap();
                    assert_eq!(run.start, track.sync_sample_before(target));
                    assert_eq!(run.download, target);
                    let frame = publish(&mut route, track, run, target);
                    originals.push(Arc::downgrade(&frame));
                    frame
                };
                check(track, target, &frame);
                assert!(Arc::ptr_eq(&frame, &originals[step % 2].upgrade().unwrap()));
            }
            assert_eq!(originals.len(), 2, "each distinct hold should open once");
            // A third disjoint miss after returning to the held frame
            // must keep only that frame and release the other position.
            check(track, a, &route.cached(a).unwrap().0);
            let third = 48;
            assert!(route.cached(third).is_none());
            let run = route.demand(format, track, third, WINDOW_LIMIT, slots, Transfer::SingleGopSurface).unwrap();
            check(track, third, &publish(&mut route, track, run, third));
            check(track, a, &route.cached(a).unwrap().0);
            assert!(originals[1].upgrade().is_none());
            route.clear();
            assert!(originals.iter().all(|frame| frame.upgrade().is_none()));
        }
    }

    #[test]
    fn synchronous_hold_respects_byte_and_slot_pressure_with_high_precision_chroma() {
        let movie = generated_h264_movie(64, 16, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        // The generated track supplies sample order only. Simulate the
        // verified P010 pipe, with distinct Y, Cb and Cr above eight bits.
        let format = Format { width: 2, height: 2, codec: Codec::Hevc, ten: true };
        let bytes = format.bytes();
        for (room, slots) in [(2 * bytes, 16), (WINDOW_LIMIT, 2)] {
            let mut route = Route::default();
            for target in [15, 32] {
                let run = route.demand(format, track, target, room, slots, Transfer::SingleGopSurface).unwrap();
                assert_eq!(run.end, target + 1);
                let words = [512u16, 512, 512, 512, 700, 900];
                let raw: Vec<_> = words.into_iter().flat_map(|v| ((v + target as u16) << 6).to_le_bytes()).collect();
                let pictures = output::read(run, &raw[..]).unwrap().frames;
                route.publish(run, track, target, pictures).unwrap();
            }
            route.trim_hold(format, room, slots);
            let held = route.cached(15).unwrap().0;
            assert_eq!(held.pts, Tick::from_units(track.samples[15].pts, i64::from(track.timescale)));
            let PixelData::Yuv16 { planes, bits: 10, .. } = &held.data else { panic!("expected P010") };
            for (plane, expected) in planes.iter().zip([527, 715, 915]) {
                assert!(plane.iter().all(|&code| code == expected));
            }
            if slots == 2 {
                route.trim_hold(format, room, 1);
            } else {
                route.trim_hold(format, bytes, slots);
            }
            assert!(route.cached(15).is_none());
            assert!(route.cached(32).is_some());
        }
    }

    #[test]
    fn synchronous_hold_does_not_shorten_an_overlapping_suffix_or_displace_a_one_slot_request() {
        let movie = generated_h264_movie(32, 16, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let format = Format { width: 2, height: 2, codec: Codec::Avc, ten: false };
        let mut route = Route::default();
        for (target, slots) in [(15, 16), (0, 16), (16, 1)] {
            let run = route.demand(format, track, target, WINDOW_LIMIT, slots, Transfer::SingleGopSurface).unwrap();
            check(track, target, &publish(&mut route, track, run, target));
            if target == 0 {
                check(track, 15, &route.cached(15).unwrap().0);
            }
        }
        assert!(route.cached(0).is_none());
        assert!(route.cached(15).is_none());
        check(track, 16, &route.cached(16).unwrap().0);
    }

    #[test]
    fn reverse_retime_reuses_only_the_requested_cadence_with_original_planes_and_pts() {
        let movie = generated_h264_movie(120, 120, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let format = Format { width: 2, height: 2, codec: Codec::Avc, ten: false };
        let mut route = Route::default();
        let (mut starts, mut requests, mut wire, mut before) = (0, 0, 0, 0);
        for target in (0..track.samples.len()).rev().step_by(2) {
            requests += 1;
            let old = Batch::plan(format, track, target, WINDOW_LIMIT, 16, Transfer::SingleGopSurface).unwrap();
            before += old.end - old.download;
            let frame = if let Some((hit, _)) = route.lookup(target, false) {
                hit
            } else {
                let run = route.demand(format, track, target, WINDOW_LIMIT, 16, Transfer::SingleGopSurface).unwrap();
                starts += 1;
                wire += run.downloads().len();
                if requests >= 3 {
                    assert_eq!(run.end, target + 1);
                    assert_eq!(run.start, track.sync_sample_before(target));
                    let expected: Vec<_> = (run.start..=target).rev().step_by(2).take(16).collect();
                    assert!(run.downloads().eq(expected.into_iter().rev()));
                }
                publish(&mut route, track, run, target)
            };
            check(track, target, &frame);
            let held = route.lookup(target, false).unwrap().0;
            assert!(Arc::ptr_eq(&frame, &held));
            if requests >= 3 {
                assert!(route.cached(target - 1).is_none(), "skipped ordinal aliased a verified picture");
            }
        }
        assert!(starts * 10 <= requests, "{starts} launches for {requests} requests");
        assert!(wire * 10 <= before, "{wire} downloads versus {before}");
    }

    #[test]
    fn stepped_reverse_stops_at_idrs_and_discards_cadence_on_a_turn() {
        let movie = generated_h264_movie(48, 16, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let format = Format { width: 2, height: 2, codec: Codec::Avc, ten: false };
        let mut route = Route::default();
        let request = |route: &mut Route, target, slots| {
            assert!(route.cached(target).is_none());
            let run = route.demand(format, track, target, WINDOW_LIMIT, slots, Transfer::SingleGopSurface).unwrap();
            check(track, target, &publish(route, track, run, target));
            run
        };
        request(&mut route, 31, 16);
        request(&mut route, 28, 16);
        let run = request(&mut route, 25, 16);
        assert!(run.downloads().eq([16, 19, 22, 25]));
        assert!(route.cached(13).is_none());
        check(track, 22, &route.cached(22).unwrap().0);
        check(track, 25, &route.cached(25).unwrap().0);
        // Off-grid backstep after the turn must read the real picture.
        let fresh = request(&mut route, 24, 16);
        assert_eq!(fresh.download, 24);
        check(track, 25, &route.cached(25).unwrap().0);
        request(&mut route, 22, 16);
        let single = request(&mut route, 19, 1);
        assert!(single.downloads().eq([19]));
        route.clear();
        assert_eq!(request(&mut route, 16, 16).download, 16);
    }

    #[test]
    fn stepped_reverse_charges_selected_precision_and_all_compressed_references() {
        let movie = generated_h264_movie(64, 64, 0);
        let mut file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &mut file.tracks[0];
        let format = Format { width: 3840, height: 2160, codec: Codec::Hevc, ten: true };
        let run = Batch::stepped_reverse(format, track, 61, WINDOW_LIMIT, 16, 4).unwrap();
        assert!(run.downloads().eq([57, 61]));
        assert!(run.retained().len() * format.bytes() <= WINDOW_LIMIT);
        assert!(Batch::stepped_reverse(format, track, 61, format.bytes() - 1, 16, 4).is_none());
        // Even a compressed picture that will not be downloaded must fit.
        track.samples[59].size = INPUT_LIMIT as u32;
        assert!(Batch::stepped_reverse(format, track, 61, WINDOW_LIMIT, 16, 4).is_none());
    }

    #[test]
    fn synchronous_reverse_scans_keep_verified_preroll_and_original_timestamps_across_holds() {
        let movie = generated_h264_movie(64, 64, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let format = Format { width: 2, height: 2, codec: Codec::Avc, ten: false };
        let mut route = Route::default();
        let mut starts = 0;
        let mut before = 0;
        let mut decoded = 0;
        for target in (0..track.samples.len()).rev() {
            // The old window began at the target, so no lower ordinal hit.
            let old = Batch::plan(format, track, target, WINDOW_LIMIT, 16, Transfer::SingleGopSurface).unwrap();
            before += old.end - old.start;
            let frame = if let Some((hit, _)) = route.cached(target) {
                hit
            } else {
                let batch = route.demand(format, track, target, WINDOW_LIMIT, 16, Transfer::SingleGopSurface).unwrap();
                starts += 1;
                decoded += batch.end - batch.start;
                assert_eq!(batch.start, track.sync_sample_before(target));
                assert_eq!(batch.download, batch.target);
                assert!(batch.end - batch.download <= 16);
                publish(&mut route, track, batch, target)
            };
            check(track, target, &frame);
            let held = route.cached(target).unwrap().0;
            assert!(Arc::ptr_eq(&frame, &held));
        }
        assert!(starts * 10 <= track.samples.len(), "reverse scan required {starts} starts");
        assert!(decoded * 10 <= before, "decoded {decoded} pictures versus {before}");
    }

    #[test]
    fn synchronous_reverse_respects_idrs_pressure_and_changes_of_direction() {
        let movie = generated_h264_movie(32, 8, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let format = Format { width: 2, height: 2, codec: Codec::Avc, ten: false };
        let request = |route: &mut Route, target, slots| {
            assert!(route.cached(target).is_none());
            let batch = route.demand(format, track, target, WINDOW_LIMIT, slots, Transfer::SingleGopSurface).unwrap();
            check(track, target, &publish(route, track, batch, target));
            batch
        };
        let mut route = Route::default();
        request(&mut route, 15, 16);
        request(&mut route, 14, 16);
        // A single backward step retains its forward neighbor. Hitting that
        // neighbor then returning to 14 starts a fresh backward sequence.
        check(track, 15, &route.cached(15).unwrap().0);
        check(track, 14, &route.cached(14).unwrap().0);
        let pair = request(&mut route, 13, 2);
        assert_eq!((pair.download, pair.end), (12, 14));
        check(track, 12, &route.cached(12).unwrap().0);
        let edge = request(&mut route, 11, 16);
        assert_eq!(edge.download, track.sync_sample_before(11));
        assert!(route.cached(7).is_none());
        for target in (8..11).rev() {
            check(track, target, &route.cached(target).unwrap().0);
        }
        let single = request(&mut route, 7, 1);
        assert_eq!((single.start, single.download, single.end), (track.sync_sample_before(7), 7, 8));
        let jump = request(&mut route, 22, 16);
        assert_eq!(jump.download, 22);
        request(&mut route, 21, 16);
        route.clear();
        assert_eq!(request(&mut route, 20, 16).download, 20);
    }

    #[test]
    fn a_held_hit_does_not_start_a_reverse_scan_at_the_inactive_position() {
        let movie = generated_h264_movie(64, 1, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let format = Format { width: 2, height: 2, codec: Codec::Avc, ten: false };
        let mut route = Route::default();
        let demand = |route: &mut Route, target| route.demand(format, track, target, WINDOW_LIMIT, 16, Transfer::SingleGopSurface).unwrap();
        let run = demand(&mut route, 0);
        let first = publish(&mut route, track, run, 0);
        let run = demand(&mut route, 32);
        let old = Arc::downgrade(&publish(&mut route, track, run, 32));
        assert!(Arc::ptr_eq(&first, &route.cached(0).unwrap().0));
        let run = demand(&mut route, 31);
        assert_eq!(run.download..run.end, 31..32);
        check(track, 31, &publish(&mut route, track, run, 31));
        assert!(Arc::ptr_eq(&first, &route.cached(0).unwrap().0));
        assert!(old.upgrade().is_none());
    }

    #[test]
    fn synchronous_idr_scans_amortize_launches_in_both_directions_without_reordering_source_time() {
        let movie = generated_h264_movie(64, 1, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let format = Format { width: 2, height: 2, codec: Codec::Avc, ten: false };
        let count = track.samples.len();
        for backwards in [false, true] {
            let mut route = Route::default();
            let mut starts = 0;
            for n in 0..count {
                let target = if backwards { count - 1 - n } else { n };
                let frame = if let Some((hit, _)) = route.cached(target) {
                    hit
                } else {
                    let run = route.demand(format, track, target, WINDOW_LIMIT, 64, Transfer::SingleGopSurface).unwrap();
                    starts += 1;
                    publish(&mut route, track, run, target)
                };
                check(track, target, &frame);
            }
            assert!(starts * 10 <= count, "scan required {starts} starts");
        }
    }

    #[test]
    fn synchronous_idr_groups_respect_jumps_slot_pressure_and_predicted_neighbors() {
        let movie = generated_h264_movie(12, 1, 0);
        let mut file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &mut file.tracks[0];
        let format = Format { width: 2, height: 2, codec: Codec::Avc, ten: false };
        let mut route = Route::default();
        let run = route.demand(format, track, 0, WINDOW_LIMIT, 16, Transfer::SingleGopSurface).unwrap();
        publish(&mut route, track, run, 0);
        assert!(route.adjacent_idrs(format, track, 3, WINDOW_LIMIT, 16).is_none());
        assert!(route.adjacent_idrs(format, track, 1, WINDOW_LIMIT, 1).is_none());
        let pair = route.adjacent_idrs(format, track, 1, 2 * format.bytes(), 16).unwrap();
        assert_eq!(pair.end - pair.start, 2);
        track.samples[3].is_sync = false;
        let limited = route.adjacent_idrs(format, track, 1, WINDOW_LIMIT, 16).unwrap();
        assert_eq!(limited.end, 3);
        track.samples[2].size = INPUT_LIMIT as u32;
        assert!(route.adjacent_idrs(format, track, 1, WINDOW_LIMIT, 16).is_none());
    }

    #[test]
    fn alternating_positions_reuse_both_runs_until_pressure_or_release() {
        let movie = generated_h264_movie(64, 16, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let format = Format { width: 2, height: 2, codec: Codec::Avc, ten: false };
        let mut route = Route::default();
        let mut starts = 0;
        for target in (0..32).flat_map(|i| [i, i + 32]) {
            let frame = if let Some((hit, predict)) = route.cached(target) {
                assert!(!predict);
                hit
            } else {
                let batch = route.demand(format, track, target, WINDOW_LIMIT, 64, Transfer::PooledSurface).unwrap();
                starts += 1;
                publish(&mut route, track, batch, target)
            };
            check(track, target, &frame);
        }
        assert!(starts * 10 <= 64, "alternation required {starts} starts");
        let consumer = route.cached(31).unwrap().0;
        let last = Arc::downgrade(&consumer);
        let other = Arc::downgrade(&route.cached(63).unwrap().0);
        let batch = route.demand(format, track, 0, format.bytes(), 64, Transfer::PooledSurface).unwrap();
        assert!(other.upgrade().is_none());
        assert!(route.cached(31).is_none());
        let current = Arc::downgrade(&publish(&mut route, track, batch, 0));
        route.clear();
        assert!(current.upgrade().is_none());
        check(track, 31, &consumer);
        drop(consumer);
        assert!(last.upgrade().is_none());
    }

    #[test]
    fn mac_pool_preserves_contiguous_growth_and_reuses_disjoint_offsets_only_when_enabled() {
        let movie = generated_h264_movie(48, 16, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let format = Format { width: 2, height: 2, codec: Codec::Avc, ten: false };
        for pool in [false, true] {
            let mut route = Route::default();
            let demand = |route: &mut Route, target| {
                let transfer = route.mac_transfer(target, pool);
                let batch = route.demand(format, track, target, WINDOW_LIMIT, 64, transfer).unwrap();
                publish(route, track, batch, target)
            };
            let original = demand(&mut route, 0);
            let first_len = route.frames.len();
            demand(&mut route, 32);
            let returned = route.cached(0);
            assert_eq!(returned.is_some(), pool);
            if let Some((hit, predict)) = returned {
                assert!(!predict && Arc::ptr_eq(&original, &hit));
            }
            route.clear();
            demand(&mut route, 0);
            for target in 1..first_len {
                check(track, target, &route.cached(target).unwrap().0);
            }
            demand(&mut route, first_len);
            assert!(route.frames.len() > first_len);
        }
    }

    #[test]
    fn three_offsets_share_verified_frames_and_pressure_evicts_the_least_recent() {
        let movie = generated_h264_movie(80, 16, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let format = Format { width: 2, height: 2, codec: Codec::Avc, ten: false };
        let mut route = Route::default();
        let mut starts = 0;
        for target in (0..16).flat_map(|i| [i, i + 16, i + 32]) {
            let frame = if let Some((hit, predict)) = route.cached(target) {
                assert!(!predict);
                hit
            } else {
                let batch = route.demand(format, track, target, WINDOW_LIMIT, 64, Transfer::PooledSurface).unwrap();
                starts += 1;
                publish(&mut route, track, batch, target)
            };
            check(track, target, &frame);
        }
        assert!(starts * 10 <= 48, "three offsets required {starts} starts");

        // Visit a fourth position and then refresh the oldest one. The fifth
        // position should displace the second, even with spare source slots.
        let batch = route.demand(format, track, 64, WINDOW_LIMIT, 128, Transfer::PooledSurface).unwrap();
        publish(&mut route, track, batch, 64);
        let first = route.cached(0).unwrap().0;
        let batch = route.demand(format, track, 48, WINDOW_LIMIT, 128, Transfer::PooledSurface).unwrap();
        publish(&mut route, track, batch, 48);
        assert!(route.cached(16).is_none());
        assert!(Arc::ptr_eq(&first, &route.cached(0).unwrap().0));

        // Enough slots for the incoming run and one parked position only.
        let batch = route.demand(format, track, 16, WINDOW_LIMIT, 32, Transfer::PooledSurface).unwrap();
        publish(&mut route, track, batch, 16);
        assert!(route.cached(32).is_none() && route.cached(48).is_none() && route.cached(64).is_none());
        assert!(Arc::ptr_eq(&first, &route.cached(0).unwrap().0));
        let released = Arc::downgrade(&route.cached(17).unwrap().0);
        drop(route);
        assert!(released.upgrade().is_none());
        check(track, 0, &first);
    }

    #[test]
    fn repeated_scrub_anchor_survives_a_short_scan_then_ages_out() {
        let movie = generated_h264_movie(96, 16, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let format = Format { width: 2, height: 2, codec: Codec::Avc, ten: false };
        let read = |route: &mut Route, target| {
            let frame = if let Some((hit, _)) = route.lookup(target, true) {
                hit
            } else {
                let batch = route.demand(format, track, target, WINDOW_LIMIT, 64, Transfer::PooledSurface).unwrap();
                publish(route, track, batch, target)
            };
            check(track, target, &frame);
            frame
        };
        let mut route = Route::default();
        let anchor = Arc::downgrade(&read(&mut route, 0));
        read(&mut route, 16);
        read(&mut route, 0);
        for target in [32, 48, 64, 80] {
            read(&mut route, target);
        }
        assert!(Arc::ptr_eq(&anchor.upgrade().unwrap(), &read(&mut route, 0)));

        // Visiting distinct pictures, even within one cached run, ages the
        // old loop. The extra slot must return to ordinary recency order.
        for target in (48..64).chain([32, 16, 64]) {
            read(&mut route, target);
        }
        assert!(anchor.upgrade().is_none());

        // A hold alone does not demonstrate a return from another position.
        route.clear();
        let held = Arc::downgrade(&read(&mut route, 0));
        for target in [0, 0, 16, 32, 48, 64] {
            read(&mut route, target);
        }
        assert!(held.upgrade().is_none());
    }

    #[test]
    fn scattered_seeks_stop_downloading_unused_tails_and_recover_on_the_next_step() {
        let movie = generated_h264_movie(80, 16, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let format = Format { width: 2, height: 2, codec: Codec::Avc, ten: false };
        let mut route = Route::default();
        let mut request = |target| {
            assert!(route.cached(target).is_none());
            let batch = route.demand(format, track, target, WINDOW_LIMIT, 64, Transfer::PooledSurface).unwrap();
            check(track, target, &publish(&mut route, track, batch, target));
            batch.end - batch.download
        };
        for target in [0, 32, 64, 16] {
            assert!(request(target) > 1);
        }
        assert_eq!(request(48), 1);
        assert_eq!(request(3), 1);
        assert!(request(4) > 1);
        check(track, 5, &route.cached(5).unwrap().0);
    }

    #[test]
    fn reverse_misses_keep_only_preroll_from_the_same_idr_and_select_the_tail() {
        let movie = generated_h264_movie(23, 7, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let format = Format { width: 2, height: 2, codec: Codec::Avc, ten: false };
        let mut route = Route::default();
        let mut hits = 0;
        for target in (0..track.samples.len()).rev() {
            let frame = if let Some((hit, predict)) = route.cached(target) {
                assert!(!predict);
                hits += 1;
                hit
            } else {
                let batch = route.demand(format, track, target, WINDOW_LIMIT, 4, Transfer::PooledSurface).unwrap();
                assert_eq!(batch.start, track.sync_sample_before(target));
                assert_eq!(batch.download, batch.target);
                assert!(batch.start <= batch.download && batch.end - batch.download <= 4);
                assert_eq!(batch.end, target + 1);
                publish(&mut route, track, batch, target)
            };
            check(track, target, &frame);
        }
        assert!(hits > track.samples.len() / 2);
    }

    #[test]
    fn reverse_prediction_fits_both_windows_and_retires_on_a_turn() {
        let movie = generated_h264_movie(32, 1, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let format = Format { width: 2, height: 2, codec: Codec::Avc, ten: false };
        let bytes = format.bytes();
        let mut route = Route { descending: true, ..Route::default() };
        let active = Batch { format, start: 16, download: 16, target: 16, end: 24, step: 1 };
        publish(&mut route, track, active, 23);
        for target in (18..23).rev() {
            let (frame, predict) = route.lookup(target, true).unwrap();
            check(track, target, &frame);
            assert_eq!(predict, target == 18);
        }
        let batch = route.prediction(format, track, 24 * bytes, 24).unwrap();
        let demand = Batch::reverse(format, track, 15, 24 * bytes, 24, true).unwrap();
        assert_eq!((batch.start, batch.download, batch.end), (demand.start, demand.download, demand.end));
        assert!(route.prediction(format, track, 24 * bytes - 1, 24).is_none());
        assert!(route.prediction(format, track, 24 * bytes, 23).is_none());
        let job = Pending::start(batch, true, |_| Ok(Vec::new())).unwrap();
        assert!(!job.matches(batch.target, 24 * bytes, 24));
        assert!(job.matches(15, 24 * bytes, 24));
        assert!(!job.matches(15, 15 * bytes, 24));
        route.pending = Some(job);
        for target in [18, 17, 16] {
            assert!(!route.lookup(target, true).unwrap().1);
            assert!(route.pending.is_some());
        }
        assert!(!route.lookup(17, true).unwrap().1);
        assert!(route.pending.is_none());
    }

    #[test]
    fn reverse_retime_groups_skipped_pictures_and_a_turn_resumes_forward_reads() {
        let movie = generated_h264_movie(96, 1, 0);
        let file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &file.tracks[0];
        let format = Format { width: 2, height: 2, codec: Codec::Avc, ten: false };
        let mut route = Route::default();
        let mut starts = 0;
        let mut requests = 0;
        for target in (0..96).rev().step_by(2) {
            requests += 1;
            let frame = if let Some((hit, predict)) = route.lookup(target, true) {
                assert!(!predict);
                hit
            } else {
                starts += 1;
                let batch = route.demand(format, track, target, 4 * WINDOW_LIMIT, 64, Transfer::PooledSurface).unwrap();
                publish(&mut route, track, batch, target)
            };
            check(track, target, &frame);
            let (held, predict) = route.lookup(target, true).unwrap();
            assert!(!predict && Arc::ptr_eq(&held, &frame));
        }
        assert!(starts * 10 <= requests);
        assert!(route.lookup(50, true).is_none());
        let turn = route.demand(format, track, 50, WINDOW_LIMIT, 64, Transfer::PooledSurface).unwrap();
        assert_eq!(turn.download, 50);
        assert!(turn.end > 51);
    }

    #[test]
    fn sustained_reverse_can_span_idrs_but_cannot_overdraw_the_fragment() {
        let movie = generated_h264_movie(32, 1, 0);
        let mut file = isobmff::open(movie.bytes.as_ref()).unwrap();
        let track = &mut file.tracks[0];
        assert!(track.samples.iter().all(|s| s.is_sync));
        let format = Format { width: 3840, height: 2160, codec: Codec::Hevc, ten: true };
        let room = 4 * WINDOW_LIMIT;
        let mut route = Route::default();
        let mut starts = 0;
        for target in (0..track.samples.len()).rev() {
            if let Some((hit, predict)) = route.cached(target) {
                assert!(!predict);
                check(track, target, &hit);
                continue;
            }
            let batch = route.demand(format, track, target, room, 64, Transfer::PooledSurface).unwrap();
            starts += 1;
            assert_eq!(batch.start, batch.download);
            assert!((batch.end - batch.download) * format.bytes() <= room);
            // Keep the planned ordinals and substitute miniature wire planes.
            let small = Batch { format: Format { width: 2, height: 2, codec: Codec::Avc, ten: false }, ..batch };
            check(track, target, &publish(&mut route, track, small, target));
        }
        assert!(starts < track.samples.len() / 2);
        track.samples[8].size = INPUT_LIMIT as u32;
        let batch = Batch::reverse(format, track, 11, room, 64, true).unwrap();
        assert!(batch.start > 8 && batch.start < 11);
        assert!(Batch::reverse(format, track, 11, format.bytes() - 1, 64, true).is_none());
    }
}
