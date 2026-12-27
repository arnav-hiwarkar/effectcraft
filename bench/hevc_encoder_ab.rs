//! One HEVC encode of a raw planar 4:2:0 file, for `hevc_encoder_ab.py`. The same source is built
//! against every encoder it compares.
//!
//! `IN.yuv W H FRAMES BITS QP OUT.h265 [RECON.yuv]`: samples are bytes, or little-endian 16-bit
//! words for 10 bits. The stream has start codes. RECON receives the encoder's own reconstruction.
use craft_video::hevc::{Encoder, EncoderConfig, Frame, Profile, RateControl};
use std::error::Error;
use std::io::Write;
use std::time::Instant;

/// Processor time of all threads so far, in clock ticks (user, system).
fn ticks() -> Result<u64, Box<dyn Error>> {
    let stat = std::fs::read_to_string("/proc/self/stat")?;
    let fields: Vec<&str> = stat.rsplit(") ").next().ok_or("stat")?.split(' ').collect();
    Ok(fields[11].parse::<u64>()? + fields[12].parse::<u64>()?)
}

fn append_nals(out: &mut Vec<u8>, mut packet: &[u8]) -> Result<(), Box<dyn Error>> {
    while let Some((size, rest)) = packet.split_first_chunk::<4>() {
        let nal = rest.get(..u32::from_be_bytes(*size) as usize).ok_or("truncated NAL unit")?;
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(nal);
        packet = &rest[nal.len()..];
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [input, w, h, count, bits, qp, output, recon @ ..] = &args[..] else { return Err("IN.yuv W H FRAMES BITS QP OUT.h265 [RECON.yuv]".into()) };
    let (w, h, count): (usize, usize, usize) = (w.parse()?, h.parse()?, count.parse()?);
    let deep = bits == "10";
    let mut cfg = EncoderConfig::new(w as u32, h as u32, 30, 1);
    cfg.profile = if deep { Profile::Main10 } else { Profile::Main };
    cfg.rate = RateControl::ConstantQp(qp.parse()?);
    let raw = std::fs::read(input)?;
    let samples: Vec<u16> =
        if deep { raw.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect() } else { raw.iter().map(|&v| v.into()).collect() };
    let size = w * h * 3 / 2;
    if samples.len() < size * count {
        return Err("too few frames".into());
    }
    let mut encoder = Encoder::new(cfg)?;
    let mut stream = Vec::new();
    for nal in encoder.parameter_sets() {
        stream.extend_from_slice(&[0, 0, 0, 1]);
        stream.extend_from_slice(&nal);
    }
    let mut recon = recon.first().map(std::fs::File::create).transpose()?;
    let (mut packets, mut wall, mut cpu) = (Vec::new(), 0.0, 0);
    for frame in samples.chunks_exact(size).take(count) {
        let (y, chroma) = frame.split_at(w * h);
        let (u, v) = chroma.split_at(w * h / 4);
        let (start, before) = (Instant::now(), ticks()?);
        let packet = encoder.encode(&Frame { y, u, v, y_stride: w, uv_stride: w / 2 })?;
        wall += start.elapsed().as_secs_f64();
        cpu += ticks()? - before;
        packets.push(packet.data);
        if let Some(file) = &mut recon {
            for plane in encoder.last_reconstruction().ok_or("no reconstruction")? {
                let bytes: Vec<u8> = if deep { plane.iter().flat_map(|v| v.to_le_bytes()).collect() } else { plane.iter().map(|&v| v as u8).collect() };
                file.write_all(&bytes)?;
            }
        }
    }
    for packet in &packets {
        append_nals(&mut stream, packet)?;
    }
    std::fs::write(output, &stream)?;
    println!("{wall:.6} {cpu} {}", packets.iter().map(Vec::len).sum::<usize>());
    Ok(())
}
