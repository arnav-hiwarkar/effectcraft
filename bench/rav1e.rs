//! Offline constant-Q screen. Usage and interpretation in bench/rav1e.md.
#[path = "../helpers/software/src/bin/software-bd/curve.rs"]
mod curve;

use craft_video::av1::{Encoder, EncoderConfig, Frame, LargeEncoder, RateControl};
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::Instant;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

struct Clip<'a> {
    width: usize,
    height: usize,
    pictures: Vec<&'a [u8]>,
}

fn line<'a>(data: &mut &'a [u8]) -> Result<&'a str> {
    let n = data.iter().position(|&v| v == b'\n').ok_or("missing Y4M header")?;
    let header = std::str::from_utf8(&data[..n])?;
    *data = &data[n + 1..];
    Ok(header)
}

fn clip(mut data: &[u8]) -> Result<Clip<'_>> {
    let mut fields = line(&mut data)?.split_ascii_whitespace();
    if fields.next() != Some("YUV4MPEG2") {
        return Err("expected Y4M".into());
    }
    let (mut width, mut height, mut chroma, mut rate) = (0usize, 0usize, "", "");
    for field in fields {
        match field.as_bytes()[0] {
            b'W' => width = field[1..].parse()?,
            b'H' => height = field[1..].parse()?,
            b'C' => chroma = &field[1..],
            b'F' => rate = &field[1..],
            _ => {}
        }
    }
    if !matches!(chroma, "420" | "420jpeg" | "420mpeg2") || rate != "30:1" {
        return Err("need 30 fps 8-bit planar 4:2:0 without alpha".into());
    }
    if [width, height].iter().any(|v| !(16..=4096).contains(v) || v % 2 != 0) {
        return Err("need even dimensions in 16..=4096".into());
    }
    let mut pictures = Vec::new();
    while !data.is_empty() {
        if line(&mut data)?.split_ascii_whitespace().next() != Some("FRAME") {
            return Err("invalid Y4M frame marker".into());
        }
        let (picture, rest) = data.split_at_checked(width * height * 3 / 2).ok_or("truncated picture")?;
        pictures.push(picture);
        data = rest;
    }
    if pictures.is_empty() {
        return Err("no frames".into());
    }
    Ok(Clip { width, height, pictures })
}

// LargeEncoder returns MP4 samples without temporal delimiters. Give the decoder
// one packet per IVF record. Neither framing nor decode contributes to the timer.
fn decode(src: &Clip<'_>, packets: &[Vec<u8>]) -> Result<Vec<u8>> {
    let mut child = Command::new("ffmpeg")
        .args(["-v", "error", "-xerror", "-f", "ivf", "-c:v", "libdav1d", "-i", "pipe:0", "-fps_mode", "passthrough", "-f", "yuv4mpegpipe", "pipe:1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut pipe = child.stdin.take().ok_or("missing decoder stdin")?;
    let output = std::thread::scope(|scope| -> Result<_> {
        let writer = scope.spawn(move || -> std::io::Result<()> {
            pipe.write_all(b"DKIF\0\0\x20\0AV01")?;
            for n in [src.width, src.height] {
                pipe.write_all(&(n as u16).to_le_bytes())?;
            }
            for n in [30, 1, packets.len() as u32, 0] {
                pipe.write_all(&n.to_le_bytes())?;
            }
            for (index, packet) in packets.iter().enumerate() {
                pipe.write_all(&(packet.len() as u32).to_le_bytes())?;
                pipe.write_all(&(index as u64).to_le_bytes())?;
                pipe.write_all(packet)?;
            }
            Ok(())
        });
        let output = child.wait_with_output()?;
        writer.join().map_err(|_| "IVF writer failed")??;
        Ok(output)
    })?;
    if !output.status.success() {
        return Err(format!("independent decode failed: {}", output.status).into());
    }
    Ok(output.stdout)
}

fn quality(src: &Clip<'_>, decoded: &Clip<'_>) -> Result<Vec<f64>> {
    if (src.width, src.height, src.pictures.len()) != (decoded.width, decoded.height, decoded.pictures.len()) {
        return Err("decoded geometry or frame count changed".into());
    }
    let y = src.width * src.height;
    let mut scores = Vec::new();
    for plane in [0..y, y..y + y / 4, y + y / 4..y + y / 2] {
        let mut error = 0u64;
        for (a, b) in src.pictures.iter().zip(&decoded.pictures) {
            error += a[plane.clone()].iter().zip(&b[plane.clone()]).map(|(x, &z)| u64::from(x.abs_diff(z)).pow(2)).sum::<u64>();
        }
        let samples = (plane.len() * src.pictures.len()) as f64;
        scores.push(10.0 * (255.0 * 255.0 * samples / error as f64).log10());
    }
    Ok(scores)
}

fn measure(src: &Clip<'_>, frames: &[Frame<'_>], speed: u8, q: u8) -> Result<curve::Point> {
    let mut cfg = EncoderConfig::new(src.width as u32, src.height as u32, 30, 1);
    cfg.rate = RateControl::ConstantQ(q);
    let mut packets = Vec::with_capacity(frames.len());
    let start = Instant::now();
    if speed == 0 {
        let mut enc = Encoder::new(cfg)?;
        for frame in frames {
            packets.push(enc.encode(frame)?.data);
        }
    } else {
        let mut enc = LargeEncoder::with_speed(&cfg, speed)?;
        for frame in frames.iter().map(Some).chain([None]) {
            let ready = match frame {
                Some(f) => enc.push(f, false)?,
                None => enc.finish()?,
            };
            for packet in ready {
                if packet.input_frame_number != packets.len() as u64 {
                    return Err("out-of-order AV1 packet".into());
                }
                packets.push(packet.packet.data);
            }
        }
    }
    let micros = u64::try_from(start.elapsed().as_micros())?;
    if packets.len() != frames.len() || packets.iter().any(Vec::is_empty) {
        return Err("missing or empty AV1 packet".into());
    }
    let bytes = packets.iter().map(|p| p.len() as u64).sum();
    let quality = quality(src, &clip(&decode(src, &packets)?)?)?;
    println!("point speed={speed} q={q} bytes={bytes} us={micros} psnr={quality:?}");
    // The comparator needs an increasing target rank. Constant-Q has no target bitrate.
    Ok(curve::Point { kbps: 256 - u32::from(q), bytes, micros: Some(micros), quality })
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let input = std::fs::read(args.next().ok_or("usage: rav1e-recheck INPUT.y4m SPEED...")?)?;
    let src = clip(&input)?;
    let speeds = args.map(|s| s.parse::<u8>()).collect::<std::result::Result<Vec<_>, _>>()?;
    if speeds.is_empty() || speeds.iter().any(|s| !(1..=10).contains(s)) {
        return Err("provide one or more speeds in 1..=10".into());
    }
    println!("{}x{} frames={} parallelism={}", src.width, src.height, src.pictures.len(), std::thread::available_parallelism()?);
    let pixels: Vec<Vec<u16>> = src.pictures.iter().map(|p| p.iter().copied().map(u16::from).collect()).collect();
    let frames: Vec<_> = pixels
        .iter()
        .map(|p| {
            let (y, c) = p.split_at(src.width * src.height);
            let (u, v) = c.split_at(c.len() / 2);
            Frame { y, u, v, y_stride: src.width, uv_stride: src.width / 2 }
        })
        .collect();
    let mut base = Vec::new();
    let mut candidates = vec![Vec::new(); speeds.len()];
    for (i, q) in [200, 175, 150, 125, 100, 75, 50, 25].into_iter().enumerate() {
        if i % 2 == 0 {
            base.push(measure(&src, &frames, 0, q)?);
        }
        for (points, &speed) in candidates.iter_mut().zip(&speeds) {
            points.push(measure(&src, &frames, speed, q)?);
        }
        if i % 2 != 0 {
            base.push(measure(&src, &frames, 0, q)?);
        }
    }
    for (points, speed) in candidates.iter().zip(speeds) {
        for (plane, label) in ["Y", "U", "V"].iter().enumerate() {
            match curve::compare(&base, points, plane) {
                Ok(d) => {
                    let time = d.time.ok_or("missing time")?;
                    println!(
                        "s{speed} {label} {:.3}..{:.3} dB rate={:+.3}% speed={:.5}x",
                        d.low,
                        d.high,
                        100.0 * d.rate.mean_log.exp_m1(),
                        (-time.mean_log).exp()
                    );
                    println!(
                        "s{speed} {label} fitted peak rate {:+.3}% at {:.4} dB, minimum encoder speed {:.5}x at {:.4} dB",
                        100.0 * d.rate.peak_log.exp_m1(),
                        d.rate.peak_quality,
                        (-time.peak_log).exp(),
                        time.peak_quality
                    );
                }
                Err(e) => println!("s{speed} {label} HOLD {e}"),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(format: &str, width: usize) -> Vec<u8> {
        let mut data = format!("YUV4MPEG2 W{width} H16 F30:1 Ip C{format}\nFRAME\n").into_bytes();
        data.extend([128; 384]);
        data
    }

    #[test]
    fn reject_unsupported_input_before_sampling_planes() {
        for data in [source("444alpha", 16), source("420p10", 16), source("420", 17)] {
            assert!(clip(&data).is_err());
        }
    }

    #[test]
    fn never_score_a_partial_decode_or_mask_chroma_loss() {
        let mut data = source("420jpeg", 16);
        let original = data.clone();
        let src = clip(&original).unwrap();
        *data.last_mut().unwrap() -= 1;
        let scores = quality(&src, &clip(&data).unwrap()).unwrap();
        assert!(scores[0].is_infinite() && scores[1].is_infinite() && scores[2].is_finite());
        data.extend_from_slice(b"FRAME\n");
        assert!(clip(&data).is_err());
        data.extend([128; 384]);
        assert!(quality(&clip(&data).unwrap(), &src).is_err());
    }
}
