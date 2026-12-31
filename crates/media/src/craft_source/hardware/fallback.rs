//! Count the result of software recovery separately from the hardware decline.
//! Counters follow the declining cursor, including when it gets parked.
use std::sync::atomic::{AtomicU64, Ordering};

use craft_media_source::{MediaError, Result};

#[derive(Default)]
pub(super) struct Outcomes {
    exact: AtomicU64,
    mismatch: AtomicU64,
    cancelled: AtomicU64,
    failed: AtomicU64,
}

pub(in crate::craft_source) struct Recovery {
    pub(super) outcomes: std::sync::Arc<Outcomes>,
    pub(super) cursor: usize,
    pub(super) route_total: u64,
}

impl Recovery {
    pub(in crate::craft_source) fn finish<T>(self, track: usize, ordinal: usize, target: i64, result: Result<(T, i64)>) -> Result<T> {
        let Self { outcomes, cursor, route_total } = self;
        let actual = result.as_ref().map(|(_, pts)| *pts);
        let (reason, count) = match actual {
            Ok(pts) if pts == target => ("exact", &outcomes.exact),
            Ok(_) => ("pts_mismatch", &outcomes.mismatch),
            Err(MediaError::Cancelled) => ("cancelled", &outcomes.cancelled),
            Err(_) => ("decode_error", &outcomes.failed),
        };
        let total = count.fetch_add(1, Ordering::Relaxed) + 1;
        log::debug!(
            "media: hw_decode route=software_result track={track} ordinal={ordinal} target_pts={target} actual_pts={:?} reason={reason} reason_total={total} cursor={cursor} route_total={route_total}",
            actual.ok()
        );
        // The ordinary software reader can substitute a nearby picture. Never
        // accept that as recovery of a specific hardware seek.
        if let Ok(pts) = actual
            && pts != target
        {
            return Err(MediaError::Decode(format!("hardware fallback requested track PTS {target}, software returned {pts}")));
        }
        result.map(|(picture, _)| picture)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::craft_source::{FrameRequest, MediaSource, VideoState, open_isobmff_with_workers, tests::generated_h264_movie};
    use craft_frame::PixelData;
    use effectcraft_time::Tick;
    use std::sync::Arc;

    #[test]
    fn recovery_keeps_the_declining_cursor_and_request_across_a_swap() {
        use super::super::Route;
        let mut active = Route::for_cursor(7);
        active.fallback = Some(Arc::default());
        active.software_requests = 2;
        let mut other = Route::for_cursor(8);
        other.fallback = Some(Arc::default());
        other.software_requests = active.software_requests;

        let pending = active.recovery().unwrap();
        std::mem::swap(&mut active, &mut other);
        other.software_requests += 1;
        assert_ne!(pending.cursor, active.recovery().unwrap().cursor);
        assert_eq!(pending.cursor, other.cursor);
        assert_eq!(pending.route_total, active.software_requests);
        pending.finish(0, 4, 40, Ok(((), 40))).unwrap();
        assert_eq!(other.fallback.unwrap().exact.load(Ordering::Relaxed), 1);
        assert_eq!(active.fallback.unwrap().exact.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn cancellation_and_decode_errors_stay_distinct() {
        let outcomes = Arc::new(Outcomes::default());
        let recover = |error| Recovery { outcomes: outcomes.clone(), cursor: 0, route_total: 1 }.finish::<()>(0, 0, 0, Err(error));
        assert!(matches!(recover(MediaError::Cancelled), Err(MediaError::Cancelled)));
        assert!(matches!(recover(MediaError::Decode("missing".into())), Err(MediaError::Decode(_))));
        assert_eq!(outcomes.cancelled.load(Ordering::Relaxed), 1);
        assert_eq!(outcomes.failed.load(Ordering::Relaxed), 1);
        assert_eq!(outcomes.exact.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn seek_back_after_decline_recovers_exact_pixels_and_rejects_a_neighbour() {
        let movie = generated_h264_movie(40, 20, 0);
        let open = || open_isobmff_with_workers("seek.mp4", Arc::new(movie.bytes.clone()), 1).unwrap().unwrap();
        let control = open();
        let media = open();
        let outcomes = Arc::new(Outcomes::default());
        // Simulate an unavailable installation without changing process environment.
        for (source, receipt) in [(&media, Some(outcomes.clone())), (&control, None)] {
            let mut video = source.video.as_ref().unwrap().lock().unwrap();
            let VideoState::Packet(state) = &mut *video else { panic!("expected packet decoder") };
            state.hardware.tried = true;
            state.hardware.unavailable = receipt.as_ref().map(|_| "install");
            state.hardware.fallback = receipt;
        }
        for index in [30, 4, 4] {
            let time = Tick::from_units(index, 25);
            let actual = media.video_frame(FrameRequest::full(time)).unwrap();
            let expected = control.video_frame(FrameRequest::full(time)).unwrap();
            assert_eq!(actual.pts, time);
            let (PixelData::Yuv8 { planes, .. }, PixelData::Yuv8 { planes: original, .. }) = (&actual.data, &expected.data) else {
                panic!("expected 8-bit planes");
            };
            assert!(planes == original);
        }
        // The repeat hit never requested hardware or software recovery.
        assert_eq!(outcomes.exact.load(Ordering::Relaxed), 2);

        // Model a drained stream missing the next picture. Only the ordinary
        // software reader may substitute the previous picture.
        for source in [&media, &control] {
            let mut video = source.video.as_ref().unwrap().lock().unwrap();
            let VideoState::Packet(state) = &mut *video else { panic!("expected packet decoder") };
            state.next_decode_idx = source.file.sample_count(source.video_track_idx.unwrap());
            state.flushed = true;
        }
        let missing = Tick::from_units(15, 25);
        assert!(control.video_frame(FrameRequest::full(missing)).unwrap().pts < missing);
        assert!(matches!(media.video_frame(FrameRequest::full(missing)), Err(MediaError::Decode(_))));
        assert_eq!(outcomes.mismatch.load(Ordering::Relaxed), 1);
    }
}
