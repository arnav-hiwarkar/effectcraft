//! Headerless I420 cannot distinguish a different native format, shape or
//! presentation clock with the same byte count. Check producer evidence first.
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::path::Path;

use super::{Source, invalid};

fn field<'a>(line: &'a str, key: &str) -> io::Result<Option<&'a str>> {
    let mut hits = line.split('|').filter_map(|s| s.split_once('=')).filter(|(name, _)| *name == key);
    let value = hits.next().map(|(_, v)| v);
    if hits.next().is_some() {
        return Err(invalid("duplicate native video field"));
    }
    Ok(value)
}

fn number<T: std::str::FromStr>(s: Option<&str>) -> io::Result<T> {
    s.and_then(|v| v.parse().ok()).ok_or_else(|| invalid("missing or invalid native video number"))
}

struct Timeline {
    num: u32,
    den: u32,
    start: i64,
    durations: Vec<u64>,
}

fn read(source: &Source, input: impl BufRead) -> io::Result<Timeline> {
    let mut stream = None;
    let mut start = None;
    let mut durations = Vec::new();
    let mut elapsed = 0_u64;
    for line in input.lines() {
        let line = line?;
        if line.is_empty() {
            continue;
        }
        if number::<u32>(field(&line, "width")?)? != source.width || number::<u32>(field(&line, "height")?)? != source.height {
            return Err(invalid("native geometry differs from I420 row"));
        }
        if field(&line, "pix_fmt")? != Some("yuv420p") {
            return Err(invalid("expected native 8-bit yuv420p"));
        }
        if line.starts_with("stream|") && stream.is_none() {
            let (n, d) = field(&line, "time_base")?.and_then(|s| s.split_once('/')).ok_or_else(|| invalid("missing native time base"))?;
            let (num, den) = (number::<u32>(Some(n))?, number::<u32>(Some(d))?);
            if num == 0 || den == 0 {
                return Err(invalid("zero native time base"));
            }
            let ticks = field(&line, "duration_ts")?.map(|v| number::<u64>(Some(v))).transpose()?;
            stream = Some((num, den, ticks));
        } else if line.starts_with("frame|") && durations.len() < source.frames as usize {
            let pts = number::<i64>(field(&line, "pts")?)?;
            let packet = field(&line, "pkt_duration")?;
            let duration = number::<u64>(field(&line, "duration")?.or(packet))?;
            if packet.is_some() && number::<u64>(packet)? != duration {
                return Err(invalid("conflicting native frame durations"));
            }
            if duration == 0 || i128::from(pts) != i128::from(*start.get_or_insert(pts)) + i128::from(elapsed) {
                return Err(invalid("noncontiguous native frame timeline"));
            }
            elapsed = elapsed.checked_add(duration).ok_or_else(|| invalid("native duration overflow"))?;
            durations.push(duration);
        } else {
            return Err(invalid("unexpected frame, stream or record in native video receipt"));
        }
    }
    let (num, den, ticks) = stream.ok_or_else(|| invalid("missing native stream"))?;
    if durations.len() != source.frames as usize || ticks.is_some_and(|v| v != elapsed) {
        return Err(invalid("native frame count or stream duration mismatch"));
    }
    Ok(Timeline { num, den, start: start.ok_or_else(|| invalid("empty timeline"))?, durations })
}

fn aligned(a: &Timeline, b: &Timeline) -> bool {
    // Each factor is a product of two u32 values. Multiplying by a 64-bit
    // tick count fits exactly in 128 bits, even for different track clocks.
    let left = u64::from(a.num) * u64::from(b.den);
    let right = u64::from(b.num) * u64::from(a.den);
    i128::from(a.start) * i128::from(left) == i128::from(b.start) * i128::from(right)
        && a.durations.iter().map(|&d| u128::from(d) * u128::from(left)).eq(b.durations.iter().map(|&d| u128::from(d) * u128::from(right)))
}

pub(super) fn verify(source: &Source, decoded: &Path) -> io::Result<()> {
    let receipt = |path: &Path| {
        let mut name = path.as_os_str().to_owned();
        name.push(".ffprobe");
        let file = File::open(&name).map_err(|e| io::Error::new(e.kind(), format!("cannot open native receipt {name:?}: {e}")))?;
        read(source, BufReader::new(file))
    };
    if !aligned(&receipt(&source.reference)?, &receipt(decoded)?) {
        return Err(invalid("reference and decoded presentation times differ"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Original two-picture example, with the same 30000/1001 cadence
    // expressed in different time bases and in both ffprobe field orders.
    const FORMAT: &str = "width=128|height=64|pix_fmt=yuv420p";

    fn log(scale: u32) -> String {
        format!(
            "frame|{FORMAT}|pts=0|duration={scale}\nframe|pts={scale}|duration={scale}|{FORMAT}\nstream|{FORMAT}|time_base=1001/{}|duration_ts={}\n",
            30000 * scale,
            2 * scale
        )
    }

    #[test]
    fn native_receipts_compare_the_last_duration_and_every_presentation_boundary() {
        let source = Source::new("128", "64", "2", "ref").unwrap();
        let parse = |s: &str| read(&source, s.as_bytes()).unwrap();
        let a = parse(&log(1));
        let b = log(3);
        assert!(aligned(&a, &parse(&b.replace("duration=", "pkt_duration="))));
        for changed in [
            b.replace("90000", "90001"),
            b.replace("pts=3|duration=3", "pts=3|duration=4").replace("duration_ts=6", "duration_ts=7"),
            b.replacen("duration=3", "duration=2", 1).replace("pts=3|duration=3", "pts=2|duration=4"),
            b.replace("pts=0", "pts=1").replace("pts=3", "pts=4"),
        ] {
            assert!(!aligned(&a, &parse(&changed)), "{changed}");
        }
    }

    #[test]
    fn native_receipts_reject_equal_byte_shape_and_precision_aliases_and_partial_timelines() {
        let source = Source::new("128", "64", "2", "ref").unwrap();
        let good = log(1);
        for bad in [
            good.replace("width=128|height=64", "width=64|height=128"),
            good.replacen("yuv420p", "yuv420p10le", 1),
            good.replace("pts=1", "pts=0"),
            good.replace("pts=1", "pts=1|pkt_duration=2"),
            good.replace("duration_ts=2", "duration_ts=3"),
            good.replace("1001/30000", "1001/0"),
            good.replace("pts=1", "pts=1|pts=2"),
            good.lines().skip(1).collect::<Vec<_>>().join("\n"),
            format!("{good}frame|{FORMAT}|pts=2|duration=1\n"),
        ] {
            assert!(read(&source, bad.as_bytes()).is_err(), "{bad}");
        }
    }
}
