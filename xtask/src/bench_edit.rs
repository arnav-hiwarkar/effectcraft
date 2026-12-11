//! `cargo xtask bench --edit-replay N`: edit, undo and redo latency on a generated project.
//!
//! Builds the `precomps` scenario with `effectcraft-cli run` (as `bench` does), opens it in one
//! headless `effectcraft-cli mcp` session and sends engine commands one at a time through the
//! `command_run` tool. Each round makes a real edit (`prop.set` on a layer of `Main`), the same
//! edit again (a no-op) and an edit in `Static Tile`, a comp that `Mid` and `Main` use. Then every
//! undo step is undone and redone. Each command is timed from request to reply, so the times
//! include the JSON-RPC round trip (the same on both sides of an A/B).
//!
//! The outcome is checked by hashing the saved project: the edits must change it, undoing all of
//! them must give back the opened project, and redoing them the edited one. A wrong final state
//! fails the run. Peak memory is the session's Linux `VmHWM` (unmeasured elsewhere).

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::Instant;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// Three edits a round must stay inside the default 32 levels of undo.
const MAX_ROUNDS: u32 = 10;

struct Opts {
    rounds: u32,
    bin: Option<PathBuf>,
    dir: Option<PathBuf>,
}

fn parse_opts(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts { rounds: 0, bin: None, dir: None };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = |name: &str| it.next().cloned().ok_or_else(|| format!("{name} needs a value"));
        match a.as_str() {
            "--edit-replay" => {
                o.rounds = val("--edit-replay")?
                    .parse::<u32>()
                    .ok()
                    .filter(|n| (1..=MAX_ROUNDS).contains(n))
                    .ok_or_else(|| format!("--edit-replay: a number of rounds from 1 to {MAX_ROUNDS} expected"))?
            }
            "--bin" => o.bin = Some(PathBuf::from(val("--bin")?)),
            "--dir" => o.dir = Some(PathBuf::from(val("--dir")?)),
            other => return Err(format!("--edit-replay takes only --bin and --dir, not `{other}`")),
        }
    }
    Ok(o)
}

pub(crate) fn run(root: &Path, args: &[String]) -> Result<(), String> {
    let o = parse_opts(args)?;
    let bench_dir = root.join("target").join("bench");
    // Only the `edit-replay` folder inside --dir is replaced: the folder itself may hold other files.
    let work = o.dir.unwrap_or_else(|| bench_dir.clone()).join("edit-replay");
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(work.join("config")).map_err(|e| format!("{}: {e}", work.display()))?;
    // An absolute root, so the confinement of the MCP session and the saved paths agree.
    let work = work.canonicalize().map_err(|e| format!("{}: {e}", work.display()))?;
    let bin = match o.bin {
        Some(b) => b,
        None => crate::bench::build_cli(root, &bench_dir)?,
    };
    if !bin.exists() {
        return Err(format!("{}: no such binary", bin.display()));
    }
    let project = work.join("precomps.ecproj");
    eprintln!("bench: generating precomps");
    crate::bench::build_project(&bin, &crate::bench::precomps_cmds(), &project)?;
    eprintln!("bench: edit replay, {} rounds", o.rounds);
    let replay = replay(&bin, &work, &project, o.rounds)?;
    let report = replay.json(&bin, o.rounds);
    print!("{}", replay.table());
    println!("{report}");
    let path = work.join("report.json");
    std::fs::write(&path, format!("{report}\n")).map_err(|e| format!("{}: {e}", path.display()))?;
    match replay.failures.as_slice() {
        [] => Ok(()),
        f => Err(format!("edit replay: wrong final state: {}", f.join("; "))),
    }
}

// ----------------------------------------------------------------------------------- the session

/// One headless `effectcraft-cli mcp` session, driven over stdio.
struct Mcp {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    next_id: u64,
}

impl Mcp {
    fn start(bin: &Path, work: &Path, project: &Path) -> Result<Self, String> {
        let mut child = Command::new(bin)
            .arg("--project")
            .arg(project)
            .args(["mcp", "--headless", "--automation-read-root"])
            .arg(work)
            .arg("--automation-write-root")
            .arg(work)
            // Settings (undo levels among them) come from an empty folder, not the machine's.
            .env("EFFECTCRAFT_CONFIG_DIR", work.join("config"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("{} mcp: {e}", bin.display()))?;
        let (Some(input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
            return Err("effectcraft-cli mcp: no stdio pipes".into());
        };
        let mut s = Mcp { child, input, output: BufReader::new(output), next_id: 1 };
        let hello = json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "xtask-bench", "version": "0"}});
        s.request("initialize", hello)?;
        s.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))?;
        Ok(s)
    }

    fn send(&mut self, msg: &Value) -> Result<(), String> {
        writeln!(self.input, "{msg}").and_then(|()| self.input.flush()).map_err(|e| format!("effectcraft-cli mcp: {e}"))
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        let mut line = String::new();
        loop {
            line.clear();
            match self.output.read_line(&mut line) {
                Ok(0) => return Err(format!("effectcraft-cli mcp exited during `{method}`")),
                Ok(_) => {}
                Err(e) => return Err(format!("effectcraft-cli mcp: {e}")),
            }
            let Ok(msg) = serde_json::from_str::<Value>(line.trim()) else { continue };
            if msg.get("id") != Some(&json!(id)) {
                continue;
            }
            if let Some(e) = msg.get("error") {
                return Err(format!("{method}: {e}"));
            }
            return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    /// Run one engine command by id; its reply, or the error text the tool reported.
    fn command(&mut self, id: &str, params: Value) -> Result<Value, String> {
        let r = self.request("tools/call", json!({"name": "command_run", "arguments": {"id": id, "params": params}}))?;
        let text = r["content"][0]["text"].as_str().unwrap_or_default();
        if r["isError"].as_bool() != Some(false) {
            return Err(format!("{id}: {text}"));
        }
        Ok(serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.into())))
    }

    /// `command`, timed from request to reply, in milliseconds.
    fn timed(&mut self, id: &str, params: Value) -> Result<f64, String> {
        let t0 = Instant::now();
        self.command(id, params)?;
        Ok(t0.elapsed().as_secs_f64() * 1000.0)
    }

    fn undo_depth(&mut self) -> Result<usize, String> {
        let summary = self.command("project.summary", json!({}))?;
        summary["undo"].as_array().map(Vec::len).ok_or_else(|| "project.summary: no `undo` list".into())
    }

    /// SHA-256 of the project as `file.saveAs` writes it.
    fn digest(&mut self, path: &Path) -> Result<String, String> {
        self.command("file.saveAs", json!({"path": path.to_string_lossy()}))?;
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect())
    }

    /// The session's peak resident set (Linux `VmHWM`), read while it still runs.
    fn linux_vmhwm(&self) -> Option<u64> {
        let status = std::fs::read_to_string(format!("/proc/{}/status", self.child.id())).ok()?;
        let kb = status.lines().find_map(|l| l.strip_prefix("VmHWM:"))?.trim().strip_suffix("kB")?.trim().parse::<u64>().ok()?;
        Some(kb.saturating_mul(1024))
    }

    fn finish(mut self) {
        drop(self.input);
        let _ = self.child.wait();
    }
}

// ------------------------------------------------------------------------------------ the replay

#[derive(Default)]
struct Replay {
    /// Milliseconds per operation kind, in the order they ran.
    ms: BTreeMap<&'static str, Vec<f64>>,
    undo_steps: usize,
    digests: BTreeMap<&'static str, String>,
    vmhwm: Option<u64>,
    failures: Vec<String>,
}

/// One edit target: comp, layer and the opacity it is set to.
fn opacity(comp: &str, layer: &str, value: f64) -> Value {
    json!({"comp": comp, "layer": layer, "path": "transform/opacity", "value": value})
}

fn replay(bin: &Path, work: &Path, project: &Path, rounds: u32) -> Result<Replay, String> {
    let mut s = Mcp::start(bin, work, project)?;
    let out = replay_in(&mut s, work, rounds);
    let vmhwm = s.linux_vmhwm();
    s.finish();
    out.map(|r| Replay { vmhwm, ..r })
}

fn replay_in(s: &mut Mcp, work: &Path, rounds: u32) -> Result<Replay, String> {
    let mut r = Replay::default();
    let state = work.join("state.ecproj");
    s.command("comp.open", json!({"comp": "Main"}))?;
    let depth0 = s.undo_depth()?;
    let opened = s.digest(&state)?;
    if s.digest(&state)? != opened {
        return Err("saving the same project twice gave different files: the outcome digest can't be used".into());
    }
    for round in 0..rounds {
        let v = 40.0 + f64::from(round) * 5.0;
        r.ms.entry("edit").or_default().push(s.timed("prop.set", opacity("Main", "Main BG", v))?);
        r.ms.entry("edit_same_value").or_default().push(s.timed("prop.set", opacity("Main", "Main BG", v))?);
        r.ms.entry("edit_dependent_comp").or_default().push(s.timed("prop.set", opacity("Static Tile", "Tile BG", 100.0 - v))?);
    }
    r.undo_steps = s.undo_depth()?.saturating_sub(depth0);
    // The digests show that undo and redo round-trip; these show that the edits set what was asked.
    let last = 40.0 + f64::from(rounds - 1) * 5.0;
    let mut wrong = edited_values(s, last)?;
    let edited = s.digest(&state)?;
    for _ in 0..r.undo_steps {
        r.ms.entry("undo").or_default().push(s.timed("edit.undo", json!({}))?);
    }
    let undone = s.digest(&state)?;
    for _ in 0..r.undo_steps {
        r.ms.entry("redo").or_default().push(s.timed("edit.redo", json!({}))?);
    }
    let redone = s.digest(&state)?;
    wrong.extend(edited_values(s, last)?.into_iter().map(|w| format!("after redo, {w}")));
    r.failures = outcome_failures(&opened, &edited, &undone, &redone, r.undo_steps, rounds);
    r.failures.extend(wrong);
    r.digests = BTreeMap::from([("opened", opened), ("edited", edited), ("afterUndo", undone), ("afterRedo", redone)]);
    Ok(r)
}

/// The two edited opacities that differ from what the last round set.
fn edited_values(s: &mut Mcp, last: f64) -> Result<Vec<String>, String> {
    let mut wrong = Vec::new();
    for (comp, layer, want) in [("Main", "Main BG", last), ("Static Tile", "Tile BG", 100.0 - last)] {
        let got = s.command("prop.get", json!({"comp": comp, "layer": layer, "path": "transform/opacity"}))?["value"].as_f64();
        if got.is_none_or(|v| (v - want).abs() > 1e-6) {
            wrong.push(format!("{comp}/{layer} opacity is {got:?}, not {want}"));
        }
    }
    Ok(wrong)
}

/// What is wrong with the final states, if anything.
fn outcome_failures(opened: &str, edited: &str, undone: &str, redone: &str, steps: usize, rounds: u32) -> Vec<String> {
    let mut f = Vec::new();
    // Two real edits a round must each be an undo step; the same-value edit may or may not be.
    let least = 2 * rounds as usize;
    if steps < least {
        f.push(format!("{steps} undo steps after {least} real edits"));
    }
    if edited == opened {
        f.push("the edits left the project unchanged".into());
    }
    if undone != opened {
        f.push("undoing every step did not give back the opened project".into());
    }
    if redone != edited {
        f.push("redoing every step did not give back the edited project".into());
    }
    f
}

/// The nearest-rank percentile `p` (0-100) of `v`.
fn percentile(v: &[f64], p: f64) -> Option<f64> {
    let mut v = v.to_vec();
    v.sort_by(f64::total_cmp);
    let rank = ((p / 100.0) * v.len() as f64).ceil() as usize;
    v.get(rank.max(1) - 1).copied()
}

fn round3(x: Option<f64>) -> Value {
    x.map_or(Value::Null, |x| json!((x * 1000.0).round() / 1000.0))
}

impl Replay {
    fn json(&self, bin: &Path, rounds: u32) -> Value {
        let ops: serde_json::Map<String, Value> = self
            .ms
            .iter()
            .map(|(k, v)| {
                let max = v.iter().copied().reduce(f64::max);
                ((*k).to_string(), json!({"n": v.len(), "p50_ms": round3(percentile(v, 50.0)), "p95_ms": round3(percentile(v, 95.0)), "max_ms": round3(max)}))
            })
            .collect();
        json!({
            "kind": "edit-replay",
            "bin": bin.to_string_lossy(),
            "rounds": rounds,
            "undo_steps": self.undo_steps,
            "timing": "request to reply through effectcraft-cli mcp (JSON-RPC over stdio)",
            "ops": ops,
            "peak_memory": {"linux_vmhwm_bytes": self.vmhwm},
            "digests": self.digests,
            "ok": self.failures.is_empty(),
            "failures": self.failures,
        })
    }

    fn table(&self) -> String {
        let mut t = format!("{:<22}{:>6}{:>12}{:>12}\n", "operation", "n", "p50 ms", "p95 ms");
        for (k, v) in &self.ms {
            let p = |q| percentile(v, q).map_or_else(|| "-".into(), |x| format!("{x:.3}"));
            t.push_str(&format!("{k:<22}{:>6}{:>12}{:>12}\n", v.len(), p(50.0), p(95.0)));
        }
        let mem = self.vmhwm.map_or_else(|| "unmeasured (Linux VmHWM only)".into(), |b| format!("{:.1} MiB (Linux VmHWM)", b as f64 / 1_048_576.0));
        t.push_str(&format!("undo steps {}, peak memory {mem}\n", self.undo_steps));
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_use_the_nearest_rank() {
        let v: Vec<f64> = (1..=20).map(f64::from).collect();
        assert_eq!(percentile(&v, 50.0), Some(10.0));
        assert_eq!(percentile(&v, 95.0), Some(19.0));
        assert_eq!(percentile(&[3.0], 95.0), Some(3.0));
        assert_eq!(percentile(&[], 50.0), None);
    }
}
