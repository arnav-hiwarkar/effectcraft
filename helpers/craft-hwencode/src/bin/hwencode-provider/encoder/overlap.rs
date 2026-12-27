//! Allow the next independent picture to be read while the writer owns
//! the previous one. The existing writer and packet credit limits stand.
use super::super::{Input, Open, Picture, Region};
use super::{Encoder, Install, Modes, Output, Receiver, Result, Value, invalid, io, json, mpsc, receive};
use std::fs::File;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Overlap {
    len: usize,
    pending: Option<Instant>,
    spare: Vec<u8>,
    ready: u64,
    ahead: u64,
    dependent: u64,
    fallback: u64,
    wait: Duration,
}

type Acks = Receiver<Output<Vec<u8>>>;

fn allocation(ack: Output<Vec<u8>>) -> Result<Vec<u8>> {
    ack?.ok_or_else(|| invalid("picture pipe closed early"))
}

impl Overlap {
    pub(super) fn trial(install: &Install, plan: &Open) -> Option<Self> {
        (matches!(install.api, "amf" | "qsv")
            && matches!(install.modes, Modes::Tuned { .. })
            // Closing a delayed writer returns the last allocation to
            // the spare. A held suffix needs it in Picture for comparison.
            && install.tail.is_none()
            && std::env::var_os("EFFECTCRAFT_AMF_QSV_OVERLAP").is_some_and(|v| v == "1"))
        .then(|| Self { len: plan.picture_len() as usize, ..Self::default() })
    }

    fn wait_for(&mut self, written: &Acks, by: Instant) -> Result<Vec<u8>> {
        let start = Instant::now();
        let bytes = allocation(receive(written, by))?;
        self.wait = self.wait.saturating_add(start.elapsed());
        Ok(bytes)
    }

    // A pending deadline after prepare means the fresh read must finish
    // before we collect the old allocation. Never give a patch the spare.
    fn prepare(&mut self, written: &Acks, bytes: &mut Vec<u8>, input: &Input<'_>) -> Result<()> {
        let Some(by) = self.pending else { return Ok(()) };
        match written.try_recv() {
            Ok(ack) => {
                *bytes = allocation(ack)?;
                self.ready += 1;
            }
            Err(mpsc::TryRecvError::Disconnected) => return Err(io::Error::new(io::ErrorKind::BrokenPipe, "picture writer stopped")),
            Err(mpsc::TryRecvError::Empty) => {
                if matches!(input, Input::Planar(_) | Input::Surface(_)) {
                    if self.len <= 32 << 20 && (self.spare.len() == self.len || self.spare.try_reserve_exact(self.len).is_ok()) {
                        self.spare.resize(self.len, 0);
                        *bytes = std::mem::take(&mut self.spare);
                        self.ahead += 1;
                        return Ok(());
                    }
                    self.fallback += 1;
                } else {
                    self.dependent += 1;
                }
                *bytes = self.wait_for(written, by)?;
            }
        }
        self.pending = None;
        Ok(())
    }

    pub(super) fn join(&mut self, written: &Acks) -> Result<()> {
        if let Some(by) = self.pending.take() {
            self.spare = self.wait_for(written, by)?;
        }
        Ok(())
    }
}

impl Encoder {
    pub(in super::super) fn upload(&mut self, picture: &mut Picture, file: &File, plan: &Open, slot: usize, input: Input<'_>, by: Instant) -> Result<Region> {
        if let Some(queue) = &mut self.overlap {
            queue.prepare(&self.written, &mut picture.bytes, &input)?;
        }
        let out = picture.read(file, plan, slot, input)?;
        if let Some(queue) = &mut self.overlap {
            queue.join(&self.written)?;
        }
        self.submit(std::mem::take(&mut picture.bytes))?;
        if let Some(queue) = &mut self.overlap {
            queue.pending = Some(by);
        } else {
            picture.bytes = allocation(receive(&self.written, by))?;
        }
        Ok(out)
    }

    pub(in super::super) fn overlap_receipt(&self) -> Option<Value> {
        self.overlap.as_ref().map(|q| {
            json!({
                "ready":q.ready, "ahead":q.ahead, "dependent":q.dependent, "fallback":q.fallback,
                "wait_ns":u64::try_from(q.wait.as_nanos()).unwrap_or(u64::MAX)
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::Surface;

    #[test]
    fn delayed_write_recycles_only_after_the_independent_read() -> Result<()> {
        let (tx, rx) = mpsc::sync_channel(1);
        let mut q = Overlap { len: 6, pending: Some(Instant::now()), ..Overlap::default() };
        let mut picture = Vec::new();
        let prior = vec![1, 2, 3, 4, 5, 6];
        let fresh = [4, 3, 2, 1, 6, 5];
        q.prepare(&rx, &mut picture, &Input::Surface(Surface::Nv12))?;
        picture.copy_from_slice(&fresh);
        tx.send(Ok(Some(prior.clone()))).unwrap();
        q.join(&rx)?;
        assert_eq!(picture, fresh);
        assert_eq!(q.spare, prior);

        // A ready write must return the new picture, even with a stale
        // spare and a deadline that elapsed while the caller was idle.
        q.pending = Some(Instant::now());
        tx.send(Ok(Some(std::mem::take(&mut picture)))).unwrap();
        q.prepare(&rx, &mut picture, &Input::Patch { previous: 1, frame: 2, spans: &[[2, 4]] })?;
        picture[2..4].copy_from_slice(&[9, 8]);
        assert_eq!(picture, [4, 3, 9, 8, 6, 5]);
        Ok(())
    }

    #[test]
    fn dependencies_cannot_read_ahead_and_failed_last_write_prevents_eof() {
        for input in [Input::Repeat { previous: 0, frame: 1 }, Input::Patch { previous: 0, frame: 1, spans: &[[0, 2]] }] {
            let (_tx, rx) = mpsc::sync_channel(1);
            let mut q = Overlap { len: 6, spare: vec![1; 6], pending: Some(Instant::now()), ..Overlap::default() };
            let mut picture = Vec::new();
            let error = q.prepare(&rx, &mut picture, &input).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::TimedOut);
            assert!(picture.is_empty());
        }
        let (tx, rx) = mpsc::sync_channel(1);
        let mut q = Overlap { pending: Some(Instant::now()), ..Overlap::default() };
        tx.send(Err(io::ErrorKind::BrokenPipe.into())).unwrap();
        assert_eq!(q.join(&rx).unwrap_err().kind(), io::ErrorKind::BrokenPipe);
    }
}
