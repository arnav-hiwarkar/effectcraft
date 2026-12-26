//! Measurement only, NOT an encoder: what an export would cost if the encoder were free.
//! As a helper (`--effectcraft-helper`) it copies each picture out of the exchange file, as a real
//! one must, and answers with a grey picture encoded once at the start, padded to the bitrate.
//! Without arguments it measures the hand-off alone.
use std::fs::File;
use std::io::{BufRead, Read, Seek, SeekFrom, Write};
use std::process::Command;
use std::time::{Duration, Instant};

use craft_video::{h264, hevc};
use effectcraft_helper_host::video::client::{EncodeParams, Options, Picture, VideoHelper};
use effectcraft_helper_host::video::wire::*;

fn main() {
    if std::env::args().any(|a| a == "--effectcraft-helper") { helper() } else { measure() }
}

fn say(r: &VideoReply) {
    let mut o = std::io::stdout().lock();
    writeln!(o, "{MAGIC}{}", serde_json::to_string(r).unwrap()).unwrap();
    o.flush().unwrap();
}

fn base64(bytes: &[u8]) -> String {
    const D: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in bytes.chunks(3) {
        let n = c.iter().fold(0u32, |n, b| n << 8 | u32::from(*b)) << (8 * (3 - c.len()));
        (0..4).for_each(|i| s.push(if i <= c.len() { D[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' }));
    }
    s
}

/// The configuration and two key pictures that may follow each other.
fn grey(o: &EncodeOpen) -> (Vec<u8>, [Vec<u8>; 2]) {
    let (w, h) = (o.width as usize, o.height as usize);
    let (config, mut two, filler) = match o.codec {
        Codec::H264 => {
            let mut c = h264::EncoderConfig::new(o.width, o.height, o.rate[0], o.rate[1]);
            (c.format, c.aud, c.keyint, c.bframes) = (h264::PacketFormat::LengthPrefixed, false, 1, 0);
            let mut e = h264::Encoder::new(c).unwrap();
            let (y, uv) = (vec![128u8; w * h], vec![128u8; w * h / 4]);
            let mut all = vec![];
            for i in 0..2 {
                all.extend(e.try_encode(&h264::YuvFrame { y: &y, u: &uv, v: &uv, y_stride: w, uv_stride: w / 2 }, i * i64::from(o.rate[1])).unwrap());
            }
            all.extend(e.flush());
            (e.avcc(), all.into_iter().map(|p| p.data).collect::<Vec<_>>(), vec![12u8])
        }
        Codec::Hevc => {
            let mut c = hevc::EncoderConfig::new(o.width, o.height, o.rate[0], o.rate[1]);
            c.keyint = 1;
            let mut e = hevc::Encoder::new(c).unwrap();
            let (y, uv) = (vec![128u16; w * h], vec![128u16; w * h / 4]);
            let f = hevc::Frame { y: &y, u: &uv, v: &uv, y_stride: w, uv_stride: w / 2 };
            let two = (0..2).map(|_| e.encode(&f).unwrap().data).collect();
            (e.hvcc(), two, vec![38u8 << 1, 1])
        }
    };
    let want = (u64::from(o.bitrate_kbps) * 125 * u64::from(o.rate[1]) / u64::from(o.rate[0])) as usize;
    for p in &mut two {
        let pad = want.saturating_sub(p.len() + 4 + filler.len() + 1);
        if pad > 0 {
            p.extend(((filler.len() + pad + 1) as u32).to_be_bytes());
            p.extend(&filler);
            p.resize(p.len() + pad, 0xff);
            p.push(0x80);
        }
    }
    (config, two.try_into().unwrap())
}

fn helper() {
    // Untimed reference export. The same 8-bit planar pictures go to both real encoders.
    let mut reference = std::env::var_os("EC_RAW_REFERENCE").map(|p| File::create_new(p).unwrap());
    let (mut file, mut open, mut two) = (None::<File>, None::<EncodeOpen>, Default::default());
    let (mut buf, mut busy, mut n) = (vec![], Duration::ZERO, 0u32);
    for line in std::io::stdin().lock().lines() {
        match serde_json::from_str(&line.unwrap()).unwrap() {
            VideoRequest::Hello { frames, .. } => {
                file = Some(File::options().read(true).write(true).open(frames).unwrap());
                let cap = |codec: &str, p: &str| EncodeCaps { codec: codec.into(), profiles: vec![p.into()], bit_depths: vec![8], min_size: [16, 16], max_size: [8192, 8192], rate_control: vec!["bitrate".into()] };
                let d = Device { id: "none".into(), name: "encodes nothing".into(), api: "measurement, not hardware".into(), driver: "-".into(), encode: vec![cap("h264", "high"), cap("hevc", "main")], decode: vec![] };
                say(&VideoReply::Hello { version: 1, name: "Null".into(), helper_version: "0.0.1".into(), loads: vec![], video: Some(VideoHello { version: 1, app_min: "0.0.1".into(), devices: vec![d] }) });
            }
            VideoRequest::EncodeOpen(o) => {
                let (config, samples) = grey(&o);
                two = samples;
                buf = vec![0u8; (o.width * o.height * 3 / 2) as usize];
                say(&VideoReply::EncodeOpened { job: o.job, codec_config: base64(&config), delay: 0, reorder: None, hardware: false });
                open = Some(o);
            }
            VideoRequest::EncodeFrame { job, frame, slot, planes } => {
                let t = Instant::now();
                let (o, f) = (open.as_ref().unwrap(), file.as_mut().unwrap());
                let mut at = 0;
                for p in &planes {
                    f.seek(SeekFrom::Start(p.offset)).unwrap();
                    f.read_exact(&mut buf[at..at + p.len as usize]).unwrap();
                    at += p.len as usize;
                }
                std::hint::black_box(&buf);
                if let Some(output) = &mut reference {
                    assert!(at == buf.len() && frame < 300);
                    output.write_all(&buf).unwrap();
                }
                let data: &Vec<u8> = &two[frame as usize % 2];
                f.seek(SeekFrom::Start(o.slots[slot as usize].out.offset)).unwrap();
                f.write_all(data).unwrap();
                let pts = frame as i64 * i64::from(o.rate[1]);
                say(&VideoReply::EncodePackets { job, frame: Some(frame), packets: vec![PacketRef { offset: 0, len: data.len() as u64, pts, dts: pts, key: true }] });
                (busy, n) = (busy + t.elapsed(), n + 1);
            }
            VideoRequest::EncodeFlush { job, .. } => {
                // (stderr of a helper goes to the log, so the time goes to a file when asked for)
                if let Ok(p) = std::env::var("NULL_HELPER_TIME") {
                    std::fs::write(p, format!("{:.3}", busy.as_secs_f64() * 1e3 / f64::from(n.max(1)))).unwrap();
                }
                say(&VideoReply::EncodePackets { job, frame: None, packets: vec![] });
                say(&VideoReply::EncodeFlushed { job });
            }
            VideoRequest::Cancel { job } => say(&VideoReply::Cancelled { job }),
            VideoRequest::EncodeClose { .. } => {}
            VideoRequest::Shutdown => return,
        }
    }
}

fn measure() {
    let dir = std::env::temp_dir().join("null_helper_time");
    println!("ms per frame, median of 5 runs of 200 frames (host: writing the picture and the request; helper: reading it, writing the packet; back to back: wall time with two slots)");
    for (name, w, h, kbps) in [("1080p", 1920u32, 1080u32, 15_000), ("4K", 3840, 2160, 60_000)] {
        let (y, uv) = (vec![90u8; (w * h) as usize], vec![120u8; (w * h / 4) as usize]);
        let (mut host, mut back, mut help, mut start, mut copy) = (vec![], vec![], vec![], vec![], vec![]);
        for _ in 0..5 {
            for paced in [true, false] {
                let t = Instant::now();
                let mut c = Command::new(std::env::current_exe().unwrap());
                c.arg("--effectcraft-helper").env("NULL_HELPER_TIME", &dir);
                let mut v = VideoHelper::start_with(c, Options::default()).unwrap();
                start.push(t.elapsed().as_secs_f64() * 1e3);
                let colour = Colour { primaries: 1, transfer: 1, matrix: 1, range: ColourRange::Limited };
                let p = EncodeParams { device: "none".into(), codec: Codec::H264, width: w, height: h, rate: [30, 1], bitrate_kbps: kbps, profile: "high".into(), keyint: 60, colour };
                let job = v.open_encoder_bounded(&p, 256 << 20).unwrap().job;
                let (all, mut inside, mut got) = (Instant::now(), Duration::ZERO, 0);
                for _ in 0..200 {
                    let t = Instant::now();
                    v.submit(job, &Picture { y: &y, u: &uv, v: &uv }).unwrap();
                    got += v.take_packets(job).unwrap().len();
                    inside += t.elapsed();
                    if paced { std::thread::sleep(Duration::from_millis(15)); }
                }
                got += v.finish(job).unwrap().len();
                assert_eq!(got, 200);
                if paced {
                    host.push(inside.as_secs_f64() * 5.0);
                    help.push(std::fs::read_to_string(&dir).unwrap().parse::<f64>().unwrap());
                } else {
                    back.push(all.elapsed().as_secs_f64() * 5.0);
                }
            }
            let mut to = vec![0u8; y.len() * 3 / 2];
            let t = Instant::now();
            for _ in 0..50 {
                to[..y.len()].copy_from_slice(std::hint::black_box(&y));
                to[y.len()..y.len() * 5 / 4].copy_from_slice(&uv);
                to[y.len() * 5 / 4..].copy_from_slice(&uv);
                std::hint::black_box(&mut to);
            }
            copy.push(t.elapsed().as_secs_f64() * 20.0);
        }
        let mid = |mut v: Vec<f64>| { v.sort_by(f64::total_cmp); v[v.len() / 2] };
        println!("{name}: host {:.2}, helper {:.2}, back to back {:.2}; one plain memory copy {:.2}; start to hello {:.1} ms", mid(host), mid(help), mid(back), mid(copy), mid(start));
    }
}
