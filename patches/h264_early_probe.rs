//! Original deterministic encoder inputs generated here, with no file assets.
//! The measured interval excludes input preparation and receipt serialization.
use craft_video::h264::{Encoder, EncoderConfig, Preset, Profile, RateControl, YuvFrame, YuvFrame16};
use std::{env, fs, io::Write, path::Path, time::Instant};

fn sample(scene: &str, x: usize, y: usize, t: usize) -> u8 {
    let pan = x + 3 * t;
    let hash = |x: usize, y: usize| {
        let k = (x as u32).wrapping_mul(0x98a3_63b5) ^ (y as u32).wrapping_mul(0x8242_3a65);
        (k ^ (k >> 13)).wrapping_mul(0x85eb_ca6b) as usize >> 24
    };
    let v = match scene {
        "hold" | "cavlc" | "hold10" | "late-v" => 112,
        "late-y" => if t == 7 && (x, y) == (321, 181) { 200 } else { 112 },
        "title" => 210 * usize::from((52..94).contains(&y) && x % 25 < 16 && x % 9 > 1),
        "cards" => 50 * ((x / 64 + y / 36 + t / 5) % 5),
        "moving" | "4k" => 210 * usize::from((10 * t..10 * t + 80).contains(&x) && y % 200 < 80),
        // Two-pixel stripes shift one half-resolution sample per frame.
        // Both adjacent displacements are exact away from the crop edges.
        "crop-tie" | "crop-edge" => {
            let stripe = 180 * ((x / 2 + t) % 2);
            if scene == "crop-edge" && t == 7 && (x, y) == (159, 95) { stripe + 32 } else { stripe }
        }
        // A six-pixel pan needs a second diamond round on the ramp.
        "crop-ramp" => (x + 6 * t) % 200,
        "pan" => (3 * hash(pan / 5, y / 5) + hash(pan, y)) / 5,
        "noise" => hash(x + 4096 * t, y) * 7 / 8,
        "alpha" => (pan % 256 * 180 + (255 - pan % 256) * 30) / 255,
        "deep" => 219 * ((pan + 2 * y) % 90) / 89,
        "demo" => (pan / 3 + y / 2 + 90 * usize::from((pan % 100).abs_diff(50).pow(2) + y.abs_diff(80).pow(2) < 900)) % 220,
        _ => unreachable!(),
    };
    (16 + v) as u8
}

fn run(out: &Path, scene: &str, w: usize, h: usize, frames: usize, preset: Preset) {
    let mut cfg = EncoderConfig::new(w as u32, h as u32, 30, 1);
    cfg.preset = preset;
    cfg.threads = 1;
    cfg.slices = h.div_ceil(64);
    cfg.rate = RateControl::Vbr { target_kbps: 4000, max_kbps: 6000 };
    if matches!(preset, Preset::Speed) {
        cfg.bframes = 0;
    }
    if scene == "cavlc" {
        cfg.profile = Profile::Baseline;
        cfg.bframes = 0;
    }
    let deep = matches!(scene, "deep" | "hold10");
    if deep {
        cfg.profile = Profile::High10;
        cfg.bit_depth = 10;
    }
    let mut enc = Encoder::new(cfg).unwrap();
    let capture = env::var_os("H264_PROBE_RECON").is_some();
    enc.set_recon_capture(capture);
    let mut recon = capture.then(|| fs::File::create(out.join(format!("{scene}.recon"))).unwrap());
    let mut packets = Vec::new();
    let mut elapsed = std::time::Duration::ZERO;
    let mut reconstructed = 0;
    let mut drain = |enc: &mut Encoder| {
        if let Some(file) = &mut recon {
            for frame in enc.take_recon() {
                file.write_all(&frame.pts.to_le_bytes()).unwrap();
                file.write_all(&frame.y).unwrap();
                file.write_all(&frame.u).unwrap();
                file.write_all(&frame.v).unwrap();
                reconstructed += 1;
            }
        }
    };
    for t in 0..frames {
        let y: Vec<_> = (0..w * h).map(|i| sample(scene, i % w, i / w, t)).collect();
        let u = if matches!(scene, "demo" | "pan" | "noise" | "deep") {
            (0..w * h / 4).map(|i| 100 + ((i % (w / 2) + t) % 51) as u8).collect()
        } else {
            vec![128; w * h / 4]
        };
        let mut v = vec![128; w * h / 4];
        if scene == "late-v" && t == 7 {
            *v.last_mut().unwrap() = 220;
        }
        let (start, result) = if deep {
            let widen = |p: &[u8]| {
                p.iter().enumerate().map(|(i, &s)| 4 * u16::from(s) + if scene == "deep" { (i % 4) as u16 } else { 0 }).collect::<Vec<_>>()
            };
            let (y, u, v) = (widen(&y), widen(&u), widen(&v));
            let frame = YuvFrame16 { y: &y, u: &u, v: &v, y_stride: w, uv_stride: w / 2 };
            (Instant::now(), enc.encode16(&frame, t as i64))
        } else {
            let frame = YuvFrame { y: &y, u: &u, v: &v, y_stride: w, uv_stride: w / 2 };
            (Instant::now(), enc.encode(&frame, t as i64))
        };
        elapsed += start.elapsed();
        packets.extend(result.unwrap());
        drain(&mut enc);
    }
    let start = Instant::now();
    packets.extend(enc.flush());
    elapsed += start.elapsed();
    drain(&mut enc);
    assert_eq!(packets.len(), frames);
    if capture {
        assert_eq!(reconstructed, frames);
    }
    let mut meta = fs::File::create(out.join(format!("{scene}.txt"))).unwrap();
    let mut video = fs::File::create(out.join(format!("{scene}.h264"))).unwrap();
    for p in packets {
        writeln!(meta, "{} {} {} {:?} {} {}", p.pts, p.dts, p.keyframe, p.frame_type, p.qp, p.data.len()).unwrap();
        video.write_all(&p.data).unwrap();
    }
    println!("{scene} {w}x{h} {preset:?} {frames} {}", elapsed.as_micros());
}

fn main() {
    use Preset::*;
    let dir = env::args().nth(1).unwrap();
    let out = Path::new(&dir);
    fs::create_dir(out).unwrap();
    assert!(Encoder::new(EncoderConfig::new(321, 181, 30, 1)).is_err());
    for scene in ["hold", "cavlc", "hold10", "late-y", "late-v", "demo", "title", "cards", "moving", "pan", "noise", "alpha", "deep"] {
        let preset = match scene {
            "moving" => Speed,
            "noise" | "deep" => Quality,
            _ => Balanced,
        };
        run(out, scene, 322, 182, 16, preset);
    }
    for scene in ["crop-tie", "crop-edge", "crop-ramp"] {
        run(out, scene, 322, 182, 16, Balanced);
    }
    run(out, "4k", 3840, 2160, 4, Balanced);
}
