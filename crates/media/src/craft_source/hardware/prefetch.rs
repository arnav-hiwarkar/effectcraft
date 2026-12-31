//! One speculative batch per source. Only owned fragment bytes leave the
//! caller, never the source cursor or either of its software caches.
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use craft_frame::VideoFrame;
use craft_media_source::cancel::{Context, cancelled};

use super::Batch;

type Pictures = io::Result<Vec<VideoFrame>>;

pub(super) struct Pending {
    pub(super) batch: Batch,
    pub(super) reverse: bool,
    stop: Arc<AtomicBool>,
    output: Receiver<Pictures>,
}

impl Pending {
    pub(super) fn start(batch: Batch, reverse: bool, decode: impl FnOnce(&AtomicBool) -> Pictures + Send + 'static) -> io::Result<Self> {
        let (sender, output) = mpsc::sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let signal = stop.clone();
        let context = Context::current();
        thread::Builder::new().name("movie-prefetch".into()).spawn(move || {
            context.run(|| {
                let result = decode(&signal);
                if !signal.load(Ordering::Acquire) {
                    let _ = sender.send(if cancelled() { Err(io::ErrorKind::Interrupted.into()) } else { result });
                }
            });
        })?;
        Ok(Self { batch, reverse, stop, output })
    }

    pub(super) fn matches(&self, target: usize, room: usize, slots: usize) -> bool {
        let count = self.batch.retained().len();
        // The helper always emits ascending ordinals. Reverse playback
        // must enter at the verified tail, never at the first wire picture.
        let matches = if self.reverse {
            target == self.batch.end - 1
        } else {
            // Adjacent render requests can reach the reader out of order.
            // Keep the first picture for the late request. Never wait for a
            // distant seek or treat a skipped ordinal as a retained frame.
            target == self.batch.target || (self.batch.step == 1 && count > 1 && target == self.batch.target + 1)
        };
        matches && count <= slots && count * self.batch.format.bytes() <= room
    }

    pub(super) fn finish(self) -> Pictures {
        loop {
            if cancelled() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            match self.output.recv_timeout(Duration::from_millis(4)) {
                Ok(result) => return result,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return Err(io::Error::other("hardware prefetch worker stopped")),
            }
        }
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        // Cancellation never waits on a driver. The process and pipe workers
        // retain the shared permit until they have really gone away.
        self.stop.store(true, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::{Arc, AtomicBool, Batch, Ordering, Pending, cancelled, io, mpsc};
    use crate::craft_source::hardware::{Codec, Format, Route, output};
    use craft_frame::PixelData;
    use craft_media_source::cancel::with_cancel;

    fn batch() -> Batch {
        Batch { format: Format { width: 2, height: 2, codec: Codec::Avc, ten: false }, start: 0, target: 4, download: 4, end: 5, step: 1 }
    }

    #[test]
    fn adjacent_entry_still_charges_the_complete_dense_window() {
        let dense = Batch { end: 8, ..batch() };
        let slots = dense.retained().len();
        let bytes = slots * dense.format.bytes();
        let job = Pending::start(dense, false, |_| Ok(Vec::new())).unwrap();
        assert!(job.matches(5, bytes, slots));
        assert!(!job.matches(5, bytes - 1, slots));
        assert!(!job.matches(5, bytes, slots - 1));
        assert!(!job.matches(6, bytes, slots));
        let sparse = Pending::start(Batch { step: 2, ..dense }, false, |_| Ok(Vec::new())).unwrap();
        assert!(!sparse.matches(5, bytes, slots));
        let reverse = Pending::start(dense, true, |_| Ok(Vec::new())).unwrap();
        assert!(reverse.matches(7, bytes, slots));
        assert!(!reverse.matches(6, bytes, slots));
    }

    #[test]
    fn forward_only_once_and_no_extra_plane_copy() {
        let batch = batch();
        let picture = output::read(batch, &[1, 2, 3, 4, 5, 6][..]).unwrap().frames.pop().unwrap();
        let frame = Arc::new(picture.clone());
        let mut route = Route { frames: (0..4).map(|_| Arc::clone(&frame)).collect(), forward: true, used: 1, ..Route::default() };
        // The route's four clones are the only extra owners: keeping `frame`
        // alive would keep the planes alive past `route.clear()` below.
        drop(frame);
        assert!(!route.record_hit(0));
        assert!(!route.record_hit(1));
        assert!(route.record_hit(2));
        assert!(!route.record_hit(2));
        assert!(!route.record_hit(3));
        let PixelData::Yuv8 { planes, .. } = &picture.data else { panic!("expected NV12") };
        let originals = planes.each_ref().map(Arc::downgrade);
        let job = Pending::start(batch, false, move |_| Ok(vec![picture])).unwrap();
        assert!(!job.matches(3, 6, 1));
        assert!(!job.matches(4, 5, 1));
        assert!(!job.matches(4, 6, 0));
        assert!(job.matches(4, 6, 1));
        let frames = job.finish().unwrap();
        let PixelData::Yuv8 { planes, .. } = &frames[0].data else { panic!("expected NV12") };
        for (original, returned) in originals.iter().zip(planes) {
            assert!(Arc::ptr_eq(&original.upgrade().unwrap(), returned));
        }
        drop(frames);
        route.clear();
        assert!(originals.iter().all(|plane| plane.upgrade().is_none()));
    }

    #[test]
    fn seek_retires_worker_and_cancelled_request_cannot_publish() {
        let (release, wait) = mpsc::channel();
        let (report, result) = mpsc::channel();
        let job = Pending::start(batch(), false, move |signal| {
            wait.recv().unwrap();
            report.send(signal.load(Ordering::Acquire)).unwrap();
            Ok(Vec::new())
        })
        .unwrap();
        let mut route = Route { used: 0b111, forward: true, pending: Some(job), ..Route::default() };
        assert!(!route.record_hit(0));
        release.send(()).unwrap();
        assert!(result.recv().unwrap());
        assert!(route.pending.is_none());
        let flag = Arc::new(AtomicBool::new(false));
        let (release, wait) = mpsc::channel();
        let job = with_cancel(&flag, || {
            Pending::start(batch(), false, move |_| {
                wait.recv().unwrap();
                assert!(cancelled());
                Ok(Vec::new())
            })
        })
        .unwrap();
        flag.store(true, Ordering::Release);
        release.send(()).unwrap();
        assert_eq!(job.finish().unwrap_err().kind(), io::ErrorKind::Interrupted);
    }
}
