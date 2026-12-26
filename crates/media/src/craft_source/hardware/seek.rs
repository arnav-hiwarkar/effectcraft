//! Two positions in one source can alternate on every output frame. Keep the
//! other verified CPU window in the space otherwise reserved for prediction.
//! Neither window owns a device surface, process permit or software cursor.
use std::sync::Arc;

use craft_frame::VideoFrame;
use craft_media::isobmff::Track;
use effectcraft_time::Tick;

use super::{Batch, Format, INITIAL_FRAMES, INPUT_LIMIT, Route, Transfer, WINDOW_LIMIT, stats};

#[derive(Default)]
pub(super) struct Window {
    first: usize,
    used: u64,
    frames: Vec<Arc<VideoFrame>>,
}

impl Window {
    pub(super) fn clear(&mut self) {
        if self.frames.is_empty() {
            return;
        }
        stats::evicted(self.frames.len() as u64);
        self.frames.clear();
        self.used = 0;
    }

    fn exchange(&mut self, first: &mut usize, used: &mut u64, frames: &mut Vec<Arc<VideoFrame>>) {
        std::mem::swap(&mut self.first, first);
        std::mem::swap(&mut self.used, used);
        std::mem::swap(&mut self.frames, frames);
    }
}

impl Batch {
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
    pub(super) fn cached(&mut self, target: usize) -> Option<(Arc<VideoFrame>, bool)> {
        if let Some(i) = target.checked_sub(self.first)
            && let Some(hit) = self.frames.get(i).cloned()
        {
            return Some((hit, self.record_hit(i)));
        }
        let i = target.checked_sub(self.parked.first)?;
        let hit = self.parked.frames.get(i)?.clone();
        self.pending = None;
        self.forward = false;
        self.descending = false;
        self.parked.exchange(&mut self.first, &mut self.used, &mut self.frames);
        self.used |= 1 << i;
        Some((hit, false))
    }

    // Called on a demand miss after the old prediction has been retired.
    pub(super) fn demand(&mut self, format: Format, track: &Track, target: usize, room: usize, slots: usize, transfer: Transfer) -> Option<Batch> {
        let pool = matches!(transfer, Transfer::PooledSurface);
        let reverse = pool && !self.frames.is_empty() && target + 1 == self.first;
        let batch = if reverse {
            let sustained = self.descending && self.used.count_ones() as usize == self.frames.len();
            Batch::reverse(format, track, target, room, slots, sustained)?
        } else {
            Batch::plan(format, track, target, room, slots, transfer)?
        };

        // When one offset exhausts its run, keep the *other* offset, even
        // when both run boundaries occur on successive requests.
        if !pool {
            self.parked.clear();
        } else if !self.frames.is_empty() && !reverse && (target != self.first + self.frames.len() || self.used.count_ones() as usize != self.frames.len()) {
            self.parked.exchange(&mut self.first, &mut self.used, &mut self.frames);
        }
        self.clear_active();
        self.descending = reverse;
        let combined = self.parked.frames.len() + batch.end - batch.target;
        if combined > slots || combined * format.bytes() > room.min(4 * WINDOW_LIMIT) {
            self.parked.clear();
        }
        Some(batch)
    }

    pub(super) fn publish(&mut self, batch: Batch, track: &Track, target: usize, pictures: Vec<VideoFrame>) -> Option<Arc<VideoFrame>> {
        let offset = target.checked_sub(batch.target)?;
        self.first = batch.target;
        self.forward = !self.descending;
        self.used = 1 << offset;
        self.frames = pictures
            .into_iter()
            .zip(&track.samples[batch.target..batch.end])
            .map(|(mut frame, sample)| {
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
    use crate::craft_source::hardware::{Codec, INPUT_LIMIT, isobmff, output};
    use crate::craft_source::tests::generated_h264_movie;
    use craft_frame::PixelData;

    // Simulate the verified pipe boundary with one distinct NV12 luma per
    // source ordinal. Exercise the real planner, cache and timestamp mapping.
    fn publish(route: &mut Route, track: &Track, batch: Batch, target: usize) -> Arc<VideoFrame> {
        let bytes: Vec<_> = (batch.download..batch.end).flat_map(|i| [i as u8; 6]).collect();
        let pictures = output::read(batch, &bytes[..]).unwrap().frames;
        route.publish(batch, track, target, pictures).unwrap()
    }

    fn check(track: &Track, target: usize, frame: &VideoFrame) {
        assert_eq!(frame.pts, Tick::from_units(track.samples[target].pts, i64::from(track.timescale)));
        let PixelData::Yuv8 { planes, .. } = &frame.data else { panic!("expected NV12") };
        assert!(planes.iter().flat_map(|plane| plane.iter()).all(|&code| usize::from(code) == target));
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
