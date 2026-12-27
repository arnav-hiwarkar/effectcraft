//! Exactly one outstanding mix. The encoder travels with it, so a second
//! submission cannot race the first or start another priming interval.

use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::{Builder, JoinHandle};
use std::time::Duration;

use craft_audio::aac::Encoder;
use web_time::Instant;

use super::{AudioSample, Result, enc, encode_aac};

struct Work {
    encoder: Box<Encoder>,
    pcm: Vec<f32>,
}

// Bound the codec work between shutdown checks even for a low frame
// rate movie with a large mix. Only MovieAudio::finish flushes the encoder.
const BATCH_SAMPLES: usize = 8 * craft_audio::aac::FRAME_LEN;

impl Work {
    fn encode(mut self, channels: usize, mut cancelled: impl FnMut() -> bool) -> Option<Done> {
        let start = Instant::now();
        let mut packets = Vec::new();
        for pcm in self.pcm.chunks(BATCH_SAMPLES * channels) {
            if cancelled() {
                return None;
            }
            let batch = encode_aac(&mut self.encoder, pcm, channels);
            if packets.is_empty() {
                packets = batch;
            } else {
                packets.extend(batch);
            }
        }
        if cancelled() {
            return None;
        }
        Some(Done { encoder: self.encoder, packets, elapsed: start.elapsed() })
    }
}

pub(super) struct Done {
    pub encoder: Box<Encoder>,
    pub packets: Vec<AudioSample>,
    pub elapsed: Duration,
}

pub(super) struct Worker {
    tx: Option<SyncSender<Work>>,
    rx: Receiver<Done>,
    pending: Cell<bool>,
    cancelled: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    _grant: crate::resources::Grant,
}

impl Worker {
    pub(super) fn start(channels: usize) -> Option<Self> {
        if !(1..=2).contains(&channels) {
            return None;
        }
        // PCM and planar storage up to 2 MiB each, plus packet and thread headroom.
        let grant = crate::resources::try_acquire(1, 8 << 20, 0)?;
        let (tx, input) = sync_channel::<Work>(1);
        // One slot even on cancellation: Drop can join without taking a result.
        let (output, rx) = sync_channel(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&cancelled);
        let thread = Builder::new()
            .name("export-aac".into())
            .spawn(move || {
                while let Ok(work) = input.recv() {
                    let Some(done) = work.encode(channels, || stop.load(Ordering::Relaxed)) else { break };
                    if output.try_send(done).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self { tx: Some(tx), rx, pending: Cell::new(false), cancelled, thread: Some(thread), _grant: grant })
    }

    pub(super) fn submit(&self, encoder: Box<Encoder>, pcm: Vec<f32>) -> Result<()> {
        // The request slot is already free while encoding or while an unread
        // result holds the encoder, even if it yielded no complete packets.
        if self.pending.get() {
            return Err(enc("AAC worker still has an outstanding mix"));
        }
        let tx = self.tx.as_ref().ok_or_else(|| enc("AAC worker closed"))?;
        tx.try_send(Work { encoder, pcm }).map_err(|_| enc("AAC worker refused submission"))?;
        self.pending.set(true);
        Ok(())
    }

    pub(super) fn receive(&self) -> Result<Done> {
        if !self.pending.replace(false) {
            return Err(enc("AAC worker has no outstanding mix"));
        }
        let done = self.rx.recv().map_err(|_| enc("AAC worker stopped before returning packets"))?;
        log::debug!(target: "effectcraft_export::aac_worker", "Received {} AAC packets in {:?}", done.packets.len(), done.elapsed);
        Ok(done)
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // Disconnect alone would let recv return any buffered work. Signal
        // first and retain the grant through join and disposal of unread output.
        self.cancelled.store(true, Ordering::Relaxed);
        drop(self.tx.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_audio::aac::EncoderConfig;

    #[test]
    fn stereo_batches_preserve_a_partial_tail_and_single_flush() {
        let make = || Box::new(Encoder::new(EncoderConfig::cbr(44_100, 2, 192_000)).unwrap());
        let mut serial = make();
        let pcm: Vec<_> = (0..2 * (2 * BATCH_SAMPLES + 13)).map(|i| (i % 307) as f32 / 256.0 - 0.6).collect();
        let expected = encode_aac(&mut serial, &pcm, 2);
        let Done { mut encoder, packets, .. } = Work { encoder: make(), pcm }.encode(2, || false).unwrap();
        assert_eq!(packets, expected);
        assert_eq!(encoder.flush(), serial.flush());
    }

    #[test]
    fn cancellation_discards_buffered_and_partly_encoded_mixes() {
        for stop_after in [0, 1, 2, 4] {
            let encoder = Box::new(Encoder::new(EncoderConfig::cbr(48_000, 1, 96_000)).unwrap());
            let work = Work { encoder, pcm: vec![0.125; 3 * BATCH_SAMPLES + 1] };
            let mut checks = 0;
            let result = work.encode(1, || {
                checks += 1;
                checks > stop_after
            });
            assert!(result.is_none(), "a cancelled mix must never reach the mux");
            assert_eq!(checks, stop_after + 1, "stop at the first cancelled batch");
        }
    }

    #[test]
    fn aac_handoff_keeps_history_across_partial_packets_and_stop() {
        let make = || Box::new(Encoder::new(EncoderConfig::cbr(48_000, 1, 96_000)).unwrap());
        let worker = Worker::start(1).expect("one AAC worker");
        let (mut serial, mut parallel) = (make(), make());
        let mut i = 0;
        for count in [7, 1017, 1601, 1602, 2049, 1] {
            let pcm: Vec<_> = (i..i + count).map(|k| ((k % 173) as f32 - 86.0) / 128.0).collect();
            i += count;
            worker.submit(parallel, pcm.clone()).unwrap();
            if count == 7 {
                assert!(worker.submit(make(), vec![0.0; 1]).is_err(), "a pending partial mix still owns the slot");
            }
            let expected = encode_aac(&mut serial, &pcm, 1);
            let Done { encoder, packets, .. } = worker.receive().unwrap();
            assert_eq!(packets, expected);
            parallel = encoder;
        }
        assert_eq!(parallel.flush(), serial.flush());
        assert!(worker.receive().is_err(), "an idle receive must not wait for another mix");
        // Cancellation can leave the only result unread. Joining must not
        // require the mux owner to visit another video boundary.
        worker.submit(make(), vec![0.0; 2048]).unwrap();
        let cancelled = Arc::clone(&worker.cancelled);
        drop(worker);
        assert!(cancelled.load(Ordering::Relaxed));
    }
}
