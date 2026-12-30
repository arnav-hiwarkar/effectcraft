//! A fresh pair of pipes identifies one run, one item and one output.
//! One request outstanding, no buffering proportional to the number of frames.
use std::io::{self, Read, Write};

pub const HELLO: &[u8; 8] = b"ECGIF001";
pub const TOTAL: u64 = 120;
pub const POLL: u8 = 1;
pub const PAUSE: u8 = 2;
pub const RESUME: u8 = 3;
pub const STOP: u8 = 4;
pub const RUNNING: u8 = 5;
pub const PARKED: u8 = 6;
pub const CLOSED: u8 = 7;
pub const STOPPED: u8 = 8;

pub fn send(mut dst: impl Write, seq: u64, kind: u8, done: u64) -> io::Result<()> {
    dst.write_all(&seq.to_le_bytes())?;
    dst.write_all(&[kind])?;
    dst.write_all(&done.to_le_bytes())?;
    dst.flush()
}

pub fn receive(mut src: impl Read, seq: u64, request: bool, minimum: u64) -> io::Result<(u8, u64)> {
    let mut number = [0; 8];
    let mut kind = [0];
    let mut progress = [0; 8];
    src.read_exact(&mut number)?;
    src.read_exact(&mut kind)?;
    src.read_exact(&mut progress)?;
    let done = u64::from_le_bytes(progress);
    let valid = if request {
        matches!(kind[0], POLL | PAUSE | RESUME | STOP) && done == 0
    } else {
        matches!(kind[0], RUNNING | PARKED | CLOSED | STOPPED) && (minimum..=TOTAL).contains(&done) && (kind[0] != CLOSED || done == TOTAL)
    };
    if !valid || number != seq.to_le_bytes() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid GIF worker record"));
    }
    Ok((kind[0], done))
}

#[derive(Default)]
pub struct PreviewEvidence {
    baseline: Option<(u64, Vec<u8>)>,
    candidate: Option<u64>,
    pub credit: Option<(u64, u64, u64)>,
}

impl PreviewEvidence {
    // The second preview may finish after export closes. Only the next
    // reply can confirm the worker was still running after that render.
    pub fn reply(&mut self, state: u8, done: u64) {
        if self.credit.is_some() {
            return;
        }
        if state != RUNNING || done == 0 || done >= TOTAL {
            *self = Self::default();
            return;
        }
        if let (Some(second), Some((first, _))) = (self.candidate.take(), &self.baseline) {
            if done >= second {
                self.credit = Some((*first, second, done));
            }
        }
    }

    pub fn observe(&mut self, state: u8, done: u64, pixels: Vec<u8>) {
        if self.credit.is_some() || state != RUNNING || done == 0 || done >= TOTAL {
            return;
        }
        if let Some((frame, first)) = &self.baseline {
            self.candidate = (done > *frame && first != &pixels).then_some(done);
        } else {
            self.baseline = Some((done, pixels));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parked_changes_never_qualify_for_stop_or_completion() {
        for terminal in [(STOPPED, 2), (CLOSED, TOTAL)] {
            let mut evidence = PreviewEvidence::default();
            for (pixel, (state, frame)) in [(RUNNING, 1), (PARKED, 2), (PARKED, 2), terminal].into_iter().enumerate() {
                evidence.observe(state, frame, vec![pixel as u8]);
                assert!(evidence.credit.is_none());
            }
        }
    }

    #[test]
    fn requires_both_running_progress_and_distinct_pixels() {
        let mut evidence = PreviewEvidence::default();
        evidence.observe(RUNNING, 1, vec![0]);
        evidence.observe(RUNNING, 1, vec![1]);
        evidence.observe(RUNNING, 2, vec![0]);
        assert!(evidence.credit.is_none());
        evidence.observe(RUNNING, 3, vec![1]);
        assert!(evidence.credit.is_none());
        evidence.reply(RUNNING, 3);
        assert_eq!(evidence.credit, Some((1, 3, 3)));
    }

    #[test]
    fn terminal_or_paused_reply_cannot_confirm_a_preview() {
        for (state, count) in [(PARKED, 2), (CLOSED, TOTAL), (RUNNING, TOTAL), (STOPPED, 2)] {
            let mut evidence = PreviewEvidence::default();
            for n in 1..=2 {
                evidence.reply(RUNNING, n);
                evidence.observe(RUNNING, n, vec![n as u8]);
            }
            evidence.reply(state, count);
            evidence.reply(RUNNING, 3);
            assert!(evidence.credit.is_none());
        }
    }

    #[test]
    fn reject_stale_truncated_or_impossible_progress() -> io::Result<()> {
        for (kind, done, valid) in
            [(RUNNING, 1, false), (PARKED, 3, true), (CLOSED, 4, false), (CLOSED, TOTAL, true), (RUNNING, TOTAL + 1, false), (255, 3, false)]
        {
            let mut bytes = Vec::new();
            send(&mut bytes, 9, kind, done)?;
            assert_eq!(receive(&bytes[..], 9, false, 2).is_ok(), valid);
            assert!(receive(&bytes[..], 10, false, 2).is_err());
            assert!(receive(&bytes[..], 9, true, 0).is_err());
            for end in 0..bytes.len() {
                assert!(receive(&bytes[..end], 9, false, 0).is_err());
            }
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct CancelGate {
    parked: Option<u64>,
}

impl CancelGate {
    pub fn next(&mut self, state: u8, done: u64, credited: bool) -> Result<u8, &'static str> {
        if !credited || !(1..TOTAL).contains(&done) {
            return Err("missing foreground credit or incomplete frame range");
        }
        match (self.parked, state) {
            (None, RUNNING) => Ok(POLL),
            (None, PARKED) => {
                self.parked = Some(done);
                Ok(POLL)
            }
            (Some(at), PARKED) if at == done => Ok(STOP),
            _ => Err("lost stable pause before cancellation"),
        }
    }
}

#[test]
fn cancellation_requires_credit_and_consecutive_incomplete_parked_replies() {
    for invalid in [(RUNNING, 4), (PARKED, 5), (PARKED, TOTAL), (CLOSED, TOTAL), (STOPPED, 4)] {
        let mut gate = CancelGate::default();
        assert_eq!(gate.next(RUNNING, 3, true), Ok(POLL));
        assert_eq!(gate.next(PARKED, 4, true), Ok(POLL));
        assert!(gate.next(invalid.0, invalid.1, true).is_err());
    }
    let mut gate = CancelGate::default();
    assert!(gate.next(PARKED, 4, false).is_err());
    assert!(gate.next(PARKED, TOTAL, true).is_err());
    assert_eq!(gate.next(PARKED, 4, true), Ok(POLL));
    assert_eq!(gate.next(PARKED, 4, true), Ok(STOP));
}
