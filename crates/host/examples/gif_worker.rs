//! Native generated-only trial. Run with an unused output path, optionally followed by --stop.
//! Build with cargo build -p effectcraft-host --example gif_worker.
//! Bound foreground rendering, worker and control export together with GNU timeout
//! (keep its default process group so the worker is killed too).
//! timeout --signal=KILL 90s target/debug/examples/gif_worker ./trial.gif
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
    use super::wire::*;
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
        let mut s = Session::default();
        s.exporter = Some(Arc::new(FileExporter::default()));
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
                let at = s.render_progress().ok_or("missing pause")?.done;
                if !s.stop_render() {
                    return Err("stop refused".into());
                }
                while s.is_rendering() {
                    thread::sleep(Duration::from_millis(1));
                }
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

    fn supervise(mut input: impl Read, mut output: impl Write, endpoint: u16, stop: bool) -> Result<()> {
        let mut hello = [0; 8];
        input.read_exact(&mut hello)?;
        if &hello != HELLO {
            return Err("worker version mismatch".into());
        }
        let foreground = scene(endpoint)?;
        let comp = foreground.active_comp_id().ok_or("missing composition")?;
        output.write_all(&endpoint.to_le_bytes())?;
        let mut command = POLL;
        let mut done = 0;
        let mut requested = false;
        let mut resumed = false;
        let mut parked_at = None;
        let mut cancel_gate = CancelGate::default();
        let mut evidence = PreviewEvidence::default();
        let mut previews = 0;
        for seq in 0u64.. {
            send(&mut output, seq, command, 0)?;
            let (state, count) = receive(&mut input, seq, false, done)?;
            evidence.reply(state, count);
            if command == STOP || state == STOPPED {
                if command == STOP && state == STOPPED && count == done && evidence.credit.is_some() {
                    return Ok(());
                }
                return Err("invalid stop acknowledgement".into());
            }
            if count != done || state == PARKED {
                eprintln!("GIF {count}/{TOTAL}, paused={}, foreground={previews}", state == PARKED);
            }
            done = count;
            if state == CLOSED {
                if !resumed || evidence.credit.is_none() || stop {
                    return Err("insufficient foreground or pause evidence".into());
                }
                return Ok(());
            }
            let (_, _, pixels) = foreground.render_rgba8(comp, Tick::from_seconds_f64((previews % 10) as f64), 160)?;
            evidence.observe(state, done, pixels);
            previews += 1;
            command = POLL;
            if stop && requested {
                command = cancel_gate.next(state, done, evidence.credit.is_some())?;
            } else if state == PARKED && !resumed {
                if !requested {
                    return Err("unexpected pause".into());
                }
                if let Some(at) = parked_at {
                    if done != at {
                        return Err("progress advanced while paused".into());
                    }
                    command = RESUME;
                    resumed = true;
                } else {
                    parked_at = Some(done);
                }
            } else if !requested && let Some((first, second, confirmed)) = evidence.credit {
                eprintln!("foreground RGBA changed at worker counts {first} and {second}, confirmed running at {confirmed}");
                requested = true;
                command = PAUSE;
            }
            thread::sleep(Duration::from_millis(2));
        }
        Err("sequence exhausted".into())
    }

    pub fn run() -> Result<()> {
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
                if std::time::Instant::now() >= deadline || !matches!(cancel.recv_timeout(Duration::from_millis(10)), Err(mpsc::RecvTimeoutError::Timeout)) {
                    let _ = child.kill();
                    return child.wait();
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
        trial?;
        if !status.success() {
            return Err("worker failed".into());
        }
        if stop {
            return Ok(());
        }
        let stage = dir.path().join("stage.gif");
        let control = dir.path().join("control.gif");
        let mut reference = scene(endpoint)?;
        start(&mut reference, &control, true)?;
        complete(&mut reference)?;
        let bytes = fs::read(&stage)?;
        if !bytes.starts_with(b"GIF") || bytes.last() != Some(&0x3b) || bytes != fs::read(control)? {
            return Err("GIF parity failed".into());
        }
        fs::hard_link(stage, dest)?;
        Ok(())
    }
}
