//! Real Windows process and exchange boundaries with a synthetic codec peer.
//! No Windows hardware, codec installation or project files are needed.
use std::io::Write;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

#[test]
fn only_a_matching_d3d11_round_trip_can_release_movie_input() {
    let root = std::env::temp_dir().join(format!("mf bridge {}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let peer = root.join("ffmpeg.exe");
    let status = Command::new("rustc").args(["--edition=2024", "tests/it/mf/peer.rs", "-o"]).arg(&peer).status().unwrap();
    assert!(status.success());
    let frames = root.join("frames");
    std::fs::write(&frames, [0u8; 32768]).unwrap();
    for (mode, accepted, compact) in [("vbr", true, false), ("cbr", false, false), ("vbr", true, true), ("cbr", false, true)] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_hwencode-provider"))
            .arg("--effectcraft-helper")
            .args(compact.then_some("--mf-compact"))
            .env("EFFECTCRAFT_HW_PROVIDER", "mf")
            .env("EFFECTCRAFT_HW_FFMPEG", &peer)
            .env("EFFECTCRAFT_HW_RATE", mode)
            .env_remove("EFFECTCRAFT_HW_BFRAMES")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        for request in [
            json!({"op":"hello","version":1,"video":1,"frames":frames}),
            json!({"op":"encode.open","job":1,"device":"mf","codec":"h264","profile":"high",
                    "width":128,"height":128,"rate":[30,1],"bitrate_kbps":1024,"keyint":30,
                    "colour":{"primaries":1,"transfer":1,"matrix":1,"range":"limited"},
                    "slots":[{"in":{"offset":0,"len":24576},"out":{"offset":24576,"len":4096}}]}),
            json!({"op":"encode.surface","job":1,"slot":0,"frame":0,"layout":"nv12"}),
            json!({"op":"encode.flush","job":1,"out":{"offset":28672,"len":4096}}),
            json!({"op":"shutdown"}),
        ] {
            writeln!(input, "{request}").unwrap();
        }
        drop(input);
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        let replies: Vec<Value> =
            std::str::from_utf8(&output.stdout).unwrap().lines().map(|line| serde_json::from_str(line.strip_prefix("@ec-helper ").unwrap()).unwrap()).collect();
        let caps = replies[0]["video"]["devices"][0]["encode"].as_array().unwrap();
        assert!(!caps.is_empty() && caps.iter().all(|c| c["bit_depths"] == json!([8]) && c["rate_control"] == json!(["bitrate"])));
        if accepted {
            assert_eq!(replies[1]["op"], "encode.opened", "{replies:?}");
            assert_eq!(replies[1]["d3d11va_verified_frames"], 3);
            if compact {
                assert_eq!(replies[1]["mf_compact"], json!({"inputs":4,"readback":[32,32]}));
            } else {
                assert!(replies[1].get("mf_compact").is_none());
            }
            assert_eq!(replies[3]["packets"][0]["pts"], 0);
            assert_eq!(replies[3]["packets"][0]["key"], true);
            assert_eq!(replies[4]["op"], "encode.flushed");
            assert_eq!(replies[4]["frames"], 1);
        } else {
            assert_eq!(replies.len(), 2, "{replies:?}");
            assert_eq!(replies[1]["code"], "unsupported");
            assert!(replies[1]["message"].as_str().unwrap().contains("NV12 samples"), "{replies:?}");
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}
