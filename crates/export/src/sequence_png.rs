//! Native whole-frame PNG. The output module chooses this writer explicitly.
//! Compress one zlib stream, even when it spans several IDAT chunks.

use std::io::Write;

use image::ExtendedColorType;
use libdeflater::{CompressionLvl, Compressor};

use crate::{ExportError, Result, io};

fn chunk(file: &mut impl Write, kind: &[u8; 4], payload: &[u8]) -> Result<()> {
    let len = u32::try_from(payload.len()).map_err(io)?;
    let mut crc = crc32fast::Hasher::new();
    crc.update(kind);
    crc.update(payload);
    file.write_all(&len.to_be_bytes()).map_err(io)?;
    file.write_all(kind).map_err(io)?;
    file.write_all(payload).map_err(io)?;
    file.write_all(&crc.finalize().to_be_bytes()).map_err(io)
}

fn buffer(bytes: usize) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    data.try_reserve_exact(bytes).map_err(|e| ExportError::Encode(format!("PNG buffer allocation failed ({e})")))?;
    data.resize(bytes, 0);
    Ok(data)
}

pub(crate) fn write(file: &mut impl Write, data: &[u8], w: u32, h: u32, ct: ExtendedColorType) -> Result<()> {
    let (depth, color, stride): (u8, u8, usize) = match ct {
        ExtendedColorType::L8 => (8, 0, 1),
        ExtendedColorType::Rgb8 => (8, 2, 3),
        ExtendedColorType::Rgba8 => (8, 6, 4),
        ExtendedColorType::L16 => (16, 0, 2),
        ExtendedColorType::Rgb16 => (16, 2, 6),
        ExtendedColorType::Rgba16 => (16, 6, 8),
        _ => return Err(ExportError::Unsupported(format!("unsupported PNG samples {ct:?}"))),
    };
    let invalid = || ExportError::Encode("Invalid PNG dimensions or sample count".into());
    let row = (w as usize).checked_mul(stride).ok_or_else(invalid)?;
    if w == 0 || h == 0 || row.checked_mul(h as usize) != Some(data.len()) {
        return Err(invalid());
    }
    let mut filtered = buffer(data.len().checked_add(h as usize).ok_or_else(invalid)?)?;
    for (y, (source, line)) in data.chunks_exact(row).zip(filtered.chunks_exact_mut(row + 1)).enumerate() {
        // Up on equal rows encodes a row of zeros, already initialized.
        if y > 0 && source == &data[(y - 1) * row..y * row] {
            line[0] = 2;
            continue;
        }
        // Sub predicts from the pixel to the left, byte by byte. Reorder
        // native deep samples to network order while taking the differences.
        line[0] = 1;
        let samples = &mut line[1..];
        if depth == 16 && cfg!(target_endian = "little") {
            for (i, pair) in samples.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let j = i * 2;
                let delta = |k: usize| source[k].wrapping_sub(if k < stride { 0 } else { source[k - stride] });
                *pair = [delta(j + 1), delta(j)];
            }
        } else {
            samples[..stride].copy_from_slice(&source[..stride]);
            for ((out, &pixel), &left) in samples[stride..].iter_mut().zip(&source[stride..]).zip(source) {
                *out = pixel.wrapping_sub(left);
            }
        }
    }
    let level = CompressionLvl::new(1).map_err(|e| ExportError::Encode(format!("PNG compression level {e:?}")))?;
    let mut compressor = Compressor::new(level);
    let mut compressed = buffer(compressor.zlib_compress_bound(filtered.len()))?;
    let count = compressor.zlib_compress(&filtered, &mut compressed).map_err(|e| ExportError::Encode(format!("PNG compression failed ({e:?})")))?;
    drop(filtered);

    let mut header = [0; 13];
    header[..4].copy_from_slice(&w.to_be_bytes());
    header[4..8].copy_from_slice(&h.to_be_bytes());
    header[8] = depth;
    header[9] = color;
    file.write_all(b"\x89PNG\r\n\x1a\n").map_err(io)?;
    chunk(file, b"IHDR", &header)?;
    for part in compressed[..count].chunks(1 << 20) {
        chunk(file, b"IDAT", part)?;
    }
    chunk(file, b"IEND", &[])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sub_and_repeated_rows_round_trip_all_native_sample_layouts() -> std::result::Result<(), Box<dyn std::error::Error>> {
        use ExtendedColorType::{L8, L16, Rgb8, Rgb16, Rgba8, Rgba16};
        for (ct, stride) in [(L8, 1), (Rgb8, 3), (Rgba8, 4), (L16, 2), (Rgb16, 6), (Rgba16, 8)] {
            for width in [1, 257] {
                let row = width * stride;
                let mut samples: Vec<u8> = (0..3 * row).map(|i| (i * 73 + i / 11) as u8).collect();
                samples.copy_within(..row, row);
                let mut bytes = Vec::new();
                write(&mut bytes, &samples, width as u32, 3, ct)?;
                let decoded = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)?;
                assert_eq!((decoded.width(), decoded.height()), (width as u32, 3));
                assert_eq!(ExtendedColorType::from(decoded.color()), ct);
                assert!(decoded.as_bytes() == samples, "sample change in {ct:?}");
            }
        }
        Ok(())
    }

    #[test]
    fn short_input_and_short_destination_fail() {
        let mut file = Vec::new();
        assert!(write(&mut file, &[7; 5], 1, 1, ExtendedColorType::Rgb16).is_err());
        assert!(file.is_empty());
        let mut limited = [0; 40];
        assert!(write(&mut limited.as_mut_slice(), &[7; 6], 1, 1, ExtendedColorType::Rgb16).is_err());
    }
}
