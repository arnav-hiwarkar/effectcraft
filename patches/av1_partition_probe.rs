//! Differential corpus for the optional AV1 patches. Build as a craft-video
//! example twice. Compare stdout byte for byte. Timings go to stderr.
//! The pictures below are original procedural YUV patterns, not captured footage.
use std::io::{self, Write};
use std::time::{Duration, Instant};

use craft_video::av1::{Encoder, EncoderConfig, Frame, RateControl};

fn sample(scene: &str, x: usize, y: usize, t: usize, plane: usize) -> u16 {
    let step = if plane == 0 { 2 } else { 1 };
    if scene == "stationary" {
        // Same dense texture at each root, with a small change from the
        // first key picture. A late V-only edit breaks one repetition.
        let base = if (x + y + plane) % 2 == 0 { 32 } else { 224 };
        let changed = (plane == 0 && t > 0 && y % 64 < 4) || (plane == 2 && t == 2 && x == 95 && y == 31);
        return base + u16::from(changed);
    }
    if scene == "pan" {
        // A two-pixel translation gives whole coordinates on every plane.
        let (sx, sy) = (x + step * t, y + step * t);
        return (24 + ((sx * 7 + sy * 17 + sx / 11 * 41 + plane * 23) % 200)) as u16;
    }
    if scene == "bands" {
        // A repeated background with an isolated change at the end of
        // one V block on the second key. Keep every other plane identical.
        if plane == 2 && t == 3 && x == 95 && y == 31 {
            return 129;
        }
        let local = x % (32 * step);
        if (8 * step..24 * step).contains(&local) {
            return (32 + (local * 19 + y * 3 + plane * 11) % 192) as u16;
        }
        return 128;
    }
    let z = x + 3 * t;
    let hash = ((z * 997 + y * 7919 + plane * 211) as u32).wrapping_mul(0x9e37_79b9) >> 25;
    let card = (32..117).contains(&x) && (23..81).contains(&y);
    let moving = (39..92).contains(&z) && (12..65).contains(&y);
    if plane > 0 && scene != "heavy" {
        return match scene {
            "cards" if card => 80 + (plane * 29 + t * 5) as u16,
            "demo" if moving => 156,
            _ => 128,
        };
    }
    match scene {
        "title" => {
            if card && x % 12 < 4 {
                232
            } else {
                24
            }
        }
        "cards" | "4k" => {
            if card {
                197
            } else {
                48
            }
        }
        "alpha" => (16 + (z.abs_diff(70) + y.abs_diff(48)).min(73) * 3) as u16,
        "moving" => {
            if moving {
                235
            } else {
                16
            }
        }
        "footage-proxy" => 32 + ((z + y) % 114) as u16 + hash as u16 / 2,
        "heavy" => 32 + hash as u16 + ((x * y + t * 7) % 64) as u16,
        _ => {
            if moving {
                215
            } else {
                20 + ((x + y) % 128) as u16
            }
        }
    }
}

fn run(scene: &str, w: usize, h: usize, depth: u8, rate: RateControl, count: usize, out: &mut impl Write) -> io::Result<()> {
    let mut cfg = EncoderConfig::new(w as u32, h as u32, 24, 1);
    cfg.rate = rate;
    cfg.bit_depth = depth;
    cfg.keyint = 3;
    let mut encoder = Encoder::new(cfg).unwrap();
    let mut elapsed = Duration::ZERO;
    for t in 0..count {
        let [y, u, v] = std::array::from_fn(|plane| {
            let (pw, ph) = if plane == 0 { (w, h) } else { (w.div_ceil(2), h.div_ceil(2)) };
            (0..pw * ph)
                .map(|i| {
                    let extra = if depth == 10 && !matches!(scene, "pan" | "bands" | "stationary") { ((i + t) % 4) as u16 } else { 0 };
                    (sample(scene, i % pw, i / pw, t, plane) << (depth - 8)) + extra
                })
                .collect::<Vec<_>>()
        });
        let frame = Frame { y: &y, u: &u, v: &v, y_stride: w, uv_stride: w.div_ceil(2) };
        let start = Instant::now();
        let packet = encoder.encode(&frame).unwrap();
        elapsed += start.elapsed();
        out.write_all(&[u8::from(packet.keyframe)])?;
        out.write_all(&(packet.data.len() as u64).to_le_bytes())?;
        out.write_all(&packet.data)?;
        for plane in encoder.last_reconstruction().unwrap() {
            for value in plane {
                out.write_all(&value.to_le_bytes())?;
            }
        }
    }
    eprintln!("{scene} {w}x{h} {depth} {rate:?} {}", elapsed.as_nanos());
    Ok(())
}

fn main() -> io::Result<()> {
    let mut out = io::BufWriter::new(io::stdout().lock());
    for scene in ["demo", "title", "cards", "moving", "footage-proxy", "heavy", "alpha", "10-bit", "odd", "4k"] {
        let (w, h, count) = match scene {
            "odd" => (137, 93, 4),
            "4k" => (3840, 2160, 1),
            _ => (192, 128, 4),
        };
        let depth = if scene == "10-bit" { 10 } else { 8 };
        run(scene, w, h, depth, RateControl::ConstantQ(100), count, &mut out)?;
    }
    for (w, h) in [(1, 1), (8, 17), (33, 64), (65, 67), (127, 63)] {
        for depth in [8, 10] {
            for rate in [RateControl::ConstantQ(1), RateControl::ConstantQ(255), RateControl::Bitrate { kbps: 400 }] {
                run("edge", w, h, depth, rate, 4, &mut out)?;
            }
        }
    }
    for depth in [8, 10] {
        run("bands", 1024, 192, depth, RateControl::ConstantQ(90), 4, &mut out)?;
        run("pan", 384, 192, depth, RateControl::ConstantQ(1), 4, &mut out)?;
    }
    for depth in [8, 10] {
        run("stationary", 1024, 192, depth, RateControl::ConstantQ(140), 4, &mut out)?;
    }
    out.flush()
}
