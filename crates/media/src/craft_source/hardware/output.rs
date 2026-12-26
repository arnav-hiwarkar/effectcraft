//! The raw video and framecrc pipes are independent. Pair them only after
//! complete drain, including the pictures before the requested sample.
use std::io::{self, Read};
use std::sync::Arc;

use craft_color::ColorInfo;
use craft_frame::{Chroma, PixelData, VideoFrame};
use effectcraft_time::Tick;

use super::{Batch, CLOCK, Format};

pub(super) struct Output {
    pub frames: Vec<VideoFrame>,
    sums: Vec<u32>,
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
    let mut sums = buffer(batch.end - batch.start)?;
    for index in batch.start..batch.end {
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
    Ok(Output { frames, sums })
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
        for (ordinal, sum) in self.sums.into_iter().enumerate() {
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
