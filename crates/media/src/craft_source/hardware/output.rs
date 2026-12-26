//! The raw video and framecrc pipes are independent. Pair them only after
//! complete drain. A trimmed run keeps the original fragment ordinals.
use std::io::{self, Read};
use std::sync::Arc;

use craft_color::ColorInfo;
use craft_frame::{Chroma, PixelData, VideoFrame};
use effectcraft_time::Tick;

use super::{Batch, CLOCK, Format};

pub(super) struct Output {
    pub frames: Vec<VideoFrame>,
    sums: Vec<u32>,
    first_ordinal: usize,
}

fn invalid() -> io::Error {
    io::Error::other("invalid hardware frame or timing receipt")
}

fn buffer<T>(len: usize) -> io::Result<Vec<T>> {
    let mut v = Vec::new();
    v.try_reserve_exact(len).map_err(io::Error::other)?;
    Ok(v)
}

// framecrc's Adler checksum starts both accumulators at zero.
fn checksum(bytes: &[u8]) -> u32 {
    let (mut a, mut b) = (0u32, 0u32);
    for chunk in bytes.chunks(4096) {
        for &value in chunk {
            a += u32::from(value);
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    (b << 16) | a
}

fn planes(format: Format, mut raw: Vec<u8>) -> io::Result<PixelData> {
    let pixels = format.width as usize * format.height as usize;
    if format.ten {
        // P010 is high-aligned little endian. Never mask off unexpected precision.
        let mut y = buffer(pixels)?;
        let (mut u, mut v) = (buffer(pixels / 4)?, buffer(pixels / 4)?);
        let code = |pair: &[u8]| {
            let word = u16::from_le_bytes([pair[0], pair[1]]);
            (word & 63 == 0).then_some(word >> 6).ok_or_else(invalid)
        };
        let (luma, uv) = raw.split_at(pixels * 2);
        for pair in luma.chunks_exact(2) {
            y.push(code(pair)?);
        }
        for pair in uv.chunks_exact(4) {
            u.push(code(pair)?);
            v.push(code(&pair[2..])?);
        }
        Ok(PixelData::Yuv16 { planes: [Arc::new(y), Arc::new(u), Arc::new(v)], chroma: Chroma::C420, bits: 10, alpha: None })
    } else {
        let (mut cb, mut cr) = (buffer(pixels / 4)?, buffer(pixels / 4)?);
        for pair in raw[pixels..].chunks_exact(2) {
            cb.push(pair[0]);
            cr.push(pair[1]);
        }
        raw.truncate(pixels);
        raw.shrink_to_fit();
        Ok(PixelData::Yuv8 { planes: [Arc::new(raw), Arc::new(cb), Arc::new(cr)], chroma: Chroma::C420, alpha: None })
    }
}

pub(super) fn read(batch: Batch, mut pipe: impl Read) -> io::Result<Output> {
    let format = batch.format;
    let mut frames = buffer(batch.end - batch.target)?;
    let mut sums = buffer(batch.end - batch.download)?;
    for index in batch.download..batch.end {
        let mut raw = buffer(format.bytes())?;
        raw.resize(format.bytes(), 0);
        pipe.read_exact(&mut raw)?;
        sums.push(checksum(&raw));
        if index >= batch.target {
            frames.push(VideoFrame {
                width: format.width,
                height: format.height,
                data: planes(format, raw)?,
                color: ColorInfo::REC709,
                par: (1, 1),
                pts: Tick::ZERO,
            });
        }
    }
    if pipe.read(&mut [0])? != 0 {
        return Err(invalid());
    }
    Ok(Output { frames, sums, first_ordinal: batch.download - batch.start })
}

impl Output {
    pub(super) fn verify(self, format: Format, receipt: &[u8]) -> io::Result<Vec<VideoFrame>> {
        let text = std::str::from_utf8(receipt).map_err(|_| invalid())?;
        let mut lines = text.lines().peekable();
        let mut headers = [false; 4];
        while let Some(line) = lines.next_if(|s| s.starts_with('#')) {
            let (key, value) = line.split_once(':').ok_or_else(invalid)?;
            let value = value.trim();
            let (slot, valid) = match key {
                "#tb 0" => (0, value == format!("1/{CLOCK}")),
                "#codec_id 0" => (1, value == "rawvideo"),
                "#dimensions 0" => (2, value == format!("{}x{}", format.width, format.height)),
                "#sar 0" => (3, matches!(value, "1/1" | "0/1")),
                "#software" | "#media_type 0" => continue,
                _ => return Err(invalid()),
            };
            if !valid || std::mem::replace(&mut headers[slot], true) {
                return Err(invalid());
            }
        }
        if !headers.into_iter().all(|seen| seen) || !text.ends_with('\n') {
            return Err(invalid());
        }
        for (ordinal, sum) in (self.first_ordinal..).zip(self.sums) {
            let mut fields = lines.next().ok_or_else(invalid)?.split(',').map(str::trim);
            for expected in [0, ordinal, ordinal, 1, format.bytes()] {
                if fields.next().and_then(|s| s.parse::<usize>().ok()) != Some(expected) {
                    return Err(invalid());
                }
            }
            let hex = fields.next().and_then(|s| s.strip_prefix("0x")).ok_or_else(invalid)?;
            if u32::from_str_radix(hex, 16).ok() != Some(sum) || fields.any(|f| !matches!(f, "F=0x1" | "F=0x0")) {
                return Err(invalid());
            }
        }
        if lines.next().is_some() {
            return Err(invalid());
        }
        Ok(self.frames)
    }
}

#[cfg(test)]
mod tests {
    use craft_frame::PixelData;

    use super::{Batch, Format, read};
    use crate::craft_source::hardware::Codec;

    fn batch(ten: bool) -> Batch {
        Batch { format: Format { width: 2, height: 2, codec: Codec::Hevc, ten }, start: 3, download: 3, target: 4, end: 5 }
    }

    // Two synthetic NV12 frames, including the preroll. Adler sums calculated
    // independently from prefix sums of [1..6] and [7..12].
    const RECEIPT: &str = "#tb 0: 1/25\n#codec_id 0: rawvideo\n#dimensions 0: 2x2\n#sar 0: 1/1\n0,0,0,1,6,0x00380015\n0,1,1,1,6,0x00b60039\n";

    #[test]
    fn only_publish_after_matching_preroll_and_final_receipt() {
        let batch = batch(false);
        let raw: Vec<u8> = (1..=12).collect();
        let decode = |text: &str| read(batch, &raw[..])?.verify(batch.format, text.as_bytes());
        let frames = decode(RECEIPT).unwrap();
        let [only] = frames.as_slice() else { panic!("preroll escaped") };
        let PixelData::Yuv8 { planes: [y, cb, cr], .. } = &only.data else { panic!("expected NV12 unpack") };
        assert_eq!(y.as_slice(), &raw[6..10]);
        assert_eq!(cb.as_slice(), &raw[10..11]);
        assert_eq!(cr.as_slice(), &raw[11..]);
        for bad in [
            RECEIPT.replace("1/25", "1/24"),
            RECEIPT.replace("1/1", "4/3"),
            RECEIPT.replace("0,1,1,", "0,1,0,"),
            RECEIPT.replace("00380015", "00380014"),
            RECEIPT.replace("00b60039", "00b60038"),
            format!("{RECEIPT}0,2,2,1,6,0x00000000\n"),
        ] {
            assert!(decode(&bad).is_err(), "invalid receipt accepted");
        }
        assert!(read(batch, &raw[..11]).is_err());
        assert!(read(batch, &[0; 13][..]).is_err());
    }

    #[test]
    fn surface_trim_refuses_rebased_time_and_untrimmed_pixels() {
        let batch = Batch { download: 4, ..batch(false) };
        let raw: Vec<_> = (1..=12).collect();
        let trimmed = RECEIPT.replace("0,0,0,1,6,0x00380015\n", "");
        let decode = |text: &str| read(batch, &raw[6..])?.verify(batch.format, text.as_bytes());
        assert_eq!(decode(&trimmed).unwrap().len(), 1);
        assert!(decode(&trimmed.replace("0,1,1,", "0,0,0,")).is_err());
        assert!(decode(RECEIPT).is_err());
        assert!(read(batch, &raw[..]).is_err());
    }

    #[test]
    fn p010_keeps_low_bits_and_chroma_order_but_rejects_padding_data() {
        let batch = Batch { target: 3, end: 4, ..batch(true) };
        let codes = [0u16, 1, 511, 1023, 513, 1022];
        let mut raw: Vec<_> = codes.into_iter().flat_map(|c| (c << 6).to_le_bytes()).collect();
        let decoded = read(batch, &raw[..]).unwrap();
        let PixelData::Yuv16 { planes: [y, cb, cr], bits: 10, .. } = &decoded.frames[0].data else { panic!("expected ten-bit planes") };
        assert_eq!(y.as_slice(), &codes[..4]);
        assert_eq!(cb.as_slice(), &codes[4..5]);
        assert_eq!(cr.as_slice(), &codes[5..]);
        raw[10] |= 1;
        assert!(read(batch, &raw[..]).is_err());
    }
}
