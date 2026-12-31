//! Read only the bounded settings banner from a pinned offline SVT process.
//! Never forward child diagnostics into a project report.
use std::io::{self, Read};

const MAX_LOG: u64 = 256 * 1024;

fn bad() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "missing, ambiguous or overridden offline SVT settings")
}

pub(super) fn read(input: impl Read, expected: u8, crf: u8, tiered: bool) -> io::Result<String> {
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
            let v = v.trim();
            let v = v.strip_prefix('v').unwrap_or(v);
            if (tiered && v != crate::SVT_VERSION)
                || v.len() > 48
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
            if number != expected.to_string()
                || (tiered && tune != "VQ")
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
            let value = value.trim();
            let integer = match value.split_once('.') {
                Some((whole, fraction)) if tiered && !fraction.is_empty() && fraction.bytes().all(|b| b == b'0') => whole,
                _ => value,
            };
            let reported = integer.parse::<u8>().map_err(|_| bad())?;
            if mode.trim() != "CRF" || reported != crf || rate.replace(reported).is_some() {
                return Err(bad());
            }
        }
    }
    Ok(format!("SVT {} reports preset {expected}, tune {}, random access, CRF {}", version.ok_or_else(bad)?, preset.ok_or_else(bad)?, rate.ok_or_else(bad)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiered_readback_requires_the_pinned_release_and_requested_controls() {
        let banner = format!(
            "SVT-AV1 Encoder Lib v{}\nSVT [config]: preset / tune / pred struct : 6 / VQ / random access\nSVT [config]: BRC mode / rate factor : CRF / 28\n",
            crate::SVT_VERSION
        );
        assert!(read(banner.as_bytes(), 6, 28, true).is_ok());
        assert!(read(banner.replace("/ 28", "/ 28.00").as_bytes(), 6, 28, true).is_ok());
        assert!(read(banner.replace("/ 28", "/ 28.25").as_bytes(), 6, 28, true).is_err());
        for wrong in [banner.replace(crate::SVT_VERSION, "4.0.0"), banner.replace("6 /", "8 /"), banner.replace("VQ", "PSNR"), banner.replace("28", "30")] {
            assert!(read(wrong.as_bytes(), 6, 28, true).is_err());
        }
    }

    #[test]
    fn ten_bit_writer_refuses_high_bits_before_sending_any_plane() {
        use crate::{I420, Provider, Request, SvtColor, SvtTier};
        let request = Request {
            provider: Provider::SvtAv1Tier { tier: SvtTier::Balanced, color: SvtColor::Bt2020Pq, ram_bytes: 8 << 30 },
            width: 64,
            height: 64,
            fps_num: 30,
            fps_den: 1,
            frames: 60,
            keyint: 60,
            target_kbps: 0,
            threads: 4,
        };
        let mut picture = I420 { pts: 0, y: vec![0; 8192], u: vec![0; 2048], v: vec![0; 2048] };
        let mut out = Vec::new();
        let started = super::super::AtomicU32::new(0);
        picture.v[1] = 4;
        assert!(super::super::write_picture(&mut out, &picture, request, 0, &started).is_err());
        assert!(out.is_empty());
        picture.v[1] = 3;
        super::super::write_picture(&mut out, &picture, request, 0, &started).unwrap();
        assert_eq!(out.len(), request.plane_bytes().iter().sum::<usize>());
    }

    #[test]
    fn reject_remapped_or_unconfirmed_offline_controls() {
        let banner = "Svt[info]: SVT [version]: SVT-AV1 Encoder Lib v1.7.0\nSvt[info]: SVT [config]: preset / tune / pred struct : 10 / PSNR / random access\nSvt[info]: SVT [config]: BRC mode / rate factor : CRF / 19\n";
        let summary = read(banner.as_bytes(), 10, 19, false).unwrap();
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
            assert!(read(wrong.as_bytes(), 10, 19, false).is_err());
        }
    }
}
