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

use std::{sync::mpsc, thread, time::Duration};
type Pixels = Result<Vec<u8>, String>;
type Lane = (mpsc::SyncSender<u64>, mpsc::Receiver<Pixels>);

pub fn preview_lane<'a, F>(scope: &'a thread::Scope<'a, '_>, init: impl FnOnce() -> Result<F, String> + Send + 'a) -> Lane
where
    F: FnMut(u64) -> Pixels,
{
    let (requests, jobs) = mpsc::sync_channel(1);
    let (results, replies) = mpsc::sync_channel(1);
    scope.spawn(move || {
        let mut render = match init() {
            Ok(render) => render,
            Err(error) => {
                let _ = results.send(Err(error));
                return;
            }
        };
        for index in jobs {
            if results.send(render(index)).is_err() {
                break;
            }
        }
    });
    (requests, replies)
}

// The supervisor owns the sole preview credit until it consumes the result.
// A pending running frame cannot satisfy a parked or resumed request.
pub fn drive(
    mut input: impl Read,
    mut output: impl Write,
    stop: bool,
    requests: mpsc::SyncSender<u64>,
    replies: mpsc::Receiver<Pixels>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut command = POLL;
    let mut done = 0;
    let mut requested = false;
    let mut resumed = false;
    let mut parked_at = None;
    let mut parked_pixels = None;
    let mut evidence = PreviewEvidence::default();
    let mut pending = None;
    let mut completed = 0;
    let mut running_again = false;
    let mut cancel_gate = CancelGate::default();
    for seq in 0u64.. {
        send(&mut output, seq, command, 0)?;
        let (state, count) = receive(&mut input, seq, false, done)?;
        evidence.reply(state, count);
        let mut next = POLL;
        if !requested && let Some((first, second, confirmed)) = evidence.credit {
            eprintln!("foreground RGBA changed at worker counts {first} and {second}, confirmed running at {confirmed}");
            requested = true;
            next = PAUSE;
        }
        if command == STOP || state == STOPPED {
            if command == STOP && state == STOPPED && count == done {
                eprintln!("stop acknowledged at {count}/{TOTAL}");
                return Ok(());
            }
            return Err("invalid stop acknowledgement".into());
        }
        if state == CLOSED {
            if !running_again || evidence.credit.is_none() || stop {
                return Err("missing resumed foreground frame".into());
            }
            eprintln!("resumed foreground confirmed at {:?}, closed at {count}/{TOTAL}", evidence.credit);
            return Ok(());
        }
        if state == PARKED {
            if !requested || count >= TOTAL || parked_at.is_some_and(|at| at != count) || running_again {
                return Err("invalid pause or progress while parked".into());
            }
            parked_at = Some(count);
        } else if parked_at.is_some() && !resumed {
            return Err("worker left pause without resume".into());
        }
        if resumed && state == RUNNING {
            running_again = true;
        }
        // Stop additionally requires consecutive parked replies with foreground credit.
        let can_stop = stop && requested && cancel_gate.next(state, count, evidence.credit.is_some())? == STOP;
        done = count;
        command = next;
        if let Some((issued_state, issued_done)) = pending {
            // Wait directly on credit return during pause, even with no export progress.
            let reply = if state == PARKED {
                Some(replies.recv()?)
            } else {
                match replies.try_recv() {
                    Ok(result) => Some(result),
                    Err(mpsc::TryRecvError::Empty) => None,
                    Err(err) => return Err(err.into()),
                }
            };
            if let Some(result) = reply {
                let pixels = result?;
                if pixels.is_empty() {
                    return Err("empty preview".into());
                }
                pending = None;
                completed += 1;
                eprintln!("GIF {count}/{TOTAL} issued={issued_done} state={issued_state} preview={completed}");
                if issued_state == state && state == PARKED && !resumed {
                    if let Some(first) = &parked_pixels {
                        if first == &pixels {
                            return Err("unchanged parked preview".into());
                        }
                        if stop && !can_stop {
                            return Err("stop without stable pause".into());
                        }
                        command = if stop { STOP } else { RESUME };
                        if !stop {
                            // Require the same post-render running confirmation after resume.
                            evidence = PreviewEvidence::default();
                            resumed = true;
                        }
                    } else {
                        parked_pixels = Some(pixels);
                    }
                } else if issued_state == state && state == RUNNING {
                    evidence.observe(state, issued_done, pixels);
                }
            }
        }
        if pending.is_none() && evidence.candidate.is_none() && command == POLL && !(resumed && state == PARKED) {
            requests.send(completed)?;
            pending = Some((state, done));
        }
        thread::sleep(Duration::from_millis(2));
    }
    Err("sequence exhausted".into())
}

#[cfg(all(test, unix))]
mod integration {
    use super::*;
    use std::os::unix::net::UnixStream;

    #[derive(Clone, Copy, PartialEq)]
    enum Fault {
        None,
        Drift,
        Frozen,
        Interrupted,
        EarlyClose,
    }

    fn trial(stop: bool, fault: Fault) -> Result<(), Box<dyn std::error::Error>> {
        let (parent, mut worker) = UnixStream::pair()?;
        parent.set_read_timeout(Some(Duration::from_secs(2)))?;
        worker.set_read_timeout(Some(Duration::from_secs(2)))?;
        thread::scope(|scope| {
            scope.spawn(move || {
                let mut parked = false;
                let mut resumed = false;
                let mut done = 0;
                let mut polls = 0;
                for seq in 0..100 {
                    let Ok((command, _)) = receive(&mut worker, seq, true, 0) else { return };
                    match command {
                        PAUSE => {
                            assert!(!parked && !resumed);
                            parked = true;
                        }
                        RESUME | STOP => {
                            assert!(parked && polls >= 2 && matches!(fault, Fault::None | Fault::EarlyClose));
                            assert_eq!(command == STOP, stop);
                            if stop {
                                send(&mut worker, seq, STOPPED, done).unwrap();
                                return;
                            }
                            resumed = true;
                            parked = false;
                            polls = 0;
                        }
                        _ => {}
                    }
                    if parked || resumed {
                        polls += 1;
                    }
                    if resumed && (polls > 20 || (fault == Fault::EarlyClose && polls > 1)) {
                        send(&mut worker, seq, CLOSED, TOTAL).unwrap();
                        return;
                    }
                    if parked && polls == 2 && fault == Fault::Interrupted {
                        parked = false;
                    }
                    if !parked || fault == Fault::Drift {
                        done += 1;
                    }
                    if send(&mut worker, seq, if parked { PARKED } else { RUNNING }, done).is_err() {
                        return;
                    }
                }
            });
            let (requests, replies) =
                preview_lane(scope, move || Ok(move |index: u64| Ok(vec![if fault == Fault::Frozen { index.min(1) as u8 } else { index as u8 }])));
            let result = drive(&parent, &parent, stop, requests, replies);
            drop(parent);
            result
        })
    }

    #[test]
    fn credit_returns_during_pause_for_resume_and_stop() {
        for stop in [true, false] {
            trial(stop, Fault::None).unwrap();
        }
    }

    #[test]
    fn require_continuous_pause_and_confirmed_resume() {
        assert!(trial(true, Fault::Interrupted).unwrap_err().to_string().contains("left pause"));
        assert!(trial(false, Fault::EarlyClose).unwrap_err().to_string().contains("missing resumed"));
    }

    #[test]
    fn refuse_export_drift_or_frozen_preview_during_pause() {
        assert!(trial(false, Fault::Drift).unwrap_err().to_string().contains("progress while parked"));
        assert!(trial(true, Fault::Frozen).unwrap_err().to_string().contains("unchanged parked"));
    }
}
