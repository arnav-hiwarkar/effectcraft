//! Exactly one outstanding mix. The encoder travels with it, so a second
//! submission cannot race the first or start another priming interval.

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

pub(super) struct Done {
    pub encoder: Box<Encoder>,
    pub packets: Vec<AudioSample>,
    pub elapsed: Duration,
}

pub(super) struct Worker {
    tx: Option<SyncSender<Work>>,
    rx: Receiver<Done>,
    thread: Option<JoinHandle<()>>,
    _grant: crate::resources::Grant,
}

impl Worker {
    pub(super) fn start(channels: usize) -> Option<Self> {
        // PCM and planar storage up to 2 MiB each, plus packet and thread headroom.
        let grant = crate::resources::try_acquire(1, 8 << 20, 0)?;
        let (tx, input) = sync_channel::<Work>(1);
        // One slot even on cancellation: Drop can join without taking a result.
        let (output, rx) = sync_channel(1);
        let thread = Builder::new()
            .name("export-aac".into())
            .spawn(move || {
                while let Ok(Work { mut encoder, pcm }) = input.recv() {
                    let start = Instant::now();
                    let packets = encode_aac(&mut encoder, &pcm, channels);
                    if output.send(Done { encoder, packets, elapsed: start.elapsed() }).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self { tx: Some(tx), rx, thread: Some(thread), _grant: grant })
    }

    pub(super) fn submit(&self, encoder: Box<Encoder>, pcm: Vec<f32>) -> Result<()> {
        self.tx.as_ref().ok_or_else(|| enc("AAC worker closed"))?.send(Work { encoder, pcm }).map_err(|_| enc("AAC worker stopped before submission"))
    }

    pub(super) fn receive(&self) -> Result<Done> {
        let done = self.rx.recv().map_err(|_| enc("AAC worker stopped before returning packets"))?;
        log::debug!(target: "effectcraft_export::aac_worker", "Received {} AAC packets in {:?}", done.packets.len(), done.elapsed);
        Ok(done)
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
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
    fn aac_handoff_keeps_history_across_partial_packets_and_stop() {
        let make = || Box::new(Encoder::new(EncoderConfig::cbr(48_000, 1, 96_000)).unwrap());
        let worker = Worker::start(1).expect("one AAC worker");
        let (mut serial, mut parallel) = (make(), make());
        let mut i = 0;
        for count in [7, 1017, 1601, 1602, 2049, 1] {
            let pcm: Vec<_> = (i..i + count).map(|k| ((k % 173) as f32 - 86.0) / 128.0).collect();
            i += count;
            worker.submit(parallel, pcm.clone()).unwrap();
            let expected = encode_aac(&mut serial, &pcm, 1);
            let Done { encoder, packets, .. } = worker.receive().unwrap();
            assert_eq!(packets, expected);
            parallel = encoder;
        }
        assert_eq!(parallel.flush(), serial.flush());
        // Cancellation can leave the only result unread. Joining must not
        // require the mux owner to visit another video boundary.
        worker.submit(make(), vec![0.0; 2048]).unwrap();
        drop(worker);
    }
}
