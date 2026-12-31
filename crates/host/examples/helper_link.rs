//! Linux video-only, file-backed linker exercise. All inputs are trusted operator settings.
#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::fs::File;
    use std::io::{BufWriter, Read, Write};
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;
    use std::sync::atomic::AtomicBool;

    use craft_media::isobmff as mov;
    use effectcraft_export::{HardwareCodec, HardwareRequest};
    use effectcraft_host::hardware::{HelperLinker, ShotInput};
    use effectcraft_software::{SvtColor, SvtTier};

    let [_, api, program, source, destination, width, height, num, den, count, kbps, gop, cuts]: [String; 13] = std::env::args()
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| "expected API@sha256:HEX PROGRAM INPUT OUTPUT W H NUM DEN FRAMES KBPS_OR_qQUALITY_OR_--svt-tier=NAME:RAM_MIB KEYINT CUTS_OR_DASH")?;
    let (recipe, _) = api.split_once('@').ok_or("missing pin")?;
    let (codec, bit_depth) = match recipe {
        "ffmpeg-x265" | "kvazaar" => (HardwareCodec::Hevc, 8),
        "ffmpeg-x265-10" => (HardwareCodec::Hevc, 10),
        "ffmpeg-aom-rt8" | "svt-av1" | "svt-av1-offline" | "aom-av1-good6" => (HardwareCodec::Av1, 8),
        _ => return Err("unknown shot recipe".into()),
    };
    let count = count.parse::<u32>()?;
    let tier = kbps.strip_prefix("--svt-tier=");
    let quality = if recipe == "svt-av1-offline" && tier.is_none() {
        Some(kbps.strip_prefix('q').ok_or("offline AV1 expects q1 through q100")?.parse::<u8>()?)
    } else {
        None
    };
    let mut movie = HardwareRequest {
        codec,
        bit_depth,
        width: width.parse()?,
        height: height.parse()?,
        frames: u64::from(count),
        rate: [num.parse()?, den.parse()?],
        bitrate_kbps: if quality.is_some() || tier.is_some() { 0 } else { kbps.parse()? },
        quality,
        keyint: gop.parse()?,
        primaries: 1,
        matrix: 1,
        transfer: 1,
    };
    let mut linker = if let Some(spec) = tier {
        if recipe != "svt-av1-offline" {
            return Err("tiers require svt-av1-offline".into());
        }
        let (name, mib) = spec.split_once(':').ok_or("expected --svt-tier=NAME:RAM_MIB")?;
        let tier = match name {
            "draft" => SvtTier::Draft,
            "fast" => SvtTier::Fast,
            "balanced" => SvtTier::Balanced,
            "quality" => SvtTier::Quality,
            "archival" => SvtTier::Archival,
            _ => return Err("unknown SVT tier".into()),
        };
        let ram = u64::from(mib.parse::<u32>()?) << 20;
        let (_, crf) = tier.controls(movie.width, movie.height, SvtColor::Rec709);
        movie.quality = (1..=100).find(|&q| HardwareRequest { quality: Some(q), ..movie }.offline_av1_crf() == Some(crf));
        HelperLinker::new_svt_tier(&api, &program, movie, 128 << 20, tier, ram)?
    } else {
        HelperLinker::new(&api, &program, movie, 128 << 20)?
    };
    let quality = movie.quality;
    let mut ends = if cuts == "-" { Vec::new() } else { cuts.split(',').map(str::parse::<u32>).collect::<Result<Vec<_>, _>>()? };
    if ends.len() >= 1024 || ends.last().is_some_and(|&end| end >= count) {
        return Err("expected interior cuts and at most 1024 shots".into());
    }
    ends.push(count);
    let mut start = 0;
    let stride = (movie.width * movie.height * 3) as usize / if bit_depth == 10 { 1 } else { 2 };
    for &end in &ends {
        let frames = end.checked_sub(start).ok_or("unordered cuts")?;
        if quality.is_some() && (frames < 33 || u64::from(frames) * u64::from(movie.rate[1]) < u64::from(movie.rate[0])) {
            return Err("offline shots need at least one second and 33 pictures".into());
        }
        if frames == 0 || (frames == 1 && end != count) || frames > movie.keyint || (frames as usize) > (512 << 20) / stride {
            return Err("invalid shot or raw shot exceeds 512 MiB".into());
        }
        start = end;
    }
    let mut input = File::open(&source)?;
    let stamp = |m: std::fs::Metadata| (m.dev(), m.ino(), m.len(), m.ctime(), m.ctime_nsec());
    let initial = stamp(input.metadata()?);
    if initial.2 != u64::from(count) * stride as u64 {
        return Err("incorrect raw master length".into());
    }
    let destination = Path::new(&destination);
    let parent = destination.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut stage = tempfile::NamedTempFile::new_in(parent)?;
    let mut mux = mov::Mp4Writer::new(BufWriter::new(stage.as_file_mut()), mov::WriterOptions::new(mov::Brand::Mp4))?;
    let mut track = None;
    let mut reused = 0;
    let mut raw = Vec::new();
    let stop = AtomicBool::new(false);
    start = 0;
    for end in ends {
        let frames = end - start;
        raw.resize(frames as usize * stride, 0);
        input.read_exact(&mut raw)?;
        let source = match recipe {
            "ffmpeg-x265" => ShotInput::Nv12(&raw),
            "ffmpeg-x265-10" => ShotInput::P010Le(&raw),
            _ => ShotInput::I420(&raw),
        };
        let shot = linker.link(frames, source, &stop)?;
        let id = match track {
            Some(id) => id,
            None => {
                let first = HardwareRequest { frames: u64::from(frames), ..movie };
                let entry = if quality.is_some() {
                    first.offline_shot_entry(shot.config, shot.packets)?
                } else {
                    first.closed_shot_entry(shot.config, shot.packets)?
                };
                let id = mux.add_track(mov::TrackConfig::new(entry, movie.rate[0]))?;
                track = Some(id);
                id
            }
        };
        if shot.reused {
            reused += frames;
        }
        // MP4 accumulates the sample durations continuously across every
        // cut. Local decode time is zero-based and composition offset is zero.
        for packet in shot.packets {
            mux.write_sample(id, mov::WriteSample { data: &packet.data, duration: movie.rate[1], composition_offset: 0, is_sync: packet.key })?;
        }
        start = end;
    }
    mux.finish()?.flush()?;
    stage.as_file().sync_all()?;
    if stamp(input.metadata()?) != initial || stamp(std::fs::metadata(&source)?) != initial {
        return Err("raw master changed during linking".into());
    }
    stage.persist_noclobber(destination)?;
    if let Some(q) = quality {
        eprintln!("prediction=random-access rate_mode=crf cuts={cuts}");
        println!("{api} q{q} {}x{} b{bit_depth} frames={count} reused={reused}", movie.width, movie.height);
        if let Some(spec) = tier {
            eprintln!("svt_tier={spec}");
        }
        return Ok(());
    }
    let mode = match recipe {
        "svt-av1" | "aom-av1-good6" | "ffmpeg-aom-rt8" => "cbr",
        _ => "target-bitrate",
    };
    eprintln!("prediction=low-delay rate_mode={mode} cuts={cuts}");
    println!("{api} k{} {}x{} b{bit_depth} frames={count} reused={reused}", movie.bitrate_kbps, movie.width, movie.height);
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() -> Result<(), &'static str> {
    Err("helper_link requires Linux")
}
