//! Necessary conditions only. Compare matched exports, in order no-B / B.
//! Decode quality, source identity and independent player checks are separate.
use std::error::Error;
use std::fs::File;
use std::path::Path;

use craft_media::isobmff::{CodecConfig, Mp4File, Track, TrackKind, open};
use craft_media::{ByteSource, ReadSeekSource};
use effectcraft_media::MediaPool;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn track(movie: &Mp4File, kind: TrackKind) -> Result<Option<&Track>> {
    let mut found = movie.tracks.iter().filter(|t| t.kind == kind);
    let first = found.next();
    if found.next().is_some() {
        return Err("multiple tracks of the same kind".into());
    }
    Ok(first)
}

fn audio(a: &Mp4File, b: &Mp4File, left: &impl ByteSource, right: &impl ByteSource) -> Result<()> {
    let (a, b) = match (track(a, TrackKind::Audio)?, track(b, TrackKind::Audio)?) {
        (None, None) => return Ok(()),
        (Some(a), Some(b)) => (a, b),
        _ => return Err("audio track lost or added".into()),
    };
    if a.entries != b.entries || a.timescale != b.timescale || a.edits != b.edits || a.samples.len() != b.samples.len() {
        return Err("different audio format, edit or packet count".into());
    }
    let (mut x, mut y) = ([0; 8192], [0; 8192]);
    for (p, q) in a.samples.iter().zip(&b.samples) {
        if (p.pts, p.dts, p.duration, p.size) != (q.pts, q.dts, q.duration, q.size) {
            return Err("different audio sample clock or size".into());
        }
        for offset in (0..p.size as usize).step_by(x.len()) {
            let n = x.len().min(p.size as usize - offset);
            left.read_at(p.offset.checked_add(offset as u64).ok_or("audio offset overflow")?, &mut x[..n])?;
            right.read_at(q.offset.checked_add(offset as u64).ok_or("audio offset overflow")?, &mut y[..n])?;
            if x[..n] != y[..n] {
                return Err("audio payload changed".into());
            }
        }
    }
    Ok(())
}

/// Work in the track's own integer clock. At each sync point all earlier
/// presentation slots must be filled, even if the key itself is on time.
fn grid(t: &Track, scale: u32, reordered: bool) -> Result<u64> {
    let step = i64::from(t.samples.first().ok_or("empty video")?.duration);
    if step == 0 || scale == 0 || t.timescale == 0 {
        return Err("invalid video clock".into());
    }
    let length = t.samples.len();
    let ticks = length as u128 * step as u128;
    let expected = (ticks * u128::from(scale) + u128::from(t.timescale) / 2) / u128::from(t.timescale);
    if u128::from(t.tkhd_duration) != expected {
        return Err("wrong presentation duration".into());
    }
    match t.edits.as_slice() {
        [] if !reordered && t.edit_offset == 0 => {}
        [edit]
            if edit.media_rate == 65536
                && u128::from(edit.segment_duration) == expected
                && edit.media_time >= 0
                && edit.media_time % step == 0
                && (edit.media_time != 0) == reordered
                && t.edit_offset == -edit.media_time => {}
        _ => return Err("missing or inconsistent reorder edit".into()),
    }
    let mut seen = vec![false; length];
    let (mut whole, mut bytes, mut moved) = (0, 0u64, false);
    for (i, s) in t.samples.iter().enumerate() {
        let time = s.pts.checked_add(t.edit_offset).ok_or("PTS overflow")?;
        let frame = usize::try_from(time / step)?;
        if i64::from(s.duration) != step
            || s.dts != i as i64 * step
            || s.pts < s.dts
            || time % step != 0
            || frame >= length
            || seen[frame]
            || s.size == 0
            || s.description_index != 1
        {
            return Err(format!("invalid sample or presentation permutation at {i}").into());
        }
        if (i == 0 && !s.is_sync) || (s.is_sync && (whole != i || frame != i)) {
            return Err(format!("broken sync boundary at {i}").into());
        }
        seen[frame] = true;
        while seen.get(whole) == Some(&true) {
            whole += 1;
        }
        moved |= frame != i;
        bytes += u64::from(s.size);
    }
    if moved != reordered {
        return Err("expected one in-order control and one genuinely reordered movie".into());
    }
    Ok(bytes)
}

fn seeks(path: &Path, track: &Track) -> Result<()> {
    let footage = effectcraft_media::probe(path)?;
    let linear = MediaPool::new();
    let len = track.samples.len();
    for i in 0..len {
        let at = footage.frame_rate.tick_of(i as i64);
        let expected = linear.frame_at(&footage, at)?;
        if i + 1 == len || track.samples[i.saturating_sub(1)..(i + 2).min(len)].iter().any(|s| s.is_sync) {
            let sought = MediaPool::new().frame_at(&footage, at)?;
            if expected != sought {
                return Err(format!("fresh seek differs from sequential decode at frame {i}").into());
            }
        }
    }
    Ok(())
}

fn main() -> Result<()> {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    let [control, candidate] = &args[..] else { return Err("usage: bframe_pair NO_B.mp4 B.mp4".into()) };
    let left = ReadSeekSource::new(File::open(control)?)?;
    let right = ReadSeekSource::new(File::open(candidate)?)?;
    let (a, b) = (open(&left)?, open(&right)?);
    let x = track(&a, TrackKind::Video)?.ok_or("missing control video")?;
    let y = track(&b, TrackKind::Video)?.ok_or("missing candidate video")?;
    let compatible = match (x.codec(), y.codec()) {
        (Some(CodecConfig::Avc(p)), Some(CodecConfig::Avc(q))) => p.profile == q.profile && p.ext == q.ext,
        (Some(CodecConfig::Hevc(p)), Some(CodecConfig::Hevc(q))) => {
            (p.general_profile_idc, p.bit_depth_luma, p.bit_depth_chroma, p.chroma_format_idc)
                == (q.general_profile_idc, q.bit_depth_luma, q.bit_depth_chroma, q.chroma_format_idc)
        }
        _ => false,
    };
    if !compatible
        || a.timescale != b.timescale
        || x.timescale != y.timescale
        || x.samples.len() != y.samples.len()
        || x.decoded_entry().and_then(|e| e.video.as_ref()) != y.decoded_entry().and_then(|e| e.video.as_ref())
        || x.samples.iter().zip(&y.samples).any(|(p, q)| (p.is_sync, p.duration) != (q.is_sync, q.duration))
    {
        return Err("unmatched format, duration or sync schedule".into());
    }
    let before = grid(x, a.timescale, false)?;
    let after = grid(y, b.timescale, true)?;
    audio(&a, &b, &left, &right)?;
    seeks(Path::new(candidate), y)?;
    println!("video bytes {before} -> {after}, savings {:.3}%", 100.0 * (1.0 - after as f64 / before as f64));
    if u128::from(after) * 100 > u128::from(before) * 95 {
        return Err("less than 5% video savings".into());
    }
    println!("Timing, native seek and byte gates only. Equal quality and independent decode remain unverified.");
    Ok(())
}
