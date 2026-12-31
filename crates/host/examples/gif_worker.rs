//! Native generated-only trial. Run with an unused output path, optionally followed by --stop.
//! Build with cargo build -p effectcraft-host --example gif_worker.
//! Bound foreground rendering, worker and control export together with GNU timeout
//! (keep its default process group so the worker is killed too).
//! EFFECTCRAFT_GIF_WORKER_TRIAL=1 timeout --signal=KILL 90s target/debug/examples/gif_worker ./trial.gif
//! The stderr gif_worker_progress receipt covers the supervisor loop only.
//! covered_positions counts distinct completed-frame counts (1..TOTAL) at
//! preview issue confirmed by an incomplete running poll sent after the
//! supervisor received the pixels. Repeated pixels count, skipped positions
//! do not. This does not measure UI latency.
//! Parked samples require the same parked count on a poll sent after
//! pixel receipt. Drift declines the pending sample and fails the trial.
//! reached_positions counts all interior positions through the last accepted
//! worker count, including skipped polls. possible_positions covers the full
//! trial even on stop. Zero reached means no coverage fraction is available.
//! Each credited preview must match the generated scene at the requested second.
//! A preview outstanding at close is declined for coverage. Its verification
//! must still succeed before publication.
//! A successful loop still requires worker exit and, on resume, GIF parity checks.
#[cfg(not(target_arch = "wasm32"))]
#[path = "gif_worker/decode.rs"]
mod decode;
#[cfg(not(target_arch = "wasm32"))]
#[path = "gif_worker/wire.rs"]
mod wire;
#[cfg(target_arch = "wasm32")]
fn main() {}

#[cfg(not(target_arch = "wasm32"))]
fn main() -> native::Result<()> {
    native::run()
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use super::wire::{CLOSED, HELLO, PARKED, PAUSE, Progress, RESUME, RUNNING, STOP, STOPPED, TOTAL, Terminal, drive, preview_lane, receive, send, worker_io};
    use effectcraft_engine::{Session, project::render_queue::RenderStatus};
    use effectcraft_host::FileExporter;
    use effectcraft_time::Tick;
    use serde_json::json;
    use std::{
        env, fs,
        io::{self, Read, Write},
        path::{Path, PathBuf},
        process::{Command, Stdio},
        sync::{Arc, mpsc},
        thread,
        time::Duration,
    };

    pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

    // The only snapshot accepted by v1 is this generated scene plus one unsaved endpoint.
    fn scene(endpoint: u16) -> Result<Session> {
        if !(32..=608).contains(&endpoint) {
            return Err("invalid endpoint".into());
        }
        let mut s = Session { exporter: Some(Arc::new(FileExporter::default())), ..Default::default() };
        s.execute("comp.new", json!({"width":640,"height":360,"duration":10,"frameRate":12}))?;
        let layer = s.execute("layer.newSolid", json!({"width":48,"height":48,"color":"#ff0000"}))?["layer"].clone();
        for (time, x) in [(0, 32), (10, endpoint)] {
            s.execute("prop.addKey", json!({"layer":layer,"path":"transform/position","time":time,"value":[x,180]}))?;
        }
        Ok(s)
    }

    fn start(s: &mut Session, path: &Path, wait: bool) -> Result<()> {
        s.execute("renderQueue.add", json!({"format":"gif","output":path}))?;
        s.execute("renderQueue.render", json!({"wait":wait}))?;
        Ok(())
    }

    fn complete(s: &mut Session) -> Result<()> {
        s.poll_render();
        if !matches!(s.project.render_queue.last().map(|item| &item.status), Some(RenderStatus::Done)) {
            return Err("GIF queue item did not succeed".into());
        }
        Ok(())
    }

    fn worker() -> Result<()> {
        let mut input = io::stdin().lock();
        let mut output = io::stdout().lock();
        output.write_all(HELLO)?;
        output.flush()?;
        let mut edit = [0; 2];
        input.read_exact(&mut edit)?;
        let mut s = scene(u16::from_le_bytes(edit))?;
        let stage = env::current_dir()?.join("stage.gif");
        if stage.try_exists()? {
            return Err("occupied stage".into());
        }
        start(&mut s, &stage, false)?;
        for seq in 0u64.. {
            let (command, _) = receive(&mut input, seq, true, 0)?;
            if command == STOP {
                if !s.stop_render() {
                    return Err("stop refused".into());
                }
                while s.is_rendering() {
                    thread::sleep(Duration::from_millis(1));
                }
                // Cancellation can advance to another checkpoint. Read the final
                // count before poll_render removes the job so STOPPED exposes drift.
                let at = s.render_progress().ok_or("missing final render progress")?.done;
                s.poll_render();
                if !matches!(s.project.render_queue.last().map(|item| &item.status), Some(RenderStatus::UserStopped)) {
                    return Err("stop failed".into());
                }
                send(&mut output, seq, STOPPED, at)?;
                return Ok(());
            }
            if !s.is_rendering() {
                complete(&mut s)?;
                send(&mut output, seq, CLOSED, TOTAL)?;
                return Ok(());
            }
            match command {
                PAUSE => {
                    s.execute("renderQueue.pause", json!({}))?;
                }
                RESUME => {
                    s.execute("renderQueue.resume", json!({}))?;
                }
                _ => {}
            }
            let state = s.render_progress().ok_or("missing render state")?;
            if state.total != 0 && state.total != TOTAL {
                return Err("unexpected frame range".into());
            }
            send(&mut output, seq, if state.paused { PARKED } else { RUNNING }, state.done)?;
        }
        Err("sequence exhausted".into())
    }

    fn supervise(mut input: impl Read, mut output: impl Write, endpoint: u16, stop: bool) -> Result<Terminal> {
        let mut hello = [0; 8];
        input.read_exact(&mut hello).map_err(|err| worker_io(err, 0))?;
        if &hello != HELLO {
            return Err("worker version mismatch".into());
        }
        // Construct the session on its owning thread. Only pixels cross the boundary.
        thread::scope(|scope| {
            let (requests, replies) = preview_lane(scope, || {
                let foreground = scene(endpoint).map_err(|e| e.to_string())?;
                let comp = foreground.active_comp_id().ok_or("missing composition")?;
                Ok(move |index: u64| {
                    let (width, height, pixels) = foreground.render_rgba8(comp, Tick::from_seconds_f64((index % 10) as f64), 160).map_err(|e| e.to_string())?;
                    super::decode::verify_preview(index, width, height, &pixels)?;
                    Ok(pixels)
                })
            });
            output.write_all(&endpoint.to_le_bytes()).map_err(|err| worker_io(err, 0))?;
            let mut progress = Progress::default();
            let result = drive(input, output, stop, requests, replies, &mut progress);
            progress.report(result.is_err());
            result
        })
    }

    #[test]
    fn preview_must_match_the_requested_second() -> Result<()> {
        let foreground = scene(576)?;
        let comp = foreground.active_comp_id().ok_or("missing composition")?;
        let (width, height, mut pixels) = foreground.render_rgba8(comp, Tick::from_seconds_f64(1.0), 160)?;
        super::decode::verify_preview(11, width, height, &pixels)?;
        assert!(super::decode::verify_preview(2, width, height, &pixels).is_err());
        pixels[0] ^= 1;
        assert!(super::decode::verify_preview(1, width, height, &pixels).is_err());
        pixels[0] ^= 1;
        pixels.pop();
        assert!(super::decode::verify_preview(1, width, height, &pixels).is_err());
        Ok(())
    }

    // Only the supervisor owns the publication file. Linking the worker's
    // stage directly would expose later writes through any alias of that file.
    fn publish(dest: &Path, verified: &[u8]) -> Result<()> {
        let mut part = tempfile::Builder::new().suffix(".part").tempfile_in(dest.parent().ok_or("missing parent")?)?;
        part.write_all(verified)?;
        part.as_file().sync_all()?;
        part.persist_noclobber(dest)?;
        Ok(())
    }

    #[test]
    fn publication_is_independent_of_stage_and_preserves_a_late_arrival() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let dest = dir.path().join("output.gif");
        let stage = dir.path().join("stage.gif");
        fs::write(&stage, b"verified")?;
        let verified = fs::read(&stage)?;
        publish(&dest, &verified)?;
        fs::write(&stage, b"changed")?;
        assert_eq!(fs::read(&dest)?, verified);
        assert!(publish(&dest, b"replacement").is_err());
        assert_eq!(fs::read(&dest)?, verified);
        assert_eq!(fs::read_dir(dir.path())?.count(), 2);
        Ok(())
    }

    pub fn run() -> Result<()> {
        if env::var("EFFECTCRAFT_GIF_WORKER_TRIAL").as_deref() != Ok("1") {
            return Err("set EFFECTCRAFT_GIF_WORKER_TRIAL=1 to run the generated-only trial".into());
        }
        let mut args = env::args_os().skip(1);
        let path = PathBuf::from(args.next().ok_or("expected unused output.gif")?);
        if path == Path::new("--internal-gif-worker") {
            return worker();
        }
        let stop = match args.next() {
            None => false,
            Some(arg) if arg == "--stop" => true,
            _ => return Err("expected --stop".into()),
        };
        let dest = env::current_dir()?.join(path);
        if dest.extension().is_none_or(|ext| ext != "gif") || dest.try_exists()? {
            return Err("expected unused output.gif".into());
        }
        let dir = tempfile::tempdir_in(dest.parent().ok_or("missing parent")?)?;
        let endpoint = 576;
        let mut child =
            Command::new(env::current_exe()?).arg("--internal-gif-worker").current_dir(dir.path()).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
        let input = child.stdout.take();
        let output = child.stdin.take();
        // Own and reap the process independently of blocking pipe reads and foreground rendering.
        let (abort, cancel) = mpsc::channel();
        let guard = thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(90);
            loop {
                if let Ok(Some(status)) = child.try_wait() {
                    return Ok(status);
                }
                let expired = std::time::Instant::now() >= deadline;
                if expired || !matches!(cancel.recv_timeout(Duration::from_millis(10)), Err(mpsc::RecvTimeoutError::Timeout)) {
                    let _ = child.kill();
                    let status = child.wait()?;
                    if expired {
                        return Err(io::Error::new(io::ErrorKind::TimedOut, "GIF worker timed out"));
                    }
                    return Ok(status);
                }
            }
        });
        let trial = match (input, output) {
            (Some(rx), Some(tx)) => supervise(rx, tx, endpoint, stop),
            _ => Err("missing pipes".into()),
        };
        if trial.is_err() {
            let _ = abort.send(());
        }
        let status = guard.join().map_err(|_| "worker guard failed")??;
        finish(trial, status, dir.path(), &dest, endpoint)
    }

    fn finish(trial: Result<Terminal>, status: std::process::ExitStatus, dir: &Path, dest: &Path, endpoint: u16) -> Result<()> {
        let terminal = trial?;
        if !status.success() {
            return Err(format!("GIF worker failed after {terminal:?}: {status}").into());
        }
        if terminal == Terminal::Stopped {
            return Ok(());
        }
        let stage = dir.join("stage.gif");
        let control = dir.join("control.gif");
        let mut reference = scene(endpoint)?;
        start(&mut reference, &control, true)?;
        complete(&mut reference)?;
        let bytes = fs::read(&stage)?;
        if !bytes.starts_with(b"GIF") || bytes.last() != Some(&0x3b) || bytes != fs::read(control)? {
            return Err("GIF parity failed".into());
        }
        // Byte parity alone could accept two identically truncated exports.
        super::decode::verify(&bytes, TOTAL)?;
        publish(dest, &bytes)
    }

    #[cfg(unix)]
    #[test]
    fn exit_and_terminal_must_agree_before_starting_control_export() -> Result<()> {
        use std::os::unix::process::ExitStatusExt;
        use std::process::ExitStatus;
        let dir = tempfile::tempdir()?;
        let dest = dir.path().join("output.gif");
        let finish_trial = |trial, code| finish(trial, ExitStatus::from_raw(code << 8), dir.path(), &dest, 576);
        let missing = supervise(io::empty(), io::sink(), 576, false);
        assert!(finish_trial(missing, 0).unwrap_err().to_string().contains("without a terminal report"));
        for terminal in [Terminal::Closed, Terminal::Stopped] {
            assert!(finish_trial(Ok(terminal), 1).unwrap_err().to_string().contains("worker failed"));
        }
        finish_trial(Ok(Terminal::Stopped), 0)?;
        assert_eq!(fs::read_dir(dir.path())?.count(), 0);
        Ok(())
    }
}
