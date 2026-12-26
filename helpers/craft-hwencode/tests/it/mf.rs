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
    let mut exchange = vec![0u8; 65536];
    // Only two spans in the second slot are valid. Copying the entire slot
    // instead of patching the retained movie picture poisons its exterior.
    exchange[32768..57344].fill(235);
    exchange[32768..32770].copy_from_slice(&[55, 56]);
    exchange[49152..49154].copy_from_slice(&[95, 160]);
    std::fs::write(&frames, exchange).unwrap();
    for (mode, accepted, compact, count) in [
        ("vbr", true, false, 1),
        ("vbr", true, false, 3),
        ("cbr", false, false, 1),
        ("vbr", true, true, 1),
        ("cbr", false, true, 1),
        ("vbr", true, true, 39),
        ("vbr", true, true, 40),
        ("vbr", true, true, 41),
        ("b1", true, false, 1),
        ("b1-ignored", false, false, 1),
    ] {
        let reorder = mode.starts_with("b1");
        let patch = count == 3;
        let keyint = if mode == "b1-ignored" { 31 } else if patch { 32 } else { 30 };
        let mut slots = vec![json!({"in":{"offset":0,"len":24576},"out":{"offset":24576,"len":4096}})];
        if patch {
            slots.push(json!({"in":{"offset":32768,"len":24576},"out":{"offset":57344,"len":4096}}));
        }
        let mut child = Command::new(env!("CARGO_BIN_EXE_hwencode-provider"))
            .arg("--effectcraft-helper")
            .args(compact.then_some(if count > 1 { "--mf-hold=40" } else { "--mf-compact" }))
            .args(reorder.then_some("--mf-b1"))
            .env("EFFECTCRAFT_HW_PROVIDER", "mf")
            .env("EFFECTCRAFT_HW_FFMPEG", &peer)
            .env("EFFECTCRAFT_HW_RATE", if reorder { "vbr" } else { mode })
            .env_remove("EFFECTCRAFT_HW_BFRAMES")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut requests = Vec::new();
        for request in [
            json!({"op":"hello","version":1,"video":1,"frames":frames}),
            json!({"op":"encode.open","job":1,"device":"mf","codec":"h264","profile":"high",
                    "width":128,"height":128,"rate":[30,1],"bitrate_kbps":1024,"keyint":keyint,
                    "colour":{"primaries":1,"transfer":1,"matrix":1,"range":"limited"},
                    "slots":slots}),
            json!({"op":"encode.surface","job":1,"slot":0,"frame":0,"layout":"nv12"}),
        ] {
            writeln!(requests, "{request}").unwrap();
        }
        for frame in 1..count {
            let request = if patch && frame == 1 {
                json!({"op":"encode.surface_patch","job":1,"slot":1,"frame":1,"previous":0,"spans":[[0,2],[16384,16386]]})
            } else if !patch && frame == 2 {
                json!({"op":"encode.surface","job":1,"slot":0,"frame":frame,"layout":"nv12"})
            } else {
                json!({"op":"encode.repeat_surface","job":1,"slot":0,"frame":frame,"previous":frame-1})
            };
            writeln!(requests, "{request}").unwrap();
        }
        let offset = if patch { 61440 } else { 28672 };
        let flush = json!({"op":"encode.flush","job":1,"out":{"offset":offset,"len":4096}});
        writeln!(requests, "{flush}").unwrap();
        writeln!(requests, "{}", json!({"op":"shutdown"})).unwrap();
        // Drain responses while sending. A full movie can exceed the
        // capacity of both anonymous pipes on Windows.
        let mut input = child.stdin.take().unwrap();
        let writer = std::thread::spawn(move || input.write_all(&requests));
        let output = child.wait_with_output().unwrap();
        writer.join().unwrap().unwrap();
        assert!(output.status.success());
        let replies: Vec<Value> =
            std::str::from_utf8(&output.stdout).unwrap().lines().map(|line| serde_json::from_str(line.strip_prefix("@ec-helper ").unwrap()).unwrap()).collect();
        let caps = replies[0]["video"]["devices"][0]["encode"].as_array().unwrap();
        assert!(!caps.is_empty() && caps.iter().all(|c| c["bit_depths"] == json!([8]) && c["rate_control"] == json!(["bitrate"])));
        if reorder {
            assert!(caps.iter().all(|c| c["codec"] == "h264"));
        }
        if accepted {
            assert_eq!(replies[1]["op"], "encode.opened", "{replies:?}");
            assert_eq!(replies[1]["surface_patch_v1"] == true, !reorder && (count == 1 || patch));
            if reorder {
                assert_eq!(replies[1]["mf_b_pts"], 1);
                let samples = replies[1]["b1_probe"].as_array().unwrap();
                assert_eq!(samples.len(), 4);
                for (row, (pts, dts)) in samples.iter().zip([(0, -1), (2, 0), (1, 1), (3, 2)]) {
                    assert_eq!(row[0], pts);
                    assert_eq!(row[1], dts);
                    assert!(!row[2].as_str().unwrap().is_empty());
                }
                assert_eq!(replies[1]["probe_inputs"], replies[1]["probe_frames"]);
                assert_eq!(replies[1]["d3d11va_verified_frames"], 4);
                assert_eq!(replies[1]["reorder"], 1);
                assert_eq!(replies[3]["packets"][0]["dts"], -1);
            } else {
                assert!(replies[1].get("mf_b_pts").is_none());
                assert!(replies[1].get("b1_probe").is_none());
                assert_eq!(replies[1]["d3d11va_verified_frames"], 3);
            }
            if patch {
                assert_eq!(replies[5]["packets"].as_array().unwrap().len(), count);
                assert_eq!(replies[6]["op"], "encode.flushed");
                assert_eq!(replies[6]["frames"], count);
                continue;
            }
            if count > 1 {
                assert_eq!(replies[1]["mf_compact"], json!({"inputs":4,"readback":[32,32],"hold_frames":40}));
                if count != 40 {
                    let last = replies.last().unwrap();
                    assert_eq!(last["op"], "error");
                    assert_eq!(last["code"], "encoder");
                    assert_eq!(last["frame"], if count < 40 { Value::Null } else { json!(40) });
                    assert!(replies.iter().all(|r| r["op"] != "encode.flushed"));
                    continue;
                }
                let packets: Vec<_> = replies[2..=count + 2].iter().flat_map(|r| r["packets"].as_array().unwrap()).collect();
                assert_eq!(packets.len(), count);
                for (index, packet) in packets.iter().enumerate() {
                    assert_eq!(packet["pts"], index);
                    assert_eq!(packet["dts"], index);
                    assert_eq!(packet["key"], index % 30 == 0);
                }
                assert_eq!(replies[count + 3]["op"], "encode.flushed");
                assert_eq!(replies[count + 3]["frames"], count);
                continue;
            }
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
            let reason = if reorder { "no reordered B picture" } else { "NV12 samples" };
            assert!(replies[1]["message"].as_str().unwrap().contains(reason), "{replies:?}");
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}
