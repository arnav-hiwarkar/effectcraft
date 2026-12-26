use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::Stdio;

use effectcraft_export::shot::ladder::{ErrorFrame, Segment, Setting};

use super::{Format, Result, candidate, ffmpeg};

/// A successful command is insufficient. Check the actual header syntax of
/// every freshly coded picture, including hidden references and the first key.
pub(super) fn signaling(input: &Path, setting: Setting, frames: u64) -> Result<()> {
    let mut child = ffmpeg()
        .args(["-v", "info", "-f", "ivf", "-i"])
        .arg(input)
        .args(["-c:v", "copy", "-bsf:v", "trace_headers", "-f", "null", "-"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let result = match child.stderr.take() {
        Some(pipe) => trace(BufReader::new(pipe), setting.denom, frames),
        None => Err("no AV1 header trace".into()),
    };
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    result?;
    if !status.success() {
        return Err("AV1 syntax inspection failed".into());
    }
    Ok(())
}

fn trace(reader: impl BufRead, denom: u8, frames: u64) -> Result<()> {
    let mut sequence = false;
    let mut coded = 0;
    let mut displayed = 0;
    let mut scaled = 0;
    let mut denominators = 0;
    for line in reader.lines() {
        let line = line?;
        if !line.contains("[trace_headers @") {
            continue;
        }
        let Some((field, value)) = line.rsplit_once(" = ") else { continue };
        let mut parts = field.split_whitespace().rev();
        let Some(name) = parts.nth(1) else { continue };
        let value = value.trim();
        match name {
            "enable_superres" => {
                if value != if denom == 8 { "0" } else { "1" } {
                    return Err("super-resolution sequence flag differs from request".into());
                }
                sequence = true;
            }
            "frame_type" => {
                if !sequence || (coded == 0 && value != "0") {
                    return Err("segment does not start with a sequence and key picture".into());
                }
                coded += 1_u64;
            }
            "show_existing_frame" if value == "1" && coded == 0 => return Err("segment depends on an earlier reference".into()),
            "show_existing_frame" | "show_frame" if value == "1" => displayed += 1_u64,
            "use_superres" if value == "1" => scaled += 1_u64,
            "coded_denom" => {
                if value.parse::<u16>()? + 9 != u16::from(denom) {
                    return Err("super-resolution denominator differs from request".into());
                }
                denominators += 1_u64;
            }
            _ => {}
        }
    }
    let expected = if denom == 8 { 0 } else { coded };
    if !sequence || coded == 0 || displayed != frames || scaled != expected || denominators != expected {
        return Err("missing AV1 syntax evidence or inconsistent picture count and scaling".into());
    }
    Ok(())
}

fn mae(a: &[u8], b: &[u8], depth: u8) -> Result<u32> {
    let (sum, units) = if depth == 8 {
        let error: u64 = a.iter().zip(b).map(|(x, y)| u64::from(x.abs_diff(*y))).sum();
        (error, a.len() as u64)
    } else {
        let mut error = 0_u64;
        for (x, y) in a.chunks_exact(2).zip(b.chunks_exact(2)) {
            let (p, q) = (u16::from_le_bytes([x[0], x[1]]), u16::from_le_bytes([y[0], y[1]]));
            if p > 1023 || q > 1023 {
                return Err("expected low-aligned 10-bit samples".into());
            }
            error += u64::from(p.abs_diff(q));
        }
        // Four 10-bit studio-range codes span one 8-bit code.
        (error, a.len() as u64 * 2)
    };
    Ok(((sum * 1000 + units / 2) / units) as u32)
}

pub(super) fn errors(fmt: &Format, source: &Path, decoded: &Path, count: u64) -> Result<Vec<ErrorFrame>> {
    let mut source = File::open(source)?;
    let mut decoded = File::open(decoded)?;
    let y = fmt.frame_bytes() / 3 * 2;
    let mut a = vec![0; y];
    let mut b = vec![0; y];
    let mut result = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let mut frame = [0; 3];
        for (plane, n) in frame.iter_mut().zip([y, y / 4, y / 4]) {
            source.read_exact(&mut a[..n])?;
            decoded.read_exact(&mut b[..n])?;
            *plane = mae(&a[..n], &b[..n], fmt.depth)?;
        }
        result.push(frame);
    }
    Ok(result)
}

/// Accept only the fixed IVF layout produced by the experiment. Preserve
/// every temporal unit byte and assign one global presentation clock.
fn append(file: &Path, out: &mut File, fmt: &Format, segment: &Segment, frames: u64) -> Result<()> {
    let mut input = BufReader::new(File::open(file)?);
    let mut header = [0; 32];
    input.read_exact(&mut header)?;
    let rate = u32::from_le_bytes(header[16..20].try_into()?);
    let scale = u32::from_le_bytes(header[20..24].try_into()?);
    if &header[..12] != b"DKIF\0\0\x20\0AV01"
        || header[12..14] != (fmt.w as u16).to_le_bytes()
        || header[14..16] != (fmt.h as u16).to_le_bytes()
        || rate == 0
        || u64::from(rate) * u64::from(fmt.fps.1) != u64::from(scale) * u64::from(fmt.fps.0)
    {
        return Err("unexpected AV1 display geometry or IVF time base".into());
    }
    if segment.frames.start == 0 {
        header[24..32].copy_from_slice(&frames.to_le_bytes());
        out.write_all(&header)?;
    }
    for index in segment.frames.clone() {
        let mut size = [0; 4];
        let mut timestamp = [0; 8];
        input.read_exact(&mut size)?;
        input.read_exact(&mut timestamp)?;
        let length = u64::from(u32::from_le_bytes(size));
        if !(1..=64 << 20).contains(&length) || u64::from_le_bytes(timestamp) != index - segment.frames.start {
            return Err("unexpected packet size or nonconsecutive shot timestamps".into());
        }
        out.write_all(&size)?;
        out.write_all(&index.to_le_bytes())?;
        if io::copy(&mut input.by_ref().take(length), out)? != length {
            return Err("truncated temporal unit".into());
        }
    }
    if !input.fill_buf()?.is_empty() {
        return Err("unaccounted IVF tail".into());
    }
    Ok(())
}

pub(super) fn join(dir: &Path, fmt: &Format, segments: &[Segment], choices: &[usize], frames: u64, joined: &Path) -> Result<()> {
    let mut movie = File::create_new(joined)?;
    for (index, (shot, &slot)) in segments.iter().zip(choices).enumerate() {
        let setting = shot.trials[slot].setting;
        let width = setting.coded_width(fmt.w as u32).ok_or("invalid AV1 denominator")?;
        eprintln!("selected {:?} {setting:?} coded={width}x{} class={:?}", shot.frames, fmt.h, shot.class);
        append(&candidate(dir, index, slot), &mut movie, fmt, shot, frames)?;
    }
    movie.sync_all()?;
    drop(movie);
    let decoded = dir.join("joined.yuv");
    fmt.decode(joined, &decoded, frames)?;
    let mut whole = File::open(decoded)?;
    let separate = dir.join("separate.yuv");
    let mut a = vec![0; fmt.frame_bytes()];
    let mut b = vec![0; fmt.frame_bytes()];
    for (index, (shot, &slot)) in segments.iter().zip(choices).enumerate() {
        fmt.decode(&candidate(dir, index, slot), &separate, shot.frames.end - shot.frames.start)?;
        let mut part = File::open(&separate)?;
        for frame in shot.frames.clone() {
            whole.read_exact(&mut a)?;
            part.read_exact(&mut b)?;
            if a != b {
                return Err(format!("joined decode changed picture {frame}").into());
            }
        }
        drop(part);
        fs::remove_file(&separate)?;
    }
    Ok(())
}
