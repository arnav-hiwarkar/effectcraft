use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::{Command, Stdio};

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
    let mut first_shown = false;
    let mut packets = 0_u64;
    let mut coded = 0;
    let mut displayed = 0;
    let mut scaled = 0;
    let mut denominators = 0;
    for line in reader.lines() {
        let line = line?;
        if !line.contains("[trace_headers @") {
            continue;
        }
        // Ignore container extradata. Only an in-band sequence can establish
        // a fresh decoder at an interior boundary of the joined movie.
        if line.contains("Packet:") {
            packets += 1;
        }
        if packets == 0 {
            continue;
        }
        let Some((field, value)) = line.rsplit_once(" = ") else { continue };
        let mut parts = field.split_whitespace().rev();
        let Some(name) = parts.nth(1) else { continue };
        let value = value.trim();
        match name {
            "enable_superres" => {
                if value != (if denom == 8 { "0" } else { "1" }) {
                    return Err("super-resolution sequence flag differs from request".into());
                }
                sequence = true;
            }
            "frame_type" => {
                if !sequence || (coded == 0 && (value != "0" || packets != 1)) {
                    return Err("segment does not start with a sequence and key picture".into());
                }
                if denom != 8 && (scaled != coded || denominators != coded) {
                    return Err("missing scale evidence on a coded reference".into());
                }
                coded += 1_u64;
            }
            "show_existing_frame" if value == "1" && coded == 0 => return Err("segment depends on an earlier reference".into()),
            "show_existing_frame" | "show_frame" if value == "1" => {
                first_shown |= name == "show_frame" && coded == 1 && packets == 1;
                displayed += 1_u64;
            }
            "use_superres" if value == "1" => scaled += 1_u64,
            "coded_denom" => {
                if value.parse::<u8>()?.checked_add(9) != Some(denom) {
                    return Err("super-resolution denominator differs from request".into());
                }
                denominators += 1_u64;
            }
            _ => {}
        }
    }
    let expected = if denom == 8 { 0 } else { coded };
    if !sequence || !first_shown || packets != frames || displayed != frames || scaled != expected || denominators != expected {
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
        for (x, y) in a.as_chunks::<2>().0.iter().zip(b.as_chunks::<2>().0.iter()) {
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

/// Check presentation order independently of the packet timestamps and the
/// raw byte count. Two different display geometries can have the same area.
fn presentation(input: &Path, fmt: &Format, shots: &[Segment], frames: u64) -> Result<()> {
    let probe = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "frame=pts,key_frame,width,height,pix_fmt", "-of", "compact=p=0:nk=0"])
        .arg(input)
        .stdin(Stdio::null())
        .output()?;
    if !probe.status.success() || !probe.stderr.is_empty() {
        return Err("failed to probe joined AV1 timeline".into());
    }
    let mut starts = shots.iter().map(|shot| shot.frames.start).peekable();
    let mut count = 0_u64;
    for line in std::str::from_utf8(&probe.stdout)?.lines().filter(|line| !line.is_empty()) {
        let field = |name: &str| line.split('|').filter_map(|part| part.split_once('=')).find(|(key, _)| *key == name).map(|(_, value)| value);
        if field("pts").and_then(|s| s.parse().ok()) != Some(count)
            || field("width").and_then(|s| s.parse().ok()) != Some(fmt.w)
            || field("height").and_then(|s| s.parse().ok()) != Some(fmt.h)
            || field("pix_fmt") != Some(fmt.pixel_format())
            || (starts.next_if_eq(&count).is_some() && field("key_frame") != Some("1"))
        {
            return Err(format!("unexpected displayed frame or missing shot key at {count}").into());
        }
        count += 1;
    }
    if count != frames || starts.next().is_some() {
        return Err("incomplete displayed timeline".into());
    }
    Ok(())
}

pub(super) fn join(dir: &Path, fmt: &Format, segments: &[Segment], owners: &[usize], choices: &[usize], frames: u64, joined: &Path) -> Result<()> {
    if owners.len() != segments.len() || choices.len() != segments.len() {
        return Err("incomplete shot selection".into());
    }
    let selected = segments.iter().zip(owners).zip(choices).map(|((shot, &owner), &slot)| (shot, owner, slot));
    let mut movie = File::create_new(joined)?;
    for (shot, owner, slot) in selected.clone() {
        let setting = shot.trials[slot].setting;
        let width = setting.coded_width(fmt.w as u32).ok_or("invalid AV1 denominator")?;
        eprintln!("selected {:?} {setting:?} coded={width}x{} class={:?}", shot.frames, fmt.h, shot.class);
        append(&candidate(dir, owner, slot), &mut movie, fmt, shot, frames)?;
    }
    movie.sync_all()?;
    drop(movie);
    presentation(joined, fmt, segments, frames)?;
    let decoded = dir.join("joined.yuv");
    fmt.decode(joined, &decoded, frames)?;
    compare(&decoded, fmt.frame_bytes(), selected, |owner, slot, count, output| fmt.decode(&candidate(dir, owner, slot), output, count))
}

// The first occurrence of each selected IVF must match a standalone decode.
// Later occurrences must match that verified range in the joined file. A
// different slot of the same source still needs its own independent decode.
fn compare<'a>(
    decoded: &Path,
    frame_bytes: usize,
    selected: impl Iterator<Item = (&'a Segment, usize, usize)>,
    mut decode: impl FnMut(usize, usize, u64, &Path) -> Result<()>,
) -> Result<()> {
    let mut whole = File::open(decoded)?;
    let separate = decoded.with_file_name("separate.yuv");
    let mut verified = BTreeMap::new();
    let mut a = vec![0; frame_bytes];
    let mut b = vec![0; frame_bytes];
    for (shot, owner, slot) in selected {
        let count = shot.frames.end - shot.frames.start;
        let key = (owner, slot, count);
        let prior = verified.get(&key).copied();
        let mut part = if let Some(offset) = prior {
            // A cloned descriptor would share the sequential reader's cursor.
            let mut earlier = File::open(decoded)?;
            earlier.seek(SeekFrom::Start(offset))?;
            earlier
        } else {
            decode(owner, slot, count, &separate)?;
            File::open(&separate)?
        };
        for frame in shot.frames.clone() {
            whole.read_exact(&mut a)?;
            part.read_exact(&mut b)?;
            if a != b {
                return Err(format!("joined decode changed picture {frame}").into());
            }
        }
        if prior.is_none() {
            drop(part);
            fs::remove_file(&separate)?;
            verified.insert(key, shot.frames.start * frame_bytes as u64);
        }
    }
    eprintln!("standalone_decodes={}", verified.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_slot_needs_a_separate_decode_and_a_repeat_still_checks_every_picture() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let movie = dir.path().join("joined.yuv");
        let shots = [0, 2, 4].map(|start| Segment { frames: start..start + 2, class: crate::Class::Blur, trials: vec![] });
        let selected = shots.iter().zip([0, 1, 0]).map(|(shot, slot)| (shot, 0, slot));
        let mut calls = Vec::new();
        let mut decode = |owner, slot, _, file: &Path| -> Result<()> {
            calls.push((owner, slot));
            fs::write(file, if slot == 0 { [1, 2] } else { [3, 4] })?;
            Ok(())
        };
        fs::write(&movie, [1, 2, 3, 4, 1, 2])?;
        compare(&movie, 1, selected.clone(), &mut decode)?;
        fs::write(&movie, [1, 2, 3, 4, 1, 9])?;
        let error = compare(&movie, 1, selected, &mut decode).unwrap_err();
        assert!(error.to_string().contains("picture 5"));
        assert_eq!(calls, [(0, 0), (0, 1), (0, 0), (0, 1)]);
        Ok(())
    }

    #[test]
    fn missing_inter_scale_or_a_different_key_denom_cannot_pass_on_the_requested_flags() {
        // Synthetic fields generated here from the AV1 syntax, no media fixture.
        let line = |field, value| format!("[trace_headers @ test] 0 {field} bits = {value}\n");
        let packet = "[trace_headers @ test] Packet: 1 bytes\n";
        let prefix = format!("{packet}{}{}{}", line("enable_superres", 1), line("frame_type", 0), line("show_frame", 1));
        let scale = format!("{}{}", line("use_superres", 1), line("coded_denom", 3));
        let inter = format!("{packet}{}{}", line("frame_type", 1), line("show_frame", 1));
        let complete = format!("{prefix}{scale}{inter}{scale}");
        assert!(trace(complete.as_bytes(), 12, 2).is_ok());
        assert!(trace(complete.as_bytes(), 10, 2).is_err());
        assert!(trace(format!("{prefix}{scale}{inter}").as_bytes(), 12, 2).is_err());
        assert!(trace(format!("{prefix}{scale}{scale}{inter}").as_bytes(), 12, 2).is_err());
        assert!(trace(format!("{}{packet}{}", line("enable_superres", 0), line("frame_type", 0)).as_bytes(), 8, 1).is_err());
    }

    #[test]
    fn plane_error_is_comparable_across_depths_and_refuses_high_bits() {
        assert_eq!(mae(&[16, 30], &[18, 31], 8).unwrap(), mae(&[64, 0, 120, 0], &[72, 0, 124, 0], 10).unwrap());
        assert!(mae(&[0, 4], &[0, 0], 10).is_err());
    }
}
