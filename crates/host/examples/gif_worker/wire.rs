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
    pub changed: bool,
}

impl PreviewEvidence {
    pub fn observe(&mut self, state: u8, done: u64, pixels: Vec<u8>) {
        if self.changed || state != RUNNING || done == 0 || done >= TOTAL {
            return;
        }
        if let Some((frame, first)) = &self.baseline {
            self.changed = done > *frame && first != &pixels;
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
                assert!(!evidence.changed);
            }
        }
    }

    #[test]
    fn requires_both_running_progress_and_distinct_pixels() {
        let mut evidence = PreviewEvidence::default();
        evidence.observe(RUNNING, 1, vec![0]);
        evidence.observe(RUNNING, 1, vec![1]);
        evidence.observe(RUNNING, 2, vec![0]);
        assert!(!evidence.changed);
        evidence.observe(RUNNING, 3, vec![1]);
        assert!(evidence.changed);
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
    let mut resumed_frame = false;
    for seq in 0u64.. {
        send(&mut output, seq, command, 0)?;
        let (state, count) = receive(&mut input, seq, false, done)?;
        if command == STOP || state == STOPPED {
            if command == STOP && state == STOPPED && count == done {
                return Ok(());
            }
            return Err("invalid stop acknowledgement".into());
        }
        if state == CLOSED {
            if !resumed_frame || stop {
                return Err("missing resumed foreground frame".into());
            }
            return Ok(());
        }
        if state == PARKED {
            if !requested || parked_at.is_some_and(|at| at != count) || resumed_frame {
                return Err("invalid pause or progress while parked".into());
            }
            parked_at = Some(count);
        } else if parked_at.is_some() && !resumed {
            return Err("worker left pause without resume".into());
        }
        done = count;
        command = POLL;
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
                        command = if stop { STOP } else { RESUME };
                        resumed = true;
                    } else {
                        parked_pixels = Some(pixels);
                    }
                } else if issued_state == state && state == RUNNING {
                    if resumed {
                        resumed_frame = true;
                    }
                    evidence.observe(state, issued_done, pixels);
                    if !requested && evidence.changed {
                        requested = true;
                        command = PAUSE;
                    }
                }
            }
        }
        if pending.is_none() && command == POLL && !(resumed && state == PARKED) {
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

    fn trial(stop: bool, drift: bool, frozen: bool) -> Result<(), Box<dyn std::error::Error>> {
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
                            assert!(parked && polls >= 2 && !drift && !frozen);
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
                    if resumed && polls > 8 {
                        send(&mut worker, seq, CLOSED, TOTAL).unwrap();
                        return;
                    }
                    if !parked || drift {
                        done += 1;
                    }
                    if send(&mut worker, seq, if parked { PARKED } else { RUNNING }, done).is_err() {
                        return;
                    }
                }
            });
            let (requests, replies) = preview_lane(scope, move || Ok(move |index: u64| Ok(vec![if frozen { index.min(1) as u8 } else { index as u8 }])));
            let result = drive(&parent, &parent, stop, requests, replies);
            drop(parent);
            result
        })
    }

    #[test]
    fn credit_returns_during_pause_for_resume_and_stop() {
        for stop in [true, false] {
            trial(stop, false, false).unwrap();
        }
    }

    #[test]
    fn refuse_export_drift_or_frozen_preview_during_pause() {
        assert!(trial(false, true, false).unwrap_err().to_string().contains("progress while parked"));
        assert!(trial(true, false, true).unwrap_err().to_string().contains("unchanged parked"));
    }
}
