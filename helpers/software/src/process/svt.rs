//! Read only the bounded settings banner from a pinned offline SVT process.
//! Never forward child diagnostics into a project report.
use std::io::{self, Read};

const MAX_LOG: u64 = 256 * 1024;

fn bad() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "missing, ambiguous or overridden offline SVT settings")
}

pub(super) fn read(input: impl Read, crf: u8) -> io::Result<String> {
    let mut text = String::new();
    input.take(MAX_LOG + 1).read_to_string(&mut text)?;
    if text.len() as u64 > MAX_LOG {
        return Err(bad());
    }
    let mut version = None;
    let mut preset = None;
    let mut rate = None;
    for line in text.lines() {
        if let Some((_, v)) = line.split_once("SVT-AV1 Encoder Lib ") {
            let v = v.trim().trim_start_matches('v');
            if v.len() > 48
                || !v.starts_with(|c: char| c.is_ascii_digit())
                || !v.bytes().all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b))
                || version.replace(v).is_some()
            {
                return Err(bad());
            }
        }
        let Some((_, row)) = line.split_once("SVT [config]:") else { continue };
        let Some((key, value)) = row.split_once(':') else { continue };
        if key.trim() == "preset / tune / pred struct" {
            let mut parts = value.split('/').map(str::trim);
            let number = parts.next().ok_or_else(bad)?;
            let tune = parts.next().ok_or_else(bad)?;
            if number != "10"
                || tune.is_empty()
                || tune.len() > 32
                || !tune.bytes().all(|b| b.is_ascii_alphanumeric() || b" -_".contains(&b))
                || parts.next() != Some("random access")
                || parts.next().is_some()
                || preset.replace(tune).is_some()
            {
                return Err(bad());
            }
        } else if key.trim().starts_with("BRC mode") {
            let (mode, value) = value.split_once('/').ok_or_else(bad)?;
            let reported = value.trim().parse::<u8>().map_err(|_| bad())?;
            if mode.trim() != "CRF" || reported != crf || rate.replace(reported).is_some() {
                return Err(bad());
            }
        }
    }
    Ok(format!("SVT {} reports preset 10, tune {}, random access, CRF {}", version.ok_or_else(bad)?, preset.ok_or_else(bad)?, rate.ok_or_else(bad)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_remapped_or_unconfirmed_offline_controls() {
        let banner = "Svt[info]: SVT [version]: SVT-AV1 Encoder Lib v1.7.0\nSvt[info]: SVT [config]: preset / tune / pred struct : 10 / PSNR / random access\nSvt[info]: SVT [config]: BRC mode / rate factor : CRF / 19\n";
        let summary = read(banner.as_bytes(), 19).unwrap();
        assert!(summary.contains("1.7.0") && summary.contains("PSNR"));
        for wrong in [
            banner.replace("10 /", "8 /"),
            banner.replace("random access", "low delay"),
            banner.replace("CRF", "CQP"),
            banner.replace("19", "22"),
            banner.repeat(2),
            banner.replace("SVT [config]", "ignored"),
            format!("{banner}{}", "x".repeat(MAX_LOG as usize)),
        ] {
            assert!(read(wrong.as_bytes(), 19).is_err());
        }
    }
}
