//! Exercise the command, planner, host and publication receipts together.
use std::path::Path;
use std::sync::Arc;

use effectcraft_project::render_queue::{Delivery, OutputFormat, StorageQuota};
use serde_json::json;

struct Room;
impl StorageQuota for Room {
    fn has_room(&self, _: &str, _: u64) -> bool {
        true
    }
}

fn pair(dir: &Path, leader: &str, follower: &str, overflow: bool, grouped: bool) {
    let mut session = crate::session();
    session.storage_quota = Some(Arc::new(Room));
    let path = |stem: &str, format: &str| {
        let ext = OutputFormat::from_name(format).unwrap().extension();
        dir.join(format!("{leader}-{overflow}-{stem}.{ext}"))
    };
    let first = path("first", leader);
    let second = path("second", follower);
    session.execute("comp.new", json!({"width": 64, "height": 64, "frameRate": 10, "duration": 0.2})).unwrap();
    let output = |format: &str, path: &Path| {
        let mut params = json!({"format": format, "output": path});
        if format == "webm" {
            params["webmCodec"] = json!("av1");
        }
        params
    };
    let mut params = output(leader, &first);
    params["storageOverflow"] = json!(overflow);
    session.execute("renderQueue.add", params).unwrap();
    let next = if leader == follower { json!({"output": second}) } else { output(follower, &second) };
    session.execute("render.addOutputModule", next).unwrap();
    // Also exercise the command default on a generated MP4. The strict
    // CLI and menu paths supply allowMissing=false explicitly.
    let render = if leader == "h264" { json!({}) } else { json!({"wait": true, "allowMissing": false}) };
    session.execute("renderQueue.render", render).unwrap();
    session.poll_render();
    let slots = &session.project.render_queue[0].last_outputs;
    let delivery: Vec<_> = slots.iter().map(|slot| slot.receipt.as_ref().unwrap().delivery).collect();
    let expected = if grouped { [Delivery::GroupLeader, Delivery::Staged] } else { [Delivery::Individual; 2] };
    assert_eq!(delivery, expected, "{leader} to {follower}, overflow={overflow}");
    if grouped && matches!(leader, "h264" | "hevc") {
        assert!(std::fs::read(&first).unwrap() == std::fs::read(&second).unwrap());
    }
    for (slot, path) in slots.iter().zip([&first, &second]) {
        assert_eq!(slot.file.as_deref(), path.to_str());
        assert_eq!(slot.bytes, Some(path.metadata().unwrap().len()));
    }
}

#[test]
fn native_queue_shares_without_switches_and_respects_serial_or_routed_jobs() {
    const CHILD: &str = "EFFECTCRAFT_QUEUE_FANOUT_CHILD";
    if let Ok(mode) = std::env::var(CHILD) {
        let dir = tempfile::tempdir().unwrap();
        for (leader, follower) in [("wav", "aiff"), ("av1", "webm"), ("webm", "webm"), ("h264", "h264"), ("hevc", "hevc")] {
            pair(dir.path(), leader, follower, false, mode == "automatic");
        }
        pair(dir.path(), "wav", "aiff", true, false);
        return;
    }
    // Isolate process-wide overrides without mutating another test's queue.
    for mode in ["automatic", "serial"] {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", "tests::fanout::native_queue_shares_without_switches_and_respects_serial_or_routed_jobs"]).env(CHILD, mode);
        command.env_remove("EFFECTCRAFT_HEVC_VFR").env_remove("EFFECTCRAFT_TESSERA_EVEN_GROUPS").env_remove("EFFECTCRAFT_FANOUT");
        for key in ["EFFECTCRAFT_PCM_FANOUT", "EFFECTCRAFT_AV1_FANOUT", "EFFECTCRAFT_AV1_LADDER", "EFFECTCRAFT_MP4_COPIES"] {
            if mode == "automatic" {
                command.env_remove(key);
            } else {
                command.env(key, "0");
            }
        }
        let result = command.output().unwrap();
        let stdout = String::from_utf8_lossy(&result.stdout);
        assert!(result.status.success() && stdout.contains("1 passed"), "{mode} {stdout} {}", String::from_utf8_lossy(&result.stderr));
    }
}
