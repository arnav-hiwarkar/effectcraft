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
struct PauseGate {
    parked: Option<u64>,
}

impl PauseGate {
    fn stable(&mut self, state: u8, done: u64, credited: bool) -> Result<bool, &'static str> {
        if !credited || !(1..TOTAL).contains(&done) {
            return Err("missing foreground credit or incomplete frame range");
        }
        match (self.parked, state) {
            (None, RUNNING) => Ok(false),
            (None, PARKED) => {
                self.parked = Some(done);
                Ok(false)
            }
            (Some(at), PARKED) if at == done => Ok(true),
            _ => Err("lost stable pause"),
        }
    }
}

#[test]
fn pause_requires_credit_and_consecutive_incomplete_parked_replies() {
    for invalid in [(RUNNING, 4), (PARKED, 5), (PARKED, TOTAL), (CLOSED, TOTAL), (STOPPED, 4)] {
        let mut gate = PauseGate::default();
        assert_eq!(gate.stable(RUNNING, 3, true), Ok(false));
        assert_eq!(gate.stable(PARKED, 4, true), Ok(false));
        assert!(gate.stable(invalid.0, invalid.1, true).is_err());
    }
    let mut gate = PauseGate::default();
    assert!(gate.stable(PARKED, 4, false).is_err());
    assert!(gate.stable(PARKED, TOTAL, true).is_err());
    assert_eq!(gate.stable(PARKED, 4, true), Ok(false));
    assert_eq!(gate.stable(PARKED, 4, true), Ok(true));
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

// Count accepted preview samples within each phase, not distinct pixels or UI
// presentations. A request still outstanding at exit or crossing into pause is
// declined. PreviewEvidence separately decides whether progress is proven.
#[derive(Default)]
pub struct Progress {
    done: u64,
    issued: u64,
    running: u64,
    parked: u64,
    resumed: u64,
    last_position: u64,
    covered_positions: u64,
}

impl Progress {
    // Both replies must bracket the preview inside an incomplete export.
    // receive enforces monotone counts, so a high-water mark deduplicates
    // repeated polls even when resume starts at the last running position.
    fn record_running(&mut self, resumed: bool, issued_at: u64, returned_at: u64) {
        if resumed {
            self.resumed += 1;
        } else {
            self.running += 1;
        }
        if issued_at > self.last_position && returned_at < TOTAL {
            self.last_position = issued_at;
            self.covered_positions += 1;
        }
    }

    fn reached_positions(&self) -> u64 {
        self.done.min(TOTAL - 1)
    }

    fn declined(&self) -> u64 {
        self.issued - self.running - self.parked - self.resumed
    }

    pub fn report(&self, failed: bool) {
        eprintln!(
            "gif_worker_progress issued={} running={} parked={} resumed={} declined={} drive_failed={} covered_positions={} possible_positions={} reached_positions={}",
            self.issued,
            self.running,
            self.parked,
            self.resumed,
            self.declined(),
            u8::from(failed),
            self.covered_positions,
            TOTAL - 1,
            self.reached_positions()
        );
    }
}

// The worker exits after its one terminal reply. The process guard bounds
// this EOF check even if the worker hangs instead of closing stdout.
fn require_eof(mut input: impl Read) -> io::Result<()> {
    if input.read(&mut [0])? != 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "trailing GIF worker data"));
    }
    Ok(())
}

pub fn worker_io(err: io::Error, done: u64) -> io::Error {
    match err.kind() {
        io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset => {
            io::Error::new(err.kind(), format!("GIF worker disconnected without a terminal report at {done}/{TOTAL}: {err}"))
        }
        _ => err,
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Running,
    Pausing,
    Resuming,
    Resumed,
}

#[derive(Debug, PartialEq)]
pub enum Terminal {
    Stopped,
    Closed,
}

// The supervisor owns the sole preview credit until it consumes the result.
// A pending running frame cannot satisfy a parked or resumed request.
pub fn drive(
    mut input: impl Read,
    mut output: impl Write,
    stop: bool,
    requests: mpsc::SyncSender<u64>,
    replies: mpsc::Receiver<Pixels>,
    progress: &mut Progress,
) -> Result<Terminal, Box<dyn std::error::Error>> {
    let mut command = POLL;
    let mut phase = Phase::Running;
    let mut parked_pixels = None;
    let mut evidence = PreviewEvidence::default();
    let mut pending = None;
    let mut pause_gate = PauseGate::default();
    for seq in 0u64.. {
        // A reply brackets a preview only if we had its pixels
        // before sending this poll. The worker can finish while we read.
        let ready = if pending.is_some() {
            match replies.try_recv() {
                Ok(result) => Some(result?),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(err) => return Err(err.into()),
            }
        } else {
            None
        };
        let (state, count) =
            send(&mut output, seq, command, 0).and_then(|()| receive(&mut input, seq, false, progress.done)).map_err(|err| worker_io(err, progress.done))?;
        if phase == Phase::Resuming && state == RUNNING {
            // Require fresh post-render running confirmation after resume.
            evidence = PreviewEvidence::default();
            phase = Phase::Resumed;
        }
        evidence.reply(state, count);
        let mut next = POLL;
        if phase == Phase::Running
            && let Some((first, second, confirmed)) = evidence.credit
        {
            eprintln!("foreground RGBA changed at worker counts {first} and {second}, confirmed running at {confirmed}");
            phase = Phase::Pausing;
            next = PAUSE;
        }
        if command == STOP || state == STOPPED {
            if command == STOP && state == STOPPED && count == progress.done {
                require_eof(input)?;
                eprintln!("stop acknowledged at {count}/{TOTAL}");
                return Ok(Terminal::Stopped);
            }
            return Err("invalid stop acknowledgement".into());
        }
        if state == CLOSED {
            // A parked worker cannot finish until we send RESUME. Preserve
            // the last accepted count just as for a drifting stop reply.
            if pause_gate.parked.is_some() && phase == Phase::Pausing {
                return Err("lost stable pause".into());
            }
            progress.done = count;
            if phase != Phase::Resumed || evidence.credit.is_none() || stop {
                return Err("missing resumed foreground frame".into());
            }
            require_eof(input)?;
            // Close the request queue so the lane exits after its one pending
            // render. Late pixels earn no credit, but verification still gates publication.
            drop(requests);
            if pending.is_some() {
                let pixels = match ready {
                    Some(pixels) => pixels,
                    None => replies.recv().map_err(|_| "missing final preview report")??,
                };
                if pixels.is_empty() {
                    return Err("empty preview".into());
                }
            }
            if replies.recv().is_ok() {
                return Err("unexpected extra preview report".into());
            }
            eprintln!("resumed foreground confirmed at {:?}, closed at {count}/{TOTAL}", evidence.credit);
            return Ok(Terminal::Closed);
        }
        if state == PARKED && matches!(phase, Phase::Running | Phase::Resumed) {
            return Err("unexpected pause".into());
        }
        // Only consecutive parked replies can bracket a parked render.
        // Keep checking delayed PARKED replies until RUNNING confirms resume.
        let stable = matches!(phase, Phase::Pausing | Phase::Resuming) && pause_gate.stable(state, count, evidence.credit.is_some())?;
        progress.done = count;
        command = next;
        if let Some((issued_state, issued_done)) = pending {
            // Only drain a crossing request on entry to pause. A parked
            // preview needs a fresh PARKED poll after its pixels arrive.
            let reply = match ready {
                None if state == PARKED && issued_state == RUNNING => Some(replies.recv()??),
                other => other,
            };
            if let Some(pixels) = reply {
                if pixels.is_empty() {
                    return Err("empty preview".into());
                }
                pending = None;
                let completed = progress.issued;
                eprintln!("GIF {count}/{TOTAL} issued={issued_done} state={issued_state} preview={completed}");
                if stable {
                    if let Some(first) = &parked_pixels {
                        if first == &pixels {
                            return Err("unchanged parked preview".into());
                        }
                        command = if stop { STOP } else { RESUME };
                        if !stop {
                            phase = Phase::Resuming;
                        }
                    } else {
                        parked_pixels = Some(pixels);
                    }
                    progress.parked += 1;
                } else if issued_state == state && state == RUNNING {
                    progress.record_running(phase == Phase::Resumed, issued_done, count);
                    evidence.observe(state, issued_done, pixels);
                }
            }
        }
        if pending.is_none() && evidence.candidate.is_none() && command == POLL && phase != Phase::Resuming {
            requests.send(progress.issued)?;
            progress.issued += 1;
            pending = Some((state, count));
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
        Trailing,
    }

    fn trial(stop: bool, fault: Fault) -> Result<Terminal, Box<dyn std::error::Error>> {
        let (parent, mut worker) = UnixStream::pair()?;
        parent.set_read_timeout(Some(Duration::from_secs(2)))?;
        worker.set_read_timeout(Some(Duration::from_secs(2)))?;
        thread::scope(|scope| {
            scope.spawn(move || {
                let finish = |worker: &mut UnixStream, seq, state, count| {
                    let mut bytes = Vec::new();
                    send(&mut bytes, seq, state, count).unwrap();
                    if fault == Fault::Trailing {
                        if state == STOPPED {
                            send(&mut bytes, seq + 1, CLOSED, TOTAL).unwrap();
                        } else {
                            bytes.push(0); // Even a partial next record violates finality.
                        }
                    }
                    worker.write_all(&bytes).unwrap();
                };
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
                            assert!(parked && polls >= 2 && matches!(fault, Fault::None | Fault::EarlyClose | Fault::Trailing));
                            assert_eq!(command == STOP, stop);
                            if stop {
                                finish(&mut worker, seq, STOPPED, done);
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
                        finish(&mut worker, seq, CLOSED, TOTAL);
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
            let mut progress = Progress::default();
            let result = drive(&parent, &parent, stop, requests, replies, &mut progress);
            progress.report(result.is_err());
            if fault == Fault::Frozen {
                assert_eq!(progress.parked, 1);
                assert_eq!(progress.declined(), 1);
            }
            if result.is_ok() {
                assert_eq!(progress.declined(), u64::from(!stop));
                assert!(progress.running >= 2 && progress.parked >= 2);
                // The simulated worker advances on every unparked poll.
                assert_eq!(progress.covered_positions, progress.running + progress.resumed);
                if stop {
                    assert_eq!(progress.resumed, 0);
                } else {
                    assert!(progress.resumed >= 2);
                    assert_eq!(progress.reached_positions(), TOTAL - 1);
                }
            }
            drop(parent);
            result
        })
    }

    #[test]
    fn parked_receipt_survives_stop_drift_or_close_during_preview() -> io::Result<()> {
        let parked = 12;
        for (stop, terminal) in [(true, (STOPPED, parked)), (true, (STOPPED, parked + 1)), (true, (CLOSED, TOTAL)), (false, (CLOSED, TOTAL))] {
            let mut input = Vec::new();
            let mut states = vec![(RUNNING, 1), (RUNNING, 2), (RUNNING, 3), (RUNNING, 4), (PARKED, parked), (PARKED, parked)];
            // Only a second parked preview permits the supervisor to send STOP.
            if terminal.0 == STOPPED {
                states.push((PARKED, parked));
            }
            states.push(terminal);
            for (seq, (state, count)) in states.into_iter().enumerate() {
                send(&mut input, seq as u64, state, count)?;
            }
            let (requests, _jobs) = mpsc::sync_channel(4);
            let (results, replies) = mpsc::sync_channel(4);
            for pixel in 0..4 {
                results.send(Ok(vec![pixel])).unwrap();
            }
            let mut progress = Progress::default();
            let result = drive(&input[..], io::sink(), stop, requests, replies, &mut progress);
            if terminal.0 == CLOSED {
                assert!(result.unwrap_err().to_string().contains("lost stable pause"));
                assert_eq!(progress.parked, 1);
                assert_eq!(progress.declined(), 1);
            } else if terminal.1 == parked {
                result.unwrap();
            } else {
                assert!(result.unwrap_err().to_string().contains("invalid stop acknowledgement"));
            }
            assert_eq!(progress.reached_positions(), parked);
            assert_eq!(progress.covered_positions, 2);
        }
        Ok(())
    }

    #[test]
    fn final_preview_is_checked_but_never_credited_after_close() -> io::Result<()> {
        // Release the last result only at EOF, after every pre-poll check.
        struct FinalPreview(mpsc::SyncSender<Pixels>, Option<Pixels>);
        impl Read for FinalPreview {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                if let Some(result) = self.1.take() {
                    let _ = self.0.send(result);
                }
                Ok(0)
            }
        }

        for last in [Some(Ok(vec![6])), Some(Err("wrong final preview".into())), None] {
            let mut input = Vec::new();
            let states = [
                (RUNNING, 1),
                (RUNNING, 2),
                (RUNNING, 3),
                (RUNNING, 4),
                (PARKED, 5),
                (PARKED, 5),
                (PARKED, 5),
                (RUNNING, 6),
                (RUNNING, 7),
                (RUNNING, 8),
                (RUNNING, 9),
                (CLOSED, TOTAL),
            ];
            for (seq, (state, count)) in states.into_iter().enumerate() {
                send(&mut input, seq as u64, state, count)?;
            }
            let (requests, jobs) = mpsc::sync_channel(7);
            let (results, replies) = mpsc::sync_channel(6);
            for pixel in 0..6 {
                results.send(Ok(vec![pixel])).unwrap();
            }
            let expected = last.clone();
            let stream = input.as_slice().chain(FinalPreview(results, last));
            let mut progress = Progress::default();
            let result = drive(stream, io::sink(), false, requests, replies, &mut progress);
            assert_eq!(jobs.into_iter().count(), 7);
            assert_eq!(progress.declined(), 1);
            assert_eq!(progress.resumed, 2);
            match expected {
                Some(Ok(_)) => assert_eq!(result.unwrap(), Terminal::Closed),
                Some(Err(error)) => assert_eq!(result.unwrap_err().to_string(), error),
                None => assert_eq!(result.unwrap_err().to_string(), "missing final preview report"),
            }
        }
        Ok(())
    }

    #[test]
    fn repeated_polls_and_export_boundaries_do_not_inflate_coverage() -> io::Result<()> {
        let mut input = Vec::new();
        // Each poll consumes the previous preview and issues the next one.
        // Only issues at 2 and 7 start after zero and return before completion.
        let counts = [0, 2, 2, 2, 7, 9, TOTAL];
        let (requests, jobs) = mpsc::sync_channel(counts.len());
        let (results, replies) = mpsc::sync_channel(counts.len());
        for (seq, count) in counts.into_iter().enumerate() {
            send(&mut input, seq as u64, RUNNING, count)?;
            // Identical pixels are samples but cannot earn pause credit.
            results.send(Ok(vec![1])).unwrap();
        }
        send(&mut input, counts.len() as u64, CLOSED, TOTAL)?;
        let mut progress = Progress::default();
        let err = drive(&input[..], io::sink(), false, requests, replies, &mut progress).unwrap_err();
        progress.report(true);
        assert!(err.to_string().contains("missing resumed"));
        assert_eq!(jobs.into_iter().count(), counts.len());
        assert_eq!(progress.running, counts.len() as u64 - 1);
        assert_eq!(progress.covered_positions, 2);
        assert_eq!(progress.declined(), 1);
        Ok(())
    }

    struct Replies {
        records: io::Cursor<Vec<u8>>,
        preview: Option<mpsc::SyncSender<Pixels>>,
    }
    impl Read for Replies {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.records.read(buf)?;
            if self.records.position() == self.records.get_ref().len() as u64
                && let Some(sender) = self.preview.take()
            {
                sender.send(Ok(vec![1])).map_err(io::Error::other)?;
            }
            Ok(n)
        }
    }

    #[test]
    fn parked_reply_sent_before_preview_return_cannot_confirm_pause() -> io::Result<()> {
        // Inject either parked preview during a stable read. The first
        // poll after its arrival sees drift, so only earlier credits stand.
        for confirmed in 0..=1 {
            let mut records = Vec::new();
            for seq in 0..4 {
                send(&mut records, seq, RUNNING, seq + 1)?;
            }
            for seq in 4..=5 + confirmed {
                send(&mut records, seq, PARKED, 5)?;
            }
            let mut drift = Vec::new();
            send(&mut drift, 6 + confirmed, PARKED, 6)?;
            let (requests, jobs) = mpsc::sync_channel(5);
            let (results, replies) = mpsc::sync_channel(3);
            for pixel in 0..2 + confirmed {
                results.send(Ok(vec![pixel as u8])).unwrap();
            }
            let input = Replies { records: io::Cursor::new(records), preview: Some(results.clone()) }.chain(&drift[..]);
            let mut progress = Progress::default();
            let err = drive(input, io::sink(), true, requests, replies, &mut progress).unwrap_err();
            assert!(err.to_string().contains("lost stable pause"));
            assert_eq!(progress.parked, confirmed);
            assert_eq!(progress.declined(), 1);
            assert_eq!(jobs.into_iter().count() as u64, 3 + confirmed);
        }
        Ok(())
    }

    #[test]
    fn running_reply_sent_before_preview_return_cannot_prove_coverage() -> io::Result<()> {
        // Both running replies are already on the wire when the preview
        // finishes. The first poll after its return sees only CLOSED.
        let mut running = Vec::new();
        send(&mut running, 0, RUNNING, 1)?;
        send(&mut running, 1, RUNNING, 2)?;
        let mut closed = Vec::new();
        send(&mut closed, 2, CLOSED, TOTAL)?;
        let (requests, _jobs) = mpsc::sync_channel(2);
        let (results, replies) = mpsc::sync_channel(1);
        let input = Replies { records: io::Cursor::new(running), preview: Some(results) }.chain(&closed[..]);
        let mut progress = Progress::default();
        let err = drive(input, io::sink(), false, requests, replies, &mut progress).unwrap_err();
        assert!(err.to_string().contains("missing resumed"));
        assert_eq!(progress.covered_positions, 0);
        assert_eq!(progress.running, 0);
        assert_eq!(progress.declined(), 1);
        Ok(())
    }

    #[test]
    fn full_progress_without_terminal_report_fails() -> io::Result<()> {
        let mut records = Vec::new();
        send(&mut records, 0, RUNNING, TOTAL)?;
        let boundary = records.len();
        send(&mut records, 1, CLOSED, TOTAL)?;
        for end in [boundary, records.len() - 1] {
            let (requests, _jobs) = mpsc::sync_channel(1);
            let (_results, replies) = mpsc::sync_channel(1);
            let mut progress = Progress::default();
            let error = drive(&records[..end], io::sink(), false, requests, replies, &mut progress).unwrap_err();
            assert!(error.to_string().contains("without a terminal report"));
            assert_eq!(progress.done, TOTAL);
        }
        Ok(())
    }

    #[test]
    fn early_close_declines_the_outstanding_request() -> io::Result<()> {
        let mut input = Vec::new();
        send(&mut input, 0, RUNNING, 1)?;
        send(&mut input, 1, CLOSED, TOTAL)?;
        let (requests, jobs) = mpsc::sync_channel(1);
        let (_results, replies) = mpsc::sync_channel(1);
        let mut progress = Progress::default();
        assert!(drive(&input[..], io::sink(), false, requests, replies, &mut progress).is_err());
        assert_eq!(jobs.into_iter().count(), 1);
        assert_eq!(progress.covered_positions, 0);
        assert_eq!(progress.declined(), 1);
        Ok(())
    }

    #[test]
    fn credit_returns_during_pause_for_resume_and_stop() {
        for stop in [true, false] {
            assert_eq!(trial(stop, Fault::None).unwrap(), if stop { Terminal::Stopped } else { Terminal::Closed });
        }
    }

    #[test]
    fn terminal_reply_must_end_the_worker_stream() {
        for stop in [true, false] {
            assert!(trial(stop, Fault::Trailing).unwrap_err().to_string().contains("trailing"));
        }
    }

    #[test]
    fn require_continuous_pause_and_confirmed_resume() {
        for stop in [true, false] {
            assert!(trial(stop, Fault::Interrupted).unwrap_err().to_string().contains("lost stable pause"));
        }
        assert!(trial(false, Fault::EarlyClose).unwrap_err().to_string().contains("missing resumed"));
    }

    #[test]
    fn refuse_export_drift_or_frozen_preview_during_pause() {
        for stop in [true, false] {
            assert!(trial(stop, Fault::Drift).unwrap_err().to_string().contains("lost stable pause"));
        }
        assert!(trial(true, Fault::Frozen).unwrap_err().to_string().contains("unchanged parked"));
    }
}
