//! The video helper protocol end to end: a stand-in helper and the gate tests. The stand-in is
//! this binary again, started with `--effectcraft-helper` and `EC_FAKE_VIDEO=<scenario>`; it
//! "encodes" with a delay of one frame and answers each frame with a packet that holds the first
//! sample of each plane of the picture it read. Main10 and surface requests echo every byte.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use effectcraft_helper_host::blocklist;
use effectcraft_helper_host::protocol::HELPER_ARG;
use effectcraft_helper_host::video::client::{EncodeParams, EncodedPacket, Options, Picture, VideoError, VideoHelper};
use effectcraft_helper_host::video::wire::{
    Codec, Colour, ColourRange, Device, EncodeCaps, ErrorCode, MAGIC, MAX_LINE, PacketRef, Plane, Region, Slot, SurfaceLayout, VideoHello, VideoReply,
    VideoRequest,
};

use super::check;

const SCENARIO: &str = "EC_FAKE_VIDEO";
const WIDTH: u32 = 128;
const HEIGHT: u32 = 64;
const TEN_SIZE: [u32; 2] = [130, 66];

pub fn is_fake() -> bool {
    std::env::var_os(SCENARIO).is_some()
}

fn say(r: &VideoReply) {
    if let Ok(json) = serde_json::to_string(r) {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{MAGIC}{json}");
        let _ = out.flush();
    }
}

// The capped stand-in returns one delayed eight-byte sample per picture.
fn capped_receipt(job: u64, flushed: bool) {
    let mut reply = serde_json::json!({
        "op": if flushed { "encode.flushed" } else { "encode.opened" },
        "job":job, "hardware":true, "vt_quality_permille":825,
        "vt_quality_f64_bits":0.825_f64.to_bits(), "vt_average_bps":0,
        "vt_rate_v1":{
            "codec":"h264", "profile":"high", "bit_depth":8, "width":WIDTH, "height":HEIGHT,
            "rate":[30,1], "keyint":30, "vt_quality_permille":825, "data_rate_limits":[1000,1]
        }
    });
    if flushed {
        reply["vt_frames"] = 6.into();
        reply["vt_video_bytes"] = 48.into();
    } else {
        reply["codec_config"] = "AQID".into();
        reply["delay"] = 1.into();
        reply["reorder"] = 0.into();
    }
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{MAGIC}{reply}");
    let _ = out.flush();
}

/// What the stand-in remembers between requests.
struct Fake {
    scenario: String,
    file: Option<File>,
    slots: Vec<Slot>,
    held: Option<(u64, Vec<u8>)>,
    /// In two-slot scenarios the reply to an even frame waits for the next frame's request, so
    /// the host gets no further unless it has two frames in flight.
    unsent: Option<VideoReply>,
}

impl Fake {
    fn is(&self, name: &str) -> bool {
        self.scenario == name
    }

    fn paired(&self) -> bool {
        matches!(self.scenario.as_str(), "bounded" | "wire_limit" | "main10" | "nv12" | "p010le" | "vt_sparse" | "patch" | "planar_repeat")
    }

    fn read_byte(&mut self, at: u64) -> u8 {
        let mut b = [0u8];
        if let Some(f) = self.file.as_mut() {
            let _ = f.seek(SeekFrom::Start(at)).and_then(|_| f.read_exact(&mut b));
        }
        b[0]
    }

    fn write(&mut self, at: u64, bytes: &[u8]) {
        if let Some(f) = self.file.as_mut() {
            let _ = f.seek(SeekFrom::Start(at)).and_then(|_| f.write_all(bytes));
        }
    }

    fn hello(&mut self, frames: &str) {
        println!("driver chatter that is not a protocol line");
        eprintln!("driver chatter on stderr");
        self.file = OpenOptions::new().read(true).write(true).open(frames).ok();
        let caps = EncodeCaps {
            codec: "h264".into(),
            profiles: vec!["high".into()],
            bit_depths: vec![8],
            min_size: [64, 64],
            max_size: if self.is("huge_caps") { [u32::MAX, u32::MAX] } else { [4096, 4096] },
            rate_control: vec!["bitrate".into()],
            surface_formats: vec![],
            repeat_surface: false,
        };
        let nv12 = EncodeCaps { surface_formats: vec!["nv12".into()], ..caps.clone() };
        let encode = match self.scenario.as_str() {
            "wire_limit" => vec![EncodeCaps { profiles: vec![wire_limit_profile()], ..caps }],
            "vt_capped" => vec![EncodeCaps { min_size: [WIDTH, HEIGHT], max_size: [WIDTH, HEIGHT], rate_control: vec!["vt_quality_permille".into()], ..caps }],
            "nv12" | "vt_sparse" | "vt_resident" | "patch" | "planar_repeat" => vec![caps, EncodeCaps { repeat_surface: true, ..nv12 }],
            "surface_refused" => vec![nv12],
            "p010le" => {
                vec![EncodeCaps {
                    codec: "hevc".into(),
                    profiles: vec!["main10".into()],
                    bit_depths: vec![10],
                    surface_formats: vec!["p010le".into()],
                    repeat_surface: true,
                    ..caps
                }]
            }
            "split_surface" => vec![
                EncodeCaps { codec: "hevc".into(), ..nv12.clone() },
                EncodeCaps { profiles: vec!["main".into()], ..nv12.clone() },
                EncodeCaps { bit_depths: vec![10], ..nv12.clone() },
                EncodeCaps { max_size: [64, 64], ..nv12.clone() },
                EncodeCaps { rate_control: vec!["vt_quality_permille".into()], ..nv12 },
                EncodeCaps { surface_formats: vec!["future".into(), "p010le".into()], ..caps },
            ],
            "main10" => vec![EncodeCaps { codec: "hevc".into(), profiles: vec!["main10".into()], bit_depths: vec![10], ..caps }],
            "split_main10" => vec![
                EncodeCaps { codec: "hevc".into(), profiles: vec!["main10".into()], ..caps.clone() },
                EncodeCaps { codec: "hevc".into(), profiles: vec!["main".into()], bit_depths: vec![10], ..caps.clone() },
                EncodeCaps { profiles: vec!["main10".into()], bit_depths: vec![8, 10], ..caps },
            ],
            name if name.starts_with("cqp") => {
                vec![EncodeCaps { codec: "hevc".into(), profiles: vec!["main".into()], rate_control: vec!["hevc_cqp".into()], ..caps }]
            }
            "vt_quality" => vec![EncodeCaps { rate_control: vec!["vt_quality_permille".into()], ..caps }],
            "split_caps" => vec![
                EncodeCaps { bit_depths: vec![10], ..caps.clone() },
                EncodeCaps { profiles: vec!["main".into()], ..caps.clone() },
                EncodeCaps { rate_control: vec!["cq".into()], ..caps.clone() },
                EncodeCaps { rate_control: vec![], ..caps },
            ],
            "second_caps" => vec![EncodeCaps { max_size: [64, 64], ..caps.clone() }, caps],
            _ => vec![caps],
        };
        let driver = if self.is("new_driver") { "2.0" } else { "1.0" };
        let (id, api) = if self.is("vt_single") || self.is("vt_capped") {
            ("vt:0", "VideoToolbox")
        } else if self.is("vt_sparse") || self.is("vt_resident") {
            ("videotoolbox:0", "VideoToolbox")
        } else if self.is("patch") || self.is("planar_repeat") {
            ("qsv", "qsv")
        } else if self.scenario.starts_with("drain_") || self.scenario.starts_with("cqp_") {
            ("nvenc", "nvenc")
        } else {
            ("nvenc:0", "nvenc")
        };
        let device = Device { id: id.into(), name: "Fake GPU".into(), api: api.into(), driver: driver.into(), encode, decode: vec![] };
        let mut devices = vec![device.clone()];
        if self.is("two_devices") {
            devices.push(Device { id: "nvenc:1".into(), ..device });
        }
        let (video_version, app_min) = match self.scenario.as_str() {
            "hello_video_v2" => (2, "0.0.1"),
            "hello_old_app" => (1, "99.0.0"),
            _ => (1, "0.0.1"),
        };
        let video = (!self.is("hello_no_video")).then_some(VideoHello { version: video_version, app_min: app_min.into(), devices });
        let version = if self.is("new_helper") { "0.2.0" } else { "0.1.0" };
        say(&VideoReply::Hello { version: 1, name: "Fake video".into(), helper_version: version.into(), loads: vec![], video });
    }

    fn read_main10(&mut self, slot: u32, planes: [Plane; 3]) -> Option<Vec<u8>> {
        let input = self.slots.get(slot as usize)?.input;
        let [w, h] = TEN_SIZE;
        let mut at = input.offset;
        for (plane, size) in planes.into_iter().zip([[w, h], [w / 2, h / 2], [w / 2, h / 2]]) {
            let stride = size[0] * 2;
            let len = u64::from(stride) * u64::from(size[1]);
            if plane.size != size || plane.stride != stride || plane.len != len || plane.offset != at {
                return None;
            }
            at += len;
        }
        if at != input.end()? {
            return None;
        }
        // The same bytes fit both layouts. A P010 surface sent as a planar frame
        // would otherwise pass an echo test despite using the wrong operation.
        let bytes = self.read_input(input)?;
        bytes.iter().skip(1).step_by(2).all(|high| *high < 4).then_some(bytes)
    }

    fn read_input(&mut self, input: Region) -> Option<Vec<u8>> {
        let mut bytes = vec![0; input.len as usize];
        let file = self.file.as_mut()?;
        file.seek(SeekFrom::Start(input.offset)).ok()?;
        file.read_exact(&mut bytes).ok()?;
        Some(bytes)
    }

    fn frame(&mut self, job: u64, frame: u64, slot: u32, planes: [Plane; 3]) {
        match (self.scenario.as_str(), frame) {
            ("crash_on_frame_2", 2) => std::process::exit(1),
            ("hang_on_frame_1", 1) => loop {
                std::thread::sleep(Duration::from_secs(60));
            },
            ("too_large", 1) => return say(&VideoReply::Error { job, frame: Some(frame), code: ErrorCode::PacketTooLarge, message: "does not fit".into() }),
            ("device_lost", 1) => return say(&VideoReply::Error { job, frame: Some(frame), code: ErrorCode::DeviceLost, message: "gone".into() }),
            ("holds_too_many", _) => return say(&VideoReply::EncodePackets { job, frame: Some(frame), packets: vec![] }),
            ("wrong_order", 0) => return say(&VideoReply::EncodePackets { job, frame: Some(5), packets: vec![] }),
            ("never_issued", 0) => return say(&VideoReply::EncodePackets { job: 9999, frame: Some(0), packets: vec![] }),
            ("slow", _) => std::thread::sleep(Duration::from_millis(100)),
            _ => {}
        }
        let mine = if self.is("main10") || self.is("p010le") {
            let Some(bytes) = self.read_main10(slot, planes) else {
                return say(&VideoReply::Error { job, frame: Some(frame), code: ErrorCode::Encoder, message: "bad Main10 layout".into() });
            };
            bytes
        } else {
            let first = planes.map(|p| self.read_byte(p.offset));
            vec![0, 0, 0, 4, frame as u8, first[0], first[1], first[2]]
        };
        self.answer(job, frame, slot, mine);
    }

    fn surface(&mut self, job: u64, frame: u64, slot: u32, layout: SurfaceLayout) {
        if self.is("surface_refused") {
            return say(&VideoReply::Error { job, frame: Some(frame), code: ErrorCode::DeviceLost, message: "surface lost".into() });
        }
        let valid = matches!(
            (self.scenario.as_str(), layout),
            ("nv12" | "vt_sparse" | "vt_resident" | "patch" | "planar_repeat", SurfaceLayout::Nv12) | ("p010le", SurfaceLayout::P010le)
        );
        let input = self.slots.get(slot as usize).map(|s| s.input);
        let Some(bytes) = input.filter(|_| valid).and_then(|region| self.read_input(region)) else {
            return say(&VideoReply::Error { job, frame: Some(frame), code: ErrorCode::Encoder, message: "bad surface request".into() });
        };
        if layout == SurfaceLayout::P010le && bytes.iter().step_by(2).any(|low| low & 63 != 0) {
            return say(&VideoReply::Error { job, frame: Some(frame), code: ErrorCode::Encoder, message: "bad P010 padding".into() });
        }
        if self.is("vt_resident") {
            let mut expected = vec![128; SPARSE_PIXELS * 3 / 2];
            expected[..SPARSE_PIXELS].fill(16);
            if frame == 3 {
                *expected.last_mut().unwrap() = 129;
            }
            assert_eq!(bytes.len(), expected.len());
            assert!(bytes == expected);
            return self.answer(job, frame, slot, vec![frame as u8]);
        }
        if self.is("vt_sparse") {
            // The whole input exceeds one output slot. Compare it here and
            // delay just a frame marker so the normal packet rules still apply.
            if bytes != sparse_frame(frame as usize) {
                return say(&VideoReply::Error { job, frame: Some(frame), code: ErrorCode::Encoder, message: "stale VT slot bytes".into() });
            }
            return self.answer(job, frame, slot, vec![frame as u8]);
        }
        self.answer(job, frame, slot, bytes);
    }

    fn answer(&mut self, job: u64, frame: u64, slot: u32, mine: Vec<u8>) {
        let Some(out) = self.slots.get(slot as usize).map(|s| s.out) else { return };
        let mut packets = vec![];
        if let Some((pts, bytes)) = self.held.replace((frame, mine)) {
            let offset = if self.is("oob_packet") { out.len + 1 } else { 0 };
            self.write(out.offset, &bytes);
            let key = pts == 0 || (self.is("patch") && pts.is_multiple_of(2));
            packets.push(PacketRef { offset, len: bytes.len() as u64, pts: pts as i64, dts: pts as i64, key });
        }
        if self.is("roi_delayed") && frame == 1 {
            // The first packet belongs to frame zero, not this ack.
            let mut reply = serde_json::json!({"op":"encode.packets","job":job,"frame":frame,"packets":packets});
            reply["packets"][0]["roi_readback"] = serde_json::json!({"frame":0,"applied":true});
            println!("{MAGIC}{reply}");
            std::io::stdout().flush().unwrap();
            return;
        }
        let reply = VideoReply::EncodePackets { job, frame: Some(frame), packets };
        if self.paired() && frame.is_multiple_of(2) {
            self.unsent = Some(reply);
            return;
        }
        if let Some(earlier) = self.unsent.take() {
            say(&earlier);
        }
        say(&reply);
    }

    fn flush(&mut self, job: u64, out: Region) {
        if self.scenario.starts_with("drain_") {
            let end = self.slots.last().unwrap().out.end().unwrap();
            let reused = self.is("drain_reuse") || self.is("drain_extend");
            assert_eq!(out.offset, if reused { 0 } else { end });
            assert_eq!(out.len, (2 + u64::from(self.is("drain_extend"))) * self.slots[0].out.len);
            assert_eq!(self.file.as_ref().unwrap().metadata().unwrap().len(), end.max(out.end().unwrap()));
        }
        let slow = self.is("slow_flush");
        if slow {
            std::thread::sleep(Duration::from_millis(300));
        }
        let mut packets = vec![];
        if let Some((pts, bytes)) = self.held.take() {
            let offset = match self.scenario.as_str() {
                "drain_reuse" => self.slots[0].out.offset,
                "drain_extend" => out.len - bytes.len() as u64,
                _ => 0,
            };
            self.write(out.offset + offset, &bytes);
            let key = pts == 0 || (self.is("patch") && pts.is_multiple_of(2));
            packets.push(PacketRef { offset, len: bytes.len() as u64, pts: pts as i64, dts: pts as i64, key });
        }
        let frames = packets.first().map(|p| p.pts + 1).unwrap_or_default();
        if self.is("roi_drain") {
            let reply = serde_json::json!({"op":"encode.packets","job":job,"frame":null,"packets":packets,"applied_roi":true});
            println!("{MAGIC}{reply}");
            std::io::stdout().flush().unwrap();
            return;
        }
        say(&VideoReply::EncodePackets { job, frame: None, packets: packets.clone() });
        if self.is("roi_flushed") {
            let reply = serde_json::json!({"op":"encode.flushed","job":job,"qp_map_readback":{"frames":frames}});
            println!("{MAGIC}{reply}");
            std::io::stdout().flush().unwrap();
            return;
        }
        if self.is("double_batch") {
            say(&VideoReply::EncodePackets { job, frame: None, packets });
        }
        if slow {
            std::thread::sleep(Duration::from_millis(300));
        }
        if self.is("patch") {
            let reply = serde_json::json!({
                "op":"encode.flushed","job":job,"frames":frames,
                "amf_qsv_overlap_v1":{"ready":0,"ahead":2,"dependent":7,"fallback":0,"wait_ns":200}
            });
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "{MAGIC}{reply}");
            let _ = out.flush();
        } else if self.is("vt_capped") {
            capped_receipt(job, true);
        } else if self.is("vt_sparse") || self.is("vt_resident") {
            // Both scripts import one planar picture. Sparse sends one
            // explicit repeat and resident proves three identical surfaces.
            let fresh = if self.is("vt_sparse") { 9 } else { 4 };
            let len = SPARSE_PIXELS * 3 / 2;
            let reply = serde_json::json!({
                "op":"encode.flushed", "job":job, "vt_frames":frames,
                "vt_import_v1":{"slot_bytes":fresh * len, "scratch_bytes":len / 3, "repacked_bytes":len / 3, "fill_ns":7},
                "vt_queue_v1":{
                    "auto":false, "cap":1, "target":1, "trial":false, "peak":1,
                    "forced":0, "forced_ns":0, "submit_ns":0, "pool_prefix":0, "pool_full":0, "pool_ns":0,
                    "tail":1, "drain_ns":0, "windows":0, "sampled_depth":0, "sampled_mfps":0, "baseline_mfps":0
                }
            });
            println!("{MAGIC}{reply}");
            std::io::stdout().flush().unwrap();
        } else {
            say(&VideoReply::EncodeFlushed { job });
        }
    }

    fn handle(&mut self, request: VideoRequest) -> bool {
        match request {
            VideoRequest::Hello { frames, .. } => self.hello(&frames),
            VideoRequest::EncodeOpen(open) if self.scenario.starts_with("drain_") => {
                self.slots = open.slots;
                let mut reply = serde_json::json!({
                    "op":"encode.opened", "job":open.job, "codec_config":"AQID", "delay":1, "reorder":0, "hardware":true,
                    "provider":"nvenc", "profile":open.profile, "bit_depth":open.bit_depth, "probe_frames":4,
                    "live_probe":{"kind":"forced_idr","codec":open.codec,"width":open.width,"height":open.height,
                                  "rate":open.rate,"keyint":open.keyint,"checked_packets":3},
                    "requested_rate":{"mode":"cbr","average_kbps":5000,"peak_kbps":5000,"buffer_kbits":5000,"driver_readback":false}
                });
                if !self.is("drain_legacy") {
                    let excess = u64::from(self.is("drain_wrong_len"));
                    reply["flush_reuse_bytes"] = serde_json::json!(2 * self.slots[0].out.len + excess);
                }
                if self.is("drain_stale_probe") {
                    reply["live_probe"]["width"] = serde_json::json!(open.width + 2);
                }
                if self.is("drain_extend") {
                    reply["delay"] = serde_json::json!(2);
                    reply["probe_frames"] = serde_json::json!(5);
                    reply["flush_reuse_bytes"] = serde_json::json!(3 * self.slots[0].out.len);
                }
                if self.is("drain_changed_delay") {
                    reply["delay"] = serde_json::json!(2);
                }
                let mut out = std::io::stdout().lock();
                let _ = writeln!(out, "{MAGIC}{reply}");
                let _ = out.flush();
            }
            VideoRequest::EncodeOpen(open) if self.scenario.starts_with("cqp") => {
                // Opaque synthetic config and probe bytes. Echo the actual wire
                // values so a lost QP or a leaked bitrate fails negotiation.
                let mut reply = serde_json::json!({
                    "op":"encode.opened", "job":open.job, "codec_config":"AQID", "delay":1, "reorder":0, "hardware":true,
                    "provider":"nvenc", "profile":open.profile, "bit_depth":open.bit_depth, "probe_frames":11,
                    "requested_rate":{"mode":"cqp", "hevc_cqp":open.hevc_cqp, "average_kbps":open.bitrate_kbps,
                                      "peak_kbps":0, "buffer_kbits":0, "driver_readback":false},
                    "cqp_probe":["AQ==","Ag==","Aw=="]
                });
                if self.scenario.starts_with("cqp_") {
                    reply["probe_frames"] = 4.into();
                    reply["live_probe"] = serde_json::json!({
                        "kind":"forced_idr","codec":open.codec,"width":open.width,"height":open.height,
                        "rate":open.rate,"keyint":open.keyint,"checked_packets":3
                    });
                    match self.scenario.as_str() {
                        "cqp_missing" => reply["live_probe"] = serde_json::Value::Null,
                        "cqp_stale" => reply["live_probe"]["rate"] = serde_json::json!([24, 1]),
                        "cqp_short" => reply["live_probe"]["checked_packets"] = 2.into(),
                        "cqp_delay" => reply["probe_frames"] = 5.into(),
                        "cqp_preset" => reply["requested_mode"] = "speed-cqp".into(),
                        "cqp_roi" => reply["applied_roi"] = true.into(),
                        _ => {}
                    }
                }
                let mut out = std::io::stdout().lock();
                let _ = writeln!(out, "{MAGIC}{reply}");
                let _ = out.flush();
            }
            VideoRequest::EncodeOpen(open) if self.scenario.starts_with("malformed_") => {
                let mut bytes = format!(r#"{MAGIC}{{"op":"encode.opened","job":{},"codec_config":"AQID","delay":1,"extra":""#, open.job).into_bytes();
                match self.scenario.as_str() {
                    "malformed_utf8" => bytes.push(0xff),
                    "malformed_oversize" => {
                        let _ = std::io::stdout().lock().write_all(&vec![b'x'; MAX_LINE + 1]);
                    }
                    "malformed_eof" => {}
                    _ => unreachable!(),
                }
                bytes.extend_from_slice(b"\"}");
                if !self.is("malformed_eof") {
                    bytes.push(b'\n');
                }
                let mut out = std::io::stdout().lock();
                let _ = out.write_all(&bytes);
                let _ = out.flush();
                return false;
            }
            VideoRequest::EncodeOpen(_) if self.is("crash_at_open") => std::process::exit(3),
            VideoRequest::EncodeOpen(open) if self.is("busy") => {
                say(&VideoReply::Error { job: open.job, frame: None, code: ErrorCode::OutOfMemory, message: "busy".into() });
            }
            VideoRequest::EncodeOpen(open) if self.is("open_unsupported") => {
                say(&VideoReply::Error { job: open.job, frame: None, code: ErrorCode::Unsupported, message: "no".into() });
            }
            VideoRequest::EncodeOpen(open)
                if (self.is("main10") || self.is("p010le"))
                    && (open.codec != Codec::Hevc || open.profile != "main10" || open.bit_depth != 10 || [open.width, open.height] != TEN_SIZE) =>
            {
                say(&VideoReply::Error { job: open.job, frame: None, code: ErrorCode::Encoder, message: "wrong Main10 request".into() });
            }
            VideoRequest::EncodeOpen(open) if self.paired() && (open.slots.len() != 2 || !self.slots.is_empty()) => {
                say(&VideoReply::Error { job: open.job, frame: None, code: ErrorCode::Encoder, message: "wrong slot count or previous job still open".into() });
            }
            VideoRequest::EncodeOpen(open) if (self.is("vt_single") || self.is("vt_resident")) && (open.slots.len() != 1 || !self.slots.is_empty()) => {
                say(&VideoReply::Error { job: open.job, frame: None, code: ErrorCode::Encoder, message: "expected one fresh VT slot".into() });
            }
            VideoRequest::EncodeOpen(open) if self.is("vt_capped") => {
                if open.slots.len() != 2 || open.slots.iter().any(|slot| slot.out.len != 1000) {
                    return false;
                }
                self.slots = open.slots;
                capped_receipt(open.job, false);
            }
            VideoRequest::EncodeOpen(open) if self.is("patch") || self.is("planar_repeat") => {
                self.slots = open.slots;
                let mut reply = serde_json::json!({
                    "op":"encode.opened","job":open.job,"codec_config":"AQID","delay":1,"reorder":0,"hardware":true,
                    "provider":"qsv","profile":"high","bit_depth":8,"probe_frames":4,"requested_mode":"lp7-vbr","surface_patch_v1":true,
                    "live_probe":{"kind":"forced_idr","codec":"h264","width":open.width,"height":open.height,"rate":open.rate,"keyint":open.keyint,"checked_packets":3},
                    "requested_rate":{"mode":"vbr","average_kbps":5000,"peak_kbps":10000,"buffer_kbits":10000,"driver_readback":false}
                });
                if self.is("planar_repeat") {
                    reply.as_object_mut().unwrap().remove("requested_mode");
                    reply["planar_repeat_v1"] = serde_json::json!(true);
                } else {
                    let refused = serde_json::json!({"status":"refused","reason":"no_regional_readback"});
                    reply["picture_capabilities_v1"] = serde_json::json!({
                        "repeat_surface":{"status":"supported"}, "surface_patch":{"status":"supported"},
                        "planar_repeat":{"status":"refused","reason":"transport_unavailable"},
                        "roi":refused, "qp_map":refused, "picture_qp":refused
                    });
                }
                let mut out = std::io::stdout().lock();
                let _ = writeln!(out, "{MAGIC}{reply}");
                let _ = out.flush();
            }
            VideoRequest::EncodeOpen(open) => {
                self.slots = open.slots;
                self.held = None;
                self.unsent = None;
                say(&VideoReply::EncodeOpened {
                    job: open.job,
                    codec_config: "AQID".into(),
                    delay: 1,
                    reorder: Some(0),
                    hardware: self.is("vt_quality") || self.is("vt_single") || self.is("vt_sparse") || self.is("vt_resident"),
                    vt_quality_permille: open.vt_quality_permille,
                });
            }
            VideoRequest::EncodeFrame { job, frame, slot, planes } => self.frame(job, frame, slot, planes),
            VideoRequest::EncodeSurface { job, frame, slot, layout } => self.surface(job, frame, slot, layout),
            VideoRequest::SurfacePatch { job, frame, slot, previous, spans } => {
                assert!(self.is("patch"));
                let (index, mut bytes) = self.held.clone().unwrap();
                assert_eq!((previous, frame), (index, index + 1));
                let input = self.slots[slot as usize].input;
                for [lo, hi] in spans {
                    let region = Region { offset: input.offset + u64::from(lo), len: u64::from(hi - lo) };
                    bytes[lo as usize..hi as usize].copy_from_slice(&self.read_input(region).unwrap());
                }
                self.answer(job, frame, slot, bytes);
            }
            VideoRequest::RepeatSurface { job, frame, slot, previous } => {
                let (index, bytes) = self.held.clone().expect("expected a retained picture");
                assert_eq!(index, previous);
                assert_eq!(frame, previous + 1);
                self.answer(job, frame, slot, bytes);
            }
            VideoRequest::EncodeFlush { job, out } => self.flush(job, out),
            VideoRequest::Cancel { job } if self.is("cancel_spam") => {
                let started = Instant::now();
                while started.elapsed() < Duration::from_secs(8) {
                    say(&VideoReply::EncodeFlushed { job });
                }
            }
            VideoRequest::Cancel { job } if !self.is("ignore_cancel") => say(&VideoReply::Cancelled { job }),
            VideoRequest::EncodeClose { .. } => self.slots.clear(),
            VideoRequest::Cancel { .. } => {}
            VideoRequest::Shutdown => return false,
        }
        true
    }
}

pub fn serve_fake() -> Result<(), String> {
    let mut fake = Fake { scenario: std::env::var(SCENARIO).unwrap_or_default(), file: None, slots: vec![], held: None, unsent: None };
    for line in std::io::stdin().lock().lines() {
        let line = line.map_err(|e| e.to_string())?;
        let request: VideoRequest = serde_json::from_str(&line).map_err(|e| format!("bad request {line}: {e}"))?;
        if let VideoRequest::EncodeSurface { layout, .. } = &request {
            let raw: serde_json::Value = serde_json::from_str(&line).map_err(|e| e.to_string())?;
            let format = if *layout == SurfaceLayout::Nv12 { "nv12" } else { "p010le" };
            if raw["op"] != "encode.surface" || raw["layout"] != format || raw.get("planes").is_some() {
                return Err("invalid surface wire format".into());
            }
        }
        if !fake.handle(request) {
            break;
        }
    }
    Ok(())
}

/// Makes the host slower than a helper that floods it: each dropped late reply costs 2 ms.
struct SlowOnLateReplies;

impl log::Log for SlowOnLateReplies {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        if record.args().to_string().contains("dropped a late reply") {
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn flush(&self) {}
}

// --- the checks -----------------------------------------------------------------------------

fn options(frame_timeout_ms: u64) -> Options {
    Options { frame_timeout: Duration::from_millis(frame_timeout_ms), load_timeout: Duration::from_secs(20), stop_wait: Duration::from_secs(5) }
}

fn command(exe: &Path, scenario: &str) -> Command {
    let mut cmd = Command::new(exe);
    cmd.arg(HELPER_ARG).env(SCENARIO, scenario);
    cmd
}

/// A helper in `scenario`, with the stop count reset first so that one check's crashes don't
/// count against the next.
fn start(exe: &Path, scenario: &str, frame_timeout_ms: u64) -> Result<VideoHelper<'static>, String> {
    blocklist::clear();
    VideoHelper::start_with(command(exe, scenario), options(frame_timeout_ms))
}

// Escaping doubles the profile on the wire. Leave room for the hello and a
// two-slot open, but not for all eight slot descriptors in a normal open.
fn wire_limit_profile() -> String {
    "\\".repeat((MAX_LINE - 640) / 2)
}

fn params() -> EncodeParams {
    EncodeParams {
        device: "nvenc:0".into(),
        codec: Codec::H264,
        width: WIDTH,
        height: HEIGHT,
        rate: [30, 1],
        bitrate_kbps: 5000,
        vt_quality_permille: None,
        profile: "high".into(),
        keyint: 30,
        colour: Colour { primaries: 1, transfer: 1, matrix: 1, range: ColourRange::Limited },
    }
}

fn picture(frame: u8) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let luma = (WIDTH * HEIGHT) as usize;
    (vec![10 + frame; luma], vec![20 + frame; luma / 4], vec![30 + frame; luma / 4])
}

fn encode(h: &mut VideoHelper, frames: u8) -> Result<Vec<EncodedPacket>, VideoError> {
    let job = h.open_encoder(&params())?.job;
    let mut packets = vec![];
    for f in 0..frames {
        let (y, u, v) = picture(f);
        h.submit(job, &Picture { y: &y, u: &u, v: &v })?;
        packets.extend(h.take_packets(job)?);
    }
    packets.extend(h.finish(job)?);
    Ok(packets)
}

fn expected(frame: u8) -> Vec<u8> {
    vec![0, 0, 0, 4, frame, 10 + frame, 20 + frame, 30 + frame]
}

fn vt_single_slot(h: &mut VideoHelper) -> Result<bool, VideoError> {
    let p = EncodeParams { device: "vt:0".into(), ..params() };
    // The stand-in reports delay one regardless of the launch estimate.
    // One slot, two drain outputs. Even one byte less must close the job.
    let budget = u64::from(WIDTH * HEIGHT * 3 / 2) + (3 << 20);
    if !matches!(h.open_encoder_bounded(&p, budget - 1), Err(VideoError::Job { code: ErrorCode::Unsupported, .. })) {
        return Ok(false);
    }
    let job = h.open_encoder_bounded(&p, budget)?.job;
    vt_delayed_packets(h, job)
}

fn vt_capped_pair(h: &mut VideoHelper) -> Result<bool, VideoError> {
    let point = serde_json::from_value(serde_json::json!({
        "codec":"h264", "profile":"high", "bit_depth":8, "width":WIDTH, "height":HEIGHT,
        "rate":[30,1], "keyint":30, "vt_quality_permille":825, "max_kbps":8, "bitrate_kbps":0, "fallback_kbps":5000
    }))
    .map_err(|e| VideoError::Request(e.to_string()))?;
    // Room for the aligned pair and even the largest supported VT queue,
    // but far less than a single ordinary 1 MiB output slot.
    let job = h.open_vt_encoder_bounded(&point, 40_000)?.job;
    vt_delayed_packets(h, job)
}

fn vt_delayed_packets(h: &mut VideoHelper, job: u64) -> Result<bool, VideoError> {
    for frame in 0..6 {
        let (y, u, v) = picture(frame);
        h.submit(job, &Picture { y: &y, u: &u, v: &v })?;
    }
    let packets = h.finish(job)?;
    Ok(packets.len() == 6 && packets.iter().enumerate().all(|(i, p)| p.pts == i as i64 && p.dts == p.pts && p.key == (i == 0) && p.data == expected(i as u8)))
}

fn bounded_jobs(h: &mut VideoHelper) -> Result<bool, VideoError> {
    // An unaligned input, two output slots and another two outputs for a delay of one.
    let p = EncodeParams { width: 130, height: 66, ..params() };
    let pixels = (p.width * p.height) as usize;
    let input = (pixels as u64 * 3 / 2).next_multiple_of(64);
    let budget = 2 * input + (4 << 20);
    for limit in [0, budget - 1] {
        if !matches!(h.open_encoder_bounded(&p, limit), Err(VideoError::Job { code: ErrorCode::Unsupported, .. })) {
            return Ok(false);
        }
    }
    let job = h.open_encoder_bounded(&p, budget)?.job;
    let words = vec![0; pixels];
    let chroma = &words[..pixels / 4];
    if !matches!(h.submit10(job, &words, chroma, chroma), Err(VideoError::Request(_))) {
        return Ok(false);
    }
    let uv = vec![0; pixels / 4];
    for f in 0..6 {
        h.submit(job, &Picture { y: &vec![f; pixels], u: &uv, v: &uv })?;
    }
    let packets = h.finish(job)?;
    Ok(packets.len() == 6 && packets.iter().enumerate().all(|(i, packet)| packet.data.get(5) == Some(&(i as u8))))
}

fn main10_params() -> EncodeParams {
    let [width, height] = TEN_SIZE;
    EncodeParams { codec: Codec::Hevc, profile: "main10".into(), width, height, ..params() }
}

fn main10_job(h: &mut VideoHelper) -> Result<bool, VideoError> {
    let p = main10_params();
    let pixels = (p.width * p.height) as usize;
    let budget = 2 * (pixels as u64 * 3).next_multiple_of(64) + (4 << 20);
    if !matches!(h.open_encoder_bounded(&p, budget - 1), Err(VideoError::Job { code: ErrorCode::Unsupported, .. })) {
        return Ok(false);
    }
    let job = h.open_encoder_bounded(&p, budget)?.job;
    let eight = vec![0; pixels];
    let uv = &eight[..pixels / 4];
    if !matches!(h.submit(job, &Picture { y: &eight, u: uv, v: uv }), Err(VideoError::Request(_))) {
        return Ok(false);
    }
    let mut expected = vec![];
    for frame in 0..6usize {
        // Distinct ramps change both bytes and exercise the extreme codes.
        let ramp = |n: usize, bias: usize| (0..n).map(|i| ((i + bias + frame) % 1024) as u16).collect::<Vec<_>>();
        let y = ramp(pixels, 0);
        let u = ramp(pixels / 4, 255);
        let mut v = ramp(pixels / 4, 767);
        if frame == 0 {
            if !matches!(h.submit10(job, &y, &u[1..], &v), Err(VideoError::Request(_))) {
                return Ok(false);
            }
            let last = v.len() - 1;
            let good = std::mem::replace(&mut v[last], 1024);
            if !matches!(h.submit10(job, &y, &u, &v), Err(VideoError::Request(_))) {
                return Ok(false);
            }
            v[last] = good;
        }
        if h.no_input_dispatched(job) != (frame == 0) {
            return Ok(false);
        }
        h.submit10(job, &y, &u, &v)?;
        expected.push(y.into_iter().chain(u).chain(v).flat_map(u16::to_le_bytes).collect::<Vec<_>>());
    }
    let packets = h.finish(job)?;
    Ok(packets.len() == expected.len() && packets.iter().zip(expected).enumerate().all(|(i, (packet, bytes))| packet.pts == i as i64 && packet.data == bytes))
}

const SPARSE_PIXELS: usize = 1024 * 768;

fn sparse_frame(frame: usize) -> Vec<u8> {
    let mut picture = vec![128; SPARSE_PIXELS * 3 / 2];
    if matches!(frame, 8 | 9) {
        // The fake withholds frame 8's acknowledgement until it sees
        // frame 9. Identical content alone cannot authorize a repeat.
        picture[..SPARSE_PIXELS].fill(16);
        return picture;
    }
    picture[..SPARSE_PIXELS].fill(16 + (frame % 2) as u8);
    picture[frame * 47_127] = 210;
    picture[SPARSE_PIXELS + frame * 24_037] = 72;
    picture
}

// A one-slot budget forces the normal transport to await an acknowledgement
// before the next surface. A repeated request returns the previous marker.
fn resident_vt(exe: &Path) -> Result<bool, VideoError> {
    blocklist::clear();
    let mut cmd = command(exe, "vt_resident");
    cmd.env("EFFECTCRAFT_VT_SPARSE_INPUT", "1");
    let mut h = VideoHelper::start_with(cmd, options(5_000)).map_err(VideoError::Helper)?;
    let p = EncodeParams { device: "videotoolbox:0".into(), width: 1024, height: 768, ..params() };
    let len = SPARSE_PIXELS * 3 / 2;
    let job = h.open_encoder_bounded(&p, len as u64 + (3 << 20))?.job;
    let mut flat = vec![128; len];
    flat[..SPARSE_PIXELS].fill(16);
    for _ in 0..3 {
        h.submit_surface(job, &flat.clone())?;
    }
    let mut pulse = flat.clone();
    pulse[len - 1] = 129;
    h.submit_surface(job, &pulse)?;
    let data = vec![93; SPARSE_PIXELS];
    let chroma = &data[..SPARSE_PIXELS / 4];
    h.submit(job, &Picture { y: &data, u: chroma, v: chroma })?;
    h.submit_surface(job, &flat)?;
    h.submit_surface(job, &flat)?;
    let packets = h.finish(job)?;
    let markers = [0, 0, 0, 3, 93, 5, 5];
    Ok(h.backpressure(job).is_some_and(|line| line.contains("3 proven VT repeats") && line.contains("4 fresh inputs (1 planar)"))
        && packets.len() == markers.len()
        && packets.iter().zip(markers).enumerate().all(|(i, (p, marker))| p.pts == i as i64 && p.dts == p.pts && p.data.last() == Some(&marker)))
}

fn sparse_vt(exe: &Path) -> Result<bool, VideoError> {
    blocklist::clear();
    let mut cmd = command(exe, "vt_sparse");
    // Match the fake's one-frame queue so both input slots fit the budget.
    cmd.env("EFFECTCRAFT_VT_SPARSE_INPUT", "1").env("EFFECTCRAFT_VT_ASYNC_DEPTH", "1");
    let mut h = VideoHelper::start_with(cmd, options(5_000)).map_err(VideoError::Helper)?;
    let p = EncodeParams { device: "videotoolbox:0".into(), width: 1024, height: 768, ..params() };
    let job = h.open_encoder_bounded(&p, 8 << 20)?.job;
    for frame in 0..10 {
        match frame {
            3 => {
                if !h.repeat_surface(job)? {
                    return Ok(false);
                }
            }
            4 => {
                let data = vec![93; SPARSE_PIXELS];
                let chroma = &data[..SPARSE_PIXELS / 4];
                h.submit(job, &Picture { y: &data, u: chroma, v: chroma })?;
            }
            _ => h.submit_surface(job, &sparse_frame(frame))?,
        }
    }
    let packets = h.finish(job)?;
    let written = h.backpressure(job).and_then(|line| line.split_once("host input ")?.1.split_whitespace().next()?.parse::<usize>().ok());
    Ok(written.is_some_and(|n| n > 0 && n < 7 * SPARSE_PIXELS * 3 / 2)
        && h.backpressure(job).is_some_and(|line| line.contains("host nv12 surface preparation 8/10 inputs"))
        && h.backpressure(job).is_some_and(|line| line.contains(&format!("{} B read from slots", 9 * SPARSE_PIXELS * 3 / 2)))
        && packets.len() == 10
        && packets.iter().enumerate().all(|(i, p)| {
            let marker = match i {
                3 => 2,
                4 => 93,
                _ => i as u8,
            };
            p.pts == i as i64 && p.dts == p.pts && p.data.last() == Some(&marker)
        }))
}

// The fake withholds each even reply until the odd request arrives.
// Neither alternating slot contains a trustworthy complete predecessor.
fn patched_surfaces(h: &mut VideoHelper) -> Result<bool, VideoError> {
    let p = EncodeParams { device: "qsv".into(), width: 256, height: 128, keyint: 2, ..params() };
    let job = h.open_encoder_bounded(&p, 8 << 20)?.job;
    let y = (p.width * p.height) as usize;
    let base = vec![16; y * 3 / 2];
    let mut pulse = base.clone();
    pulse[0] ^= 64;
    pulse[y + 1] ^= 128;
    let dense = vec![222; base.len()];
    let mut tail = dense.clone();
    *tail.last_mut().unwrap() ^= 1;
    h.submit_surface(job, &base)?;
    if !h.supports_surface_patch(job) || h.submit_surface_changes(job, 1, &base, &pulse)?.is_some() {
        return Ok(false);
    }
    for (previous, before, after) in [(0, &base, &pulse), (1, &pulse, &pulse), (2, &pulse, &base)] {
        let Some(written) = h.submit_surface_changes(job, previous, before, after)? else { return Ok(false) };
        if (written == 0) != (before == after) || written >= base.len() as u64 {
            return Ok(false);
        }
    }
    if h.submit_surface_changes(job, 3, &base, &dense)?.is_some() {
        return Ok(false);
    }
    h.submit_surface(job, &dense)?;
    if h.submit_surface_changes(job, 4, &dense, &tail)?.is_none() {
        return Ok(false);
    }
    // Independent mappings can outlive the producer's previous owner.
    // Frame 7 arrives before the ack for 6, frame 8 is a key picture and
    // the next patch must name 8 even though neither repeat wrote a slot.
    for _ in 6..=8 {
        h.submit_surface(job, &pulse.clone())?;
    }
    if h.submit_surface_changes(job, 8, &pulse, &base)?.is_none() {
        return Ok(false);
    }
    let expected = [&base, &pulse, &pulse, &base, &dense, &tail, &pulse, &pulse, &pulse, &base];
    let output = h.finish(job)?;
    Ok(h.backpressure(job).is_some_and(|line| line.contains("2 proven pipe repeats"))
        && h.backpressure(job + 1).is_none()
        && output.len() == expected.len()
        && output.iter().zip(expected).enumerate().all(|(i, (p, data))| p.pts == i as i64 && p.dts == p.pts && p.key == i.is_multiple_of(2) && &p.data == data))
}

fn planar_repeats(h: &mut VideoHelper) -> Result<bool, VideoError> {
    let p = EncodeParams { device: "qsv".into(), ..params() };
    let job = h.open_encoder_bounded(&p, 8 << 20)?.job;
    if !h.supports_planar_repeat(job) || !h.supports_surface_patch(job) || h.repeat_planar(job, 0)? {
        return Ok(false);
    }
    let (y, u, v) = picture(0);
    let full = vec![77; y.len() + u.len() + v.len()];
    h.submit(job, &Picture { y: &y, u: &u, v: &v })?;
    if h.repeat_surface(job)? || h.repeat_planar(job, 1)? || !h.repeat_planar(job, 0)? || !h.repeat_planar(job, 1)? {
        return Ok(false);
    }
    if h.submit_surface_changes(job, 2, &full, &full)?.is_some() {
        return Ok(false);
    }
    h.submit_surface(job, &full)?;
    if h.repeat_planar(job, 3)? || !h.repeat_surface(job)? {
        return Ok(false);
    }
    let (y, u, v) = picture(5);
    h.submit(job, &Picture { y: &y, u: &u, v: &v })?;
    let want = [expected(0), expected(0), expected(0), full.clone(), full, expected(5)];
    let output = h.finish(job)?;
    Ok(output.len() == want.len() && output.iter().zip(want).enumerate().all(|(i, (p, data))| p.pts == i as i64 && p.data == data))
}

fn mixed_surfaces(h: &mut VideoHelper, ten: bool) -> Result<bool, VideoError> {
    let mut p = if ten { main10_params() } else { params() };
    let pixels = (p.width * p.height) as usize;
    let len = if ten { pixels * 3 } else { pixels * 3 / 2 };
    let budget = 2 * (len as u64).next_multiple_of(64) + (4 << 20);
    let transfer = std::mem::replace(&mut p.colour.transfer, 16);
    let planar = h.open_encoder_bounded(&p, budget)?;
    if planar.surface || h.supports_surface_repeat(planar.job) || !matches!(h.submit_surface(planar.job, &vec![0; len]), Err(VideoError::Request(_))) {
        return Ok(false);
    }
    h.cancel(planar.job)?;
    p.colour.transfer = transfer;
    let opened = h.open_encoder_bounded(&p, budget)?;
    let job = opened.job;
    if !opened.surface || !h.supports_surface_repeat(job) || !matches!(h.submit_surface(planar.job, &vec![0; len]), Err(VideoError::Request(_))) {
        return Ok(false);
    }
    if h.repeat_surface(job)? {
        return Ok(false);
    }
    for size in [len - 1, len + 1] {
        if !matches!(h.submit_surface(job, &vec![0; size]), Err(VideoError::Request(_))) {
            return Ok(false);
        }
    }
    if ten {
        let mut invalid = vec![0; len];
        invalid[len - 2] = 0x20; // Last V word, highest forbidden bit.
        if !matches!(h.submit_surface(job, &invalid), Err(VideoError::Request(_))) {
            return Ok(false);
        }
    }

    if !h.no_input_dispatched(job) || h.no_input_dispatched(planar.job) {
        return Ok(false);
    }
    // Every pair must be in flight together. Swap which slot carries a surface,
    // then end on a surface so its packet has to come through the flush region.
    let mut want = Vec::new();
    for frame in 0..6u8 {
        if frame == 1 || frame == 4 {
            if ten {
                let y = vec![u16::from(frame); pixels];
                let u = vec![257; pixels / 4];
                let v = vec![1023; pixels / 4];
                h.submit10(job, &y, &u, &v)?;
                want.push(y.into_iter().chain(u).chain(v).flat_map(u16::to_le_bytes).collect());
            } else {
                let (y, u, v) = picture(frame);
                h.submit(job, &Picture { y: &y, u: &u, v: &v })?;
                want.push(expected(frame));
            }
            if h.repeat_surface(job)? || h.repeat_planar(job, u64::from(frame))? {
                return Ok(false);
            }
        } else {
            let bytes: Vec<u8> = if ten {
                (0..len / 2).flat_map(|i| (((i as u16).wrapping_add(u16::from(frame)) & 1023) << 6).to_le_bytes()).collect()
            } else {
                (0..len).map(|i| (i as u8).wrapping_add(frame)).collect()
            };
            h.submit_surface(job, &bytes)?;
            // The first reply waits for the next request. Dispatch alone commits.
            if h.no_input_dispatched(job) {
                return Ok(false);
            }
            want.push(bytes);
        }
    }
    // Chain repeats across both slots, including a delayed packet at flush.
    for _ in 0..4 {
        if !h.repeat_surface(job)? {
            return Ok(false);
        }
        want.push(want.last().unwrap().clone());
    }
    let packets = h.finish(job)?;
    Ok(packets.len() == want.len()
        && packets
            .iter()
            .zip(want)
            .enumerate()
            .all(|(i, (packet, bytes))| packet.pts == i as i64 && packet.dts == packet.pts && packet.key == (i == 0) && packet.data == bytes))
}

fn planar_only(h: &mut VideoHelper) -> Result<bool, VideoError> {
    let opened = h.open_encoder(&params())?;
    let (y, u, v) = picture(0);
    if opened.surface || !matches!(h.submit_surface(opened.job, &vec![0; y.len() + u.len() + v.len()]), Err(VideoError::Request(_))) {
        return Ok(false);
    }
    h.submit(opened.job, &Picture { y: &y, u: &u, v: &v })?;
    let packets = h.finish(opened.job)?;
    Ok(matches!(packets.as_slice(), [packet] if packet.data == expected(0)))
}

fn surface_refusal(h: &mut VideoHelper) -> Result<bool, VideoError> {
    let job = h.open_encoder(&params())?.job;
    let bytes = vec![0; (WIDTH * HEIGHT * 3 / 2) as usize];
    h.submit_surface(job, &bytes)?;
    if !matches!(h.submit_surface(0, &bytes), Err(VideoError::Request(_))) {
        return Ok(false);
    }
    let error = h.finish(job).err();
    Ok(matches!(error, Some(VideoError::Job { code: ErrorCode::DeviceLost, .. })) && encode(h, 1)?.len() == 1)
}

fn failure(exe: &Path, scenario: &str, frame_timeout_ms: u64) -> Option<(VideoError, bool)> {
    let mut h = start(exe, scenario, frame_timeout_ms).ok()?;
    let e = encode(&mut h, 6).err()?;
    Some((e, h.is_running()))
}

fn check_capabilities(exe: &Path) -> bool {
    let mut all = true;
    // Settings the device can't do are refused before anything is opened.
    let mut h = start(exe, "ok", 20_000).ok();
    let refused: Vec<_> = [(WIDTH + 1, HEIGHT), (32, 32), (8192, 8192)]
        .iter()
        .map(|&(width, height)| h.as_mut().map(|h| h.open_encoder(&EncodeParams { width, height, ..params() })))
        .collect();
    let all_refused = refused.iter().all(|r| matches!(r, Some(Err(VideoError::Job { code: ErrorCode::Unsupported, .. }))));
    let mut other = params();
    other.device = "vaapi:9".into();
    let no_device = h.as_mut().map(|h| h.open_encoder(&other));
    all &= check(
        "video: settings the device can't do are refused and the helper is fine",
        all_refused && matches!(no_device, Some(Err(VideoError::Job { code: ErrorCode::Unsupported, .. }))) && h.as_ref().is_some_and(VideoHelper::is_running),
        refused.len(),
    );
    drop(h);

    let mut h = start(exe, "split_caps", 20_000).ok();
    let split = h.as_mut().and_then(|h| h.open_encoder(&params()).err());
    all &= check("video: one capability must cover the whole request", matches!(split, Some(VideoError::Job { code: ErrorCode::Unsupported, .. })), &split);
    drop(h);

    let mut h = start(exe, "split_main10", 20_000).ok();
    let invalid = [main10_params(), EncodeParams { codec: Codec::H264, ..main10_params() }, EncodeParams { profile: "main".into(), ..main10_params() }];
    let refused = invalid.iter().all(|p| matches!(h.as_mut().map(|h| h.open_encoder(p)), Some(Err(VideoError::Job { code: ErrorCode::Unsupported, .. }))));
    all &= check("video: Main10 requires HEVC, profile and depth in the same capability", refused, refused);
    drop(h);

    let mut h = start(exe, "second_caps", 20_000).ok();
    let invalid = [
        EncodeParams { rate: [0, 1], ..params() },
        EncodeParams { rate: [30, 0], ..params() },
        EncodeParams { keyint: 0, ..params() },
        EncodeParams { bitrate_kbps: 0, ..params() },
        EncodeParams { bitrate_kbps: 0, vt_quality_permille: Some(800), ..params() },
        EncodeParams { profile: "main".into(), ..params() },
        EncodeParams { colour: Colour { range: ColourRange::Full, ..params().colour }, ..params() },
    ];
    let refused = invalid.iter().all(|p| matches!(h.as_mut().map(|h| h.open_encoder(p)), Some(Err(VideoError::Job { code: ErrorCode::Unsupported, .. }))));
    let after = h.as_mut().map(|h| encode(h, 3).map(|p| p.len()));
    all &= check("video: invalid settings leave a later matching capability usable", refused && matches!(after, Some(Ok(3))), &after);
    drop(h);

    for accept in [true, false] {
        let mut h = start(exe, "cqp", 20_000).ok();
        let point = EncodeParams { codec: Codec::Hevc, profile: "main".into(), bitrate_kbps: 0, ..params() };
        let mut seen = false;
        let result = h.as_mut().map(|h| {
            h.open_cqp_encoder_bounded(&point, 22, 16 << 20, |config, samples| {
                seen = config == [1, 2, 3] && samples == &[vec![1], vec![2], vec![3]];
                accept
            })
            .map(|job| job.hardware)
        });
        let outcome = match accept {
            true => matches!(result, Some(Ok(true))),
            false => matches!(result, Some(Err(VideoError::Job { code: ErrorCode::Unsupported, .. }))),
        };
        all &= check("video: a matching CQP echo still requires acceptance of the actual probe", seen && outcome, &result);
    }

    for scenario in ["cqp_live", "cqp_missing", "cqp_stale", "cqp_short", "cqp_delay", "cqp_preset", "cqp_override", "cqp_roi"] {
        let mut cmd = command(exe, scenario);
        cmd.env_remove("EFFECTCRAFT_HW_RATE").env_remove("EFFECTCRAFT_NVENC_TRIAL");
        if scenario == "cqp_override" {
            cmd.env("EFFECTCRAFT_HW_RATE", "vbr");
        }
        let point = EncodeParams { device: "nvenc".into(), codec: Codec::Hevc, profile: "main".into(), bitrate_kbps: 0, ..params() };
        let mut seen = false;
        let result = named(cmd).and_then(|mut h| {
            h.open_cqp_encoder_bounded(&point, 22, 16 << 20, |_, _| {
                seen = true;
                true
            })
            .map(|_| ())
        });
        let ok = if scenario == "cqp_live" {
            seen && result.is_ok()
        } else if scenario == "cqp_roi" {
            !seen && matches!(&result, Err(VideoError::Helper(why)) if why.contains("unnegotiated ROI"))
        } else {
            !seen && matches!(result, Err(VideoError::Job { code: ErrorCode::Unsupported, .. }))
        };
        all &= check("video: only the selected live CQP session reaches sample verification", ok, (scenario, &result));
    }

    let mut h = start(exe, "vt_quality", 20_000).ok();
    let invalid = [
        params(),
        EncodeParams { vt_quality_permille: Some(800), ..params() },
        EncodeParams { bitrate_kbps: 0, vt_quality_permille: Some(0), ..params() },
        EncodeParams { bitrate_kbps: 0, vt_quality_permille: Some(1001), ..params() },
    ];
    let refused = invalid.iter().all(|p| matches!(h.as_mut().map(|h| h.open_encoder(p)), Some(Err(VideoError::Job { code: ErrorCode::Unsupported, .. }))));
    let point = EncodeParams { bitrate_kbps: 0, vt_quality_permille: Some(800), ..params() };
    let opened = h.as_mut().map(|h| h.open_encoder(&point).map(|job| job.hardware));
    all &= check("video: VT quality requires a matching capability and exactly one rate mode", refused && matches!(opened, Some(Ok(true))), &opened);

    all
}

fn named(cmd: Command) -> Result<VideoHelper<'static>, VideoError> {
    VideoHelper::start_adapter(cmd, options(5_000), Instant::now() + Duration::from_secs(20), None)
}

fn probe(exe: &Path, scenario: &str, p: &EncodeParams) -> Result<(), VideoError> {
    let mut cmd = command(exe, scenario);
    cmd.env_remove("EFFECTCRAFT_HW_RATE");
    named(cmd)?.open_encoder_bounded(p, u64::MAX).map(|_| ())
}

fn check_probe_isolation(exe: &Path) -> bool {
    blocklist::clear();
    let mut all = true;
    for _ in 0..blocklist::CRASH_LIMIT {
        let result = probe(exe, "crash_at_open", &params());
        all &= check("video: a crashing probe stops its child", matches!(result, Err(VideoError::Helper(_))), &result);
    }
    let siblings = named(command(exe, "two_devices")).and_then(|mut h| {
        let blocked = h.open_encoder_bounded(&EncodeParams { bitrate_kbps: 9000, ..params() }, u64::MAX);
        if !matches!(blocked, Err(VideoError::DeviceBlocked)) {
            return Ok(false);
        }
        h.open_encoder_bounded(&EncodeParams { device: "nvenc:1".into(), ..params() }, u64::MAX)?;
        Ok(true)
    });
    all &= check("video: a device block covers other plans and leaves sibling devices usable", siblings == Ok(true), &siblings);
    for scenario in ["new_driver", "new_helper"] {
        let result = probe(exe, scenario, &params());
        all &= check("video: a driver or helper upgrade can recover from a probe crash", result.is_ok(), &result);
    }
    blocklist::clear();
    let retry = probe(exe, "ok", &params());
    all &= check("video: retry clears the selected device block", retry.is_ok(), &retry);
    all
}

fn check_malformed_probes(exe: &Path) -> bool {
    blocklist::clear();
    let mut all = true;
    for (scenario, why) in [("malformed_eof", "newline"), ("malformed_utf8", "UTF-8"), ("malformed_oversize", "line limit")] {
        let result = probe(exe, scenario, &params());
        all &= check(
            "video: broken probe framing stops the child before a job is accepted",
            matches!(&result, Err(VideoError::Helper(reason)) if reason.contains(why)),
            (scenario, &result),
        );
    }
    let blocked = probe(exe, "ok", &params());
    let fresh = probe(exe, "new_driver", &params());
    all &= check("video: malformed opens only block the failing driver", blocked == Err(VideoError::DeviceBlocked) && fresh.is_ok(), (&blocked, &fresh));
    blocklist::clear();
    all
}

fn check_probe_refusals(exe: &Path) -> bool {
    blocklist::clear();
    let busy = probe(exe, "busy", &params());
    let fresh = probe(exe, "ok", &params());
    let mut all = check(
        "video: a resource refusal is transient",
        matches!(busy, Err(VideoError::Job { code: ErrorCode::OutOfMemory, .. })) && fresh.is_ok(),
        (&busy, &fresh),
    );
    let first = probe(exe, "open_unsupported", &params());
    let repeat = probe(exe, "ok", &params());
    all &= check(
        "video: success is never reused and an unsupported open suppresses an identical new job",
        matches!(first, Err(VideoError::Job { code: ErrorCode::Unsupported, .. })) && repeat == Err(VideoError::CachedUnsupported),
        (&first, &repeat),
    );
    for (scenario, request) in [
        ("new_driver", params()),
        ("new_helper", params()),
        ("second_caps", params()),
        ("ok", EncodeParams { rate: [30000, 1001], ..params() }),
        ("ok", EncodeParams { bitrate_kbps: 9000, ..params() }),
        ("ok", EncodeParams { width: WIDTH + 2, ..params() }),
    ] {
        let result = probe(exe, scenario, &request);
        all &= check("video: a changed device, capability or plan probes again", result.is_ok(), &result);
    }
    blocklist::clear();
    let retry = probe(exe, "ok", &params());
    all &= check("video: retry forgets cached refusals", retry.is_ok(), &retry);
    for (setting, value) in [("EFFECTCRAFT_HW_RATE", "cbr"), ("EFFECTCRAFT_VAAPI_ASYNC", "4"), ("EFFECTCRAFT_VT_ASYNC_DEPTH", "2")] {
        blocklist::clear();
        let open = |scenario, value: &str| {
            let mut cmd = command(exe, scenario);
            cmd.env(setting, value);
            named(cmd).and_then(|mut h| h.open_encoder_bounded(&params(), u64::MAX).map(|_| ()))
        };
        let initial = if setting == "EFFECTCRAFT_HW_RATE" { "vbr" } else { "1" };
        let refusal = open("open_unsupported", initial);
        let changed = open("ok", value);
        all &= check(
            "video: a new rate mode or upload queue retries a refused probe",
            matches!(refusal, Err(VideoError::Job { code: ErrorCode::Unsupported, .. })) && changed.is_ok(),
            (setting, &refusal, &changed),
        );
    }
    blocklist::clear();
    all
}

pub fn session_pool(exe: &Path, enabled: bool) -> Result<bool, VideoError> {
    let launch = || VideoHelper::start_for_export(command(exe, "ok"), options(5_000), Duration::from_secs(20), None);
    let mut first = launch()?;
    let mut second =
        VideoHelper::start_reserved(command(exe, "ok"), options(5_000), Instant::now() + Duration::from_secs(20), None, true, std::sync::Arc::new(()))?;
    // Releasing the device reservation or closing a job doesn't reap the helper.
    second.set_reservation(None)?;
    let packets = encode(&mut first, 3)?;
    let third = named(command(exe, "ok"));
    if !enabled {
        return third.map(|_| true);
    }
    if !matches!(third, Err(VideoError::EngineBusy)) {
        return Ok(false);
    }
    // A full pool refuses before spawn. A failed spawn returns its slot.
    let missing = || named(Command::new(exe.join("missing")));
    if !matches!(missing(), Err(VideoError::EngineBusy)) {
        return Ok(false);
    }
    drop(first);
    if !matches!(missing(), Err(VideoError::Request(_))) {
        return Ok(false);
    }
    let mut replacement = named(command(exe, "ok"))?;
    Ok(matches!(launch(), Err(VideoError::EngineBusy)) && encode(&mut replacement, 3)? == packets)
}

fn check_bridge_admission(exe: &Path) -> Result<bool, VideoError> {
    blocklist::clear();
    let mut nvenc = command(exe, "drain_reuse");
    nvenc.env_remove("EFFECTCRAFT_NVENC_TRIAL").env("EFFECTCRAFT_HW_RATE", "cbr").env_remove("EFFECTCRAFT_HW_BFRAMES");
    let mut first = named(nvenc)?;
    let mut qsv = command(exe, "patch");
    qsv.env("EFFECTCRAFT_HW_RATE", "vbr").env_remove("EFFECTCRAFT_HW_BFRAMES");
    let mut second = named(qsv)?;
    let a = EncodeParams { device: "nvenc".into(), ..params() };
    let b = EncodeParams { device: "qsv".into(), ..params() };
    let job = first.open_encoder_bounded(&a, u64::MAX)?.job;
    if !matches!(second.open_encoder_bounded(&b, u64::MAX), Err(VideoError::EngineBusy)) {
        return Ok(false);
    }
    first.cancel(job)?;
    second.open_encoder_bounded(&b, u64::MAX)?;
    if !matches!(first.open_encoder_bounded(&a, u64::MAX), Err(VideoError::EngineBusy)) {
        return Ok(false);
    }
    drop(second);
    first.open_encoder_bounded(&a, u64::MAX)?;
    Ok(true)
}

fn check_retired_slots(exe: &Path) -> bool {
    blocklist::clear();
    let slots = 2 * (u64::from(WIDTH * HEIGHT) * 3 / 2 + (1 << 20));
    let run = |scenario: &str, budget| -> Result<Vec<EncodedPacket>, VideoError> {
        let mut cmd = command(exe, scenario);
        cmd.env_remove("EFFECTCRAFT_NVENC_TRIAL").env("EFFECTCRAFT_HW_RATE", "cbr").env_remove("EFFECTCRAFT_HW_BFRAMES");
        let mut h = named(cmd)?;
        let p = EncodeParams { device: "nvenc".into(), ..params() };
        let job = h.open_encoder_bounded(&p, budget)?.job;
        // Leave packets queued until finish. The flush can overwrite a
        // packet region, so frame replies must remain independently owned.
        for frame in 0..6 {
            let (y, u, v) = picture(frame);
            h.submit(job, &Picture { y: &y, u: &u, v: &v })?;
        }
        h.finish(job)
    };
    let legacy = run("drain_legacy", slots + (2 << 20));
    let reused = run("drain_reuse", slots);
    let mut all = check(
        "video: reusing retired slots preserves all packets including the delayed tail",
        matches!(&legacy, Ok(packets) if packets.len() == 6) && reused == legacy,
        (&legacy, &reused),
    );
    let extended = run("drain_extend", 3 << 20);
    let short = run("drain_extend", (3 << 20) - 1);
    all &= check(
        "video: a larger drain uses its last reserved byte and refuses a short budget before input",
        extended.is_ok() && extended == legacy && matches!(short, Err(VideoError::Job { code: ErrorCode::Unsupported, .. })),
        (&extended, &short),
    );
    for scenario in ["drain_legacy", "drain_wrong_len", "drain_stale_probe", "drain_changed_delay"] {
        let result = run(scenario, slots);
        all &= check(
            "video: only a matching live drain receipt can avoid separate flush space",
            matches!(result, Err(VideoError::Job { code: ErrorCode::Unsupported, .. })),
            (scenario, &result),
        );
    }
    all
}

pub fn run_checks(exe: &Path) -> bool {
    let mut all = check_probe_isolation(exe);
    // Isolate the host setting without mutating the test runner's environment.
    for setting in ["unset", "1"] {
        let mut cmd = Command::new(exe);
        cmd.args(["--check-session-pool", setting]).env_remove("EFFECTCRAFT_ENCODER_SESSION_POOL");
        if setting == "1" {
            cmd.env("EFFECTCRAFT_ENCODER_SESSION_POOL", setting);
        }
        let status = cmd.status();
        all &= check("video: optional session pool bounds export helpers through teardown", status.as_ref().is_ok_and(|s| s.success()), (setting, status));
    }
    all &= check_malformed_probes(exe);
    all &= check_probe_refusals(exe);
    let admission = check_bridge_admission(exe);
    all &= check("video: bridge APIs share one session until cancellation or teardown", admission == Ok(true), &admission);
    all &= check_retired_slots(exe);

    // A job: more frames than fit in flight, so the helper's pace sets ours.
    let mut h = start(exe, "ok", 20_000).ok();
    let got = h.as_mut().map(|h| (h.devices().first().map(|d| d.id.clone()), encode(h, 20)));
    let ok = matches!(&got, Some((Some(id), Ok(p))) if id == "nvenc:0" && p.len() == 20
        && p.iter().enumerate().all(|(i, p)| p.pts == i as i64 && p.data == expected(i as u8) && p.key == (i == 0)));
    all &= check("video: frames come back in order with the planes the helper read", ok, got.map(|g| g.1.map(|p| p.len())));

    let opened = h.as_mut().map(|h| h.open_encoder(&params()).map(|o| (o.codec_config, o.delay)));
    all &= check("video: opened gives the codec config and the delay", matches!(opened, Some(Ok((c, 1))) if c == [1, 2, 3]), "");
    drop(h);

    let resident = resident_vt(exe);
    all &= check("video: VT reuses acknowledged exact surfaces and replaces changed or planar input", matches!(resident, Ok(true)), &resident);
    let sparse = sparse_vt(exe);
    all &= check("video: VT writes fewer bytes and preserves paired slots across repeat, planar and drain", matches!(sparse, Ok(true)), &sparse);

    let bounded = start(exe, "bounded", 5_000).map(|mut h| bounded_jobs(&mut h));
    all &= check("video: the exchange budget includes alignment and delayed output, and a refusal closes the job", matches!(bounded, Ok(Ok(true))), &bounded);

    let single = start(exe, "vt_single", 5_000).map(|mut h| vt_single_slot(&mut h));
    all &= check("video: one VT slot preserves ordered bytes and reserves the complete live drain", matches!(single, Ok(Ok(true))), &single);
    let capped = start(exe, "vt_capped", 5_000).map(|mut h| vt_capped_pair(&mut h));
    all &= check("video: a capped VT pair preserves packets and exact quality receipts under a small budget", matches!(capped, Ok(Ok(true))), &capped);

    let main10 = start(exe, "main10", 5_000).map(|mut h| main10_job(&mut h));
    all &= check("video: bounded Main10 preserves every Y, U and V word through slot reuse and drain", matches!(main10, Ok(Ok(true))), &main10);

    for scenario in ["ok", "split_surface"] {
        let result = start(exe, scenario, 5_000).map(|mut h| planar_only(&mut h));
        all &= check(&format!("video: {scenario} preserves planar frame zero after an unnegotiated surface"), matches!(result, Ok(Ok(true))), &result);
    }
    for scenario in ["nv12", "p010le"] {
        let result = start(exe, scenario, 5_000).map(|mut h| mixed_surfaces(&mut h, scenario == "p010le"));
        all &= check(&format!("video: mixed {scenario} and planar frames preserve bytes and order through flush"), matches!(result, Ok(Ok(true))), &result);
    }
    let patch = start(exe, "patch", 5_000).map(|mut h| patched_surfaces(&mut h));
    all &= check("video: sparse two-slot updates survive a pulse, repeat, full replacement and drain", matches!(patch, Ok(Ok(true))), &patch);
    let planes = start(exe, "planar_repeat", 5_000).map(|mut h| planar_repeats(&mut h));
    all &= check("video: negotiated planar repeats preserve generation and reject surface patches", matches!(planes, Ok(Ok(true))), &planes);
    let refusal = start(exe, "surface_refused", 5_000).map(|mut h| surface_refusal(&mut h));
    all &= check("video: a surface refusal ends the correct job and leaves the helper usable", matches!(refusal, Ok(Ok(true))), &refusal);

    all &= check_capabilities(exe);

    // A helper that advertises absurd limits can't make us allocate or overflow.
    let mut h = start(exe, "huge_caps", 20_000).ok();
    let huge: Vec<_> = [(16384, 16384), (u32::MAX - 1, u32::MAX - 1)]
        .iter()
        .map(|&(width, height)| h.as_mut().map(|h| h.open_encoder(&EncodeParams { width, height, ..params() }).err()))
        .collect();
    let too_big = huge.iter().all(|r| matches!(r, Some(Some(VideoError::Job { code: ErrorCode::Unsupported, .. }))));
    all &= check("video: a picture over 256 MiB is refused before anything is allocated", too_big && h.as_ref().is_some_and(VideoHelper::is_running), &huge);
    drop(h);

    // A request that can't be written leaves no job behind.
    let mut h = start(exe, "ok", 20_000).ok();
    let long = EncodeParams { profile: "x".repeat(2 << 20), ..params() };
    let refused = h.as_mut().map(|h| h.open_encoder(&long).err());
    let after = h.as_mut().map(|h| encode(h, 3).map(|p| p.len()));
    all &= check(
        "video: an oversized encode.open is refused and the helper still works",
        matches!(refused, Some(Some(VideoError::Request(_)))) && matches!(after, Some(Ok(3))),
        &after,
    );
    drop(h);

    // The raw strings fit and the helper advertises this exact profile. Only
    // the serialized request with the full slot table crosses the line limit.
    let mut h = start(exe, "wire_limit", 20_000).ok();
    let advertised = EncodeParams { profile: wire_limit_profile(), ..params() };
    let refused = h.as_mut().and_then(|h| h.open_encoder(&advertised).err());
    let retry = h.as_mut().map(|h| h.open_encoder_bounded(&advertised, 8 << 20).and_then(|opened| h.cancel(opened.job)));
    all &= check(
        "video: an advertised profile overflows encode.open with eight slots but fits with two",
        matches!(refused, Some(VideoError::Request(_))) && matches!(retry, Some(Ok(()))),
        (&refused, &retry),
    );
    drop(h);

    // A helper that doesn't fit this EffectCraft is not used, and the message names its version.
    for scenario in ["hello_video_v2", "hello_old_app", "hello_no_video"] {
        let r = start(exe, scenario, 20_000);
        all &= check(
            &format!("video: {scenario} is refused"),
            r.as_ref().err().is_some_and(|e| e.contains("0.1.0") || e.contains("not a video helper")),
            r.as_ref().err(),
        );
    }
    let missing = VideoHelper::start(Path::new("/no/such/effectcraft-helper-video"));
    all &= check("video: a missing helper is an error", missing.is_err(), missing.as_ref().err());
    all &= check_job_lifecycle(exe);
    all
}

fn check_job_lifecycle(exe: &Path) -> bool {
    let mut all = true;
    // Crashes, hangs and broken replies stop the helper and fail the export.
    let t0 = Instant::now();
    let crash = failure(exe, "crash_on_frame_2", 20_000);
    all &= check(
        "video: a crash fails the export and stops the helper",
        matches!(&crash, Some((VideoError::Helper(m), false)) if m.contains("stopped") || m.contains("can't write")),
        &crash,
    );
    let hang = failure(exe, "hang_on_frame_1", 500);
    all &= check(
        "video: a hang is cut off by the frame timeout",
        matches!(&hang, Some((VideoError::Helper(m), false)) if m.contains("did not answer")) && t0.elapsed() < Duration::from_secs(30),
        &hang,
    );
    let breaks = [
        ("holds_too_many", "may wait"),
        ("wrong_order", "oldest unanswered"),
        ("roi_delayed", "unnegotiated ROI"),
        ("roi_drain", "unnegotiated ROI"),
        ("roi_flushed", "unnegotiated ROI"),
        ("oob_packet", "outside its"),
        ("never_issued", "never issued"),
        ("double_batch", "nobody asked for"),
    ];
    for (scenario, why) in breaks {
        let r = failure(exe, scenario, 5_000);
        all &= check(&format!("video: {scenario} is a protocol break"), matches!(&r, Some((VideoError::Helper(m), false)) if m.contains(why)), &r);
    }

    // A refused job ends that job; the helper carries on and is not charged.
    blocklist::clear();
    for (scenario, code) in [("too_large", ErrorCode::PacketTooLarge), ("device_lost", ErrorCode::DeviceLost)] {
        let mut runs = vec![];
        for _ in 0..4 {
            let mut h = VideoHelper::start_with(command(exe, scenario), options(5_000));
            let r = h.as_mut().map_err(|e| e.clone()).map(|h| (encode(h, 6).err(), h.is_running(), h.open_encoder(&params()).is_ok()));
            runs.push(r);
        }
        let fine = runs.iter().all(|r| matches!(r, Ok((Some(VideoError::Job { code: c, .. }), true, true)) if *c == code));
        all &= check(&format!("video: {scenario} ends the job only and is never counted as a stop"), fine, &runs);
    }
    let open = start(exe, "open_unsupported", 5_000).map(|mut h| (h.open_encoder(&params()).err(), h.is_running()));
    all &= check(
        "video: an error answering encode.open is a job error",
        matches!(&open, Ok((Some(VideoError::Job { code: ErrorCode::Unsupported, .. }), true))),
        &open,
    );

    // One job at a time: a second open is refused while the first is active, and a new job is
    // accepted after the first is finished or cancelled.
    let mut h = start(exe, "ok", 5_000).ok();
    let sequence = h.as_mut().map(|h| {
        let first = h.open_encoder(&params())?.job;
        let second = h.open_encoder(&params()).err();
        let (y, u, v) = picture(0);
        h.submit(first, &Picture { y: &y, u: &u, v: &v })?;
        let finished = h.finish(first)?.len();
        let after_finish = h.open_encoder(&params())?.job;
        h.cancel(after_finish)?;
        let after_cancel = h.open_encoder(&params()).map(|o| o.job);
        Ok::<_, VideoError>((second, finished, after_cancel.is_ok()))
    });
    all &= check(
        "video: a second job is refused while one is open and accepted after finish or cancel",
        matches!(&sequence, Some(Ok((Some(VideoError::Request(_)), 1, true)))) && h.as_ref().is_some_and(VideoHelper::is_running),
        &sequence,
    );
    drop(h);

    // Cancel: replies to frames still in flight arrive first and are dropped, then the helper
    // carries on with a new job.
    let mut h = start(exe, "slow", 5_000);
    let cancelled = h.as_mut().map(|h| {
        let job = h.open_encoder(&params())?.job;
        for f in 0..3 {
            let (y, u, v) = picture(f);
            h.submit(job, &Picture { y: &y, u: &u, v: &v })?;
        }
        h.cancel(job)?;
        encode(h, 3).map(|p| p.len())
    });
    all &= check("video: cancel drops late replies and the helper carries on", matches!(cancelled, Ok(Ok(3))), &cancelled);
    let _ = log::set_logger(&SlowOnLateReplies);
    log::set_max_level(log::LevelFilter::Info);
    let started = Instant::now();
    let spam = failure_on_cancel(exe, "cancel_spam");
    all &= check(
        "video: a flood of late replies does not keep a cancel waiting past its timeout",
        matches!(&spam, Some((VideoError::Helper(m), false)) if m.contains("cancel")) && started.elapsed() < Duration::from_secs(5),
        (&spam, started.elapsed()),
    );
    let slow = Options { load_timeout: Duration::from_millis(500), ..options(5_000) };
    let flushed = VideoHelper::start_with(command(exe, "slow_flush"), slow).map(|mut h| encode(&mut h, 3).err());
    all &= check(
        "video: the flush batch and encode.flushed share one timeout",
        matches!(&flushed, Ok(Some(VideoError::Helper(m))) if m.contains("flush")),
        &flushed,
    );
    let ignored = failure_on_cancel(exe, "ignore_cancel");
    all &= check("video: a helper that ignores cancel is stopped", matches!(&ignored, Some((VideoError::Helper(m), false)) if m.contains("cancel")), &ignored);

    // 3 stops turn the helper off until the user retries.
    blocklist::clear();
    let mut stops = HashMap::new();
    for i in 0..3 {
        let mut h = VideoHelper::start_with(command(exe, "crash_on_frame_2"), options(5_000));
        stops.insert(i, h.as_mut().map(|h| encode(h, 6).is_err()).unwrap_or(false));
    }
    let fourth = VideoHelper::start_with(command(exe, "ok"), options(5_000));
    all &= check(
        "video: after 3 stops the helper is turned off",
        stops.values().all(|s| *s) && fourth.as_ref().err().is_some_and(|e| e.contains("turned off")),
        (&stops, fourth.as_ref().err()),
    );
    blocklist::clear();
    let retried = VideoHelper::start_with(command(exe, "ok"), options(5_000));
    all &= check("video: retrying turns it back on", retried.is_ok(), retried.as_ref().err());
    blocklist::clear();
    all
}

fn failure_on_cancel(exe: &Path, scenario: &str) -> Option<(VideoError, bool)> {
    let mut h = start(exe, scenario, 500).ok()?;
    let job = h.open_encoder(&params()).ok()?.job;
    let e = h.cancel(job).err()?;
    Some((e, h.is_running()))
}
