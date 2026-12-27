//! The raw video and framecrc pipes are independent. Pair them only after
//! complete drain. A trimmed run keeps the original fragment ordinals.
use std::io::{self, Read};
use std::sync::Arc;
use std::time::{Duration, Instant};

use craft_color::ColorInfo;
use craft_frame::{Chroma, PixelData, VideoFrame};
use effectcraft_time::Tick;

use super::{Batch, CLOCK, Format};

pub(super) struct Output {
    pub frames: Vec<VideoFrame>,
    sums: Vec<u32>,
    first_ordinal: usize,
    step: usize,
}

fn invalid() -> io::Error {
    io::Error::other("invalid hardware frame or timing receipt")
}

fn buffer<T>(len: usize) -> io::Result<Vec<T>> {
    let mut v = Vec::new();
    v.try_reserve_exact(len).map_err(io::Error::other)?;
    Ok(v)
}

// framecrc starts both Adler accumulators at zero. Each byte contributes to
// b once for every following byte (including itself). Sum independent columns
// so that a whole row can run in parallel without a serial prefix per byte.
fn checksum(previous: u32, bytes: &[u8]) -> u32 {
    const LANES: usize = 8;
    let (mut a, mut b) = (previous & 0xffff, previous >> 16);
    // Even 4096 bytes of 0xff and the largest seed keep b below 2^32.
    for chunk in bytes.chunks(4096) {
        let (rows, tail) = chunk.as_chunks::<LANES>();
        let mut sums = [0u32; LANES];
        let mut prior = [0u32; LANES];
        for row in rows {
            for i in 0..LANES {
                prior[i] += sums[i];
                sums[i] += u32::from(row[i]);
            }
        }
        b += a * (rows.len() * LANES) as u32;
        for i in 0..LANES {
            // Full subsequent rows plus the remainder of the byte's own row.
            b += prior[i] * LANES as u32 + sums[i] * (LANES - i) as u32;
            a += sums[i];
        }
        for &value in tail {
            a += u32::from(value);
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    (b << 16) | a
}

// Read NV12 luma into its final allocation. Everything that needs unpacking
// passes through one reusable block, with each checksum taken in wire order.
// Block boundaries never split a P010 chroma pair.
const BLOCK: usize = 64 * 1024;

struct Download<R> {
    pipe: R,
    scratch: Vec<u8>,
    sum: u32,
}

impl<R: Read> Download<R> {
    fn blocks(&mut self, mut bytes: usize, mut unpack: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
        while bytes != 0 {
            let block = &mut self.scratch[..bytes.min(BLOCK)];
            self.pipe.read_exact(block)?;
            self.sum = checksum(self.sum, block);
            unpack(block)?;
            bytes -= block.len();
        }
        Ok(())
    }

    fn planes(&mut self, format: Format) -> io::Result<PixelData> {
        let pixels = format.width as usize * format.height as usize;
        if format.ten {
            // P010 is high-aligned little endian. Never mask off unexpected precision.
            let mut y = buffer(pixels)?;
            let (mut u, mut v) = (buffer(pixels / 4)?, buffer(pixels / 4)?);
            // Reject the entire unpublished block if any padding bit was set.
            // Independent samples can be unpacked together without branching
            // on every word. Both chroma passes read the same scratch block.
            self.blocks(pixels * 2, |luma| {
                let mut padding = 0;
                y.extend(luma.as_chunks::<2>().0.iter().map(|&pair| {
                    padding |= pair[0];
                    u16::from_le_bytes(pair) >> 6
                }));
                (padding & 63 == 0).then_some(()).ok_or_else(invalid)
            })?;
            self.blocks(pixels, |uv| {
                let mut padding = 0;
                let pairs = uv.as_chunks::<4>().0;
                u.extend(pairs.iter().map(|&[lo, hi, _, _]| {
                    padding |= lo;
                    u16::from_le_bytes([lo, hi]) >> 6
                }));
                v.extend(pairs.iter().map(|&[_, _, lo, hi]| {
                    padding |= lo;
                    u16::from_le_bytes([lo, hi]) >> 6
                }));
                (padding & 63 == 0).then_some(()).ok_or_else(invalid)
            })?;
            Ok(PixelData::Yuv16 { planes: [Arc::new(y), Arc::new(u), Arc::new(v)], chroma: Chroma::C420, bits: 10, alpha: None })
        } else {
            let mut y = buffer(pixels)?;
            y.resize(pixels, 0);
            for block in y.chunks_mut(BLOCK) {
                self.pipe.read_exact(block)?;
                self.sum = checksum(self.sum, block);
            }
            let (mut cb, mut cr) = (buffer(pixels / 4)?, buffer(pixels / 4)?);
            self.blocks(pixels / 2, |uv| {
                let pairs = uv.as_chunks::<2>().0;
                cb.extend(pairs.iter().map(|p| p[0]));
                cr.extend(pairs.iter().map(|p| p[1]));
                Ok(())
            })?;
            Ok(PixelData::Yuv8 { planes: [Arc::new(y), Arc::new(cb), Arc::new(cr)], chroma: Chroma::C420, alpha: None })
        }
    }
}

// Count actual host reads even when cancellation or a bad receipt keeps
// these pictures out of the cache. The time inside read includes waiting
// for the producer. It cannot isolate device-to-host transfer time.
struct Meter<R> {
    pipe: R,
    bytes: usize,
    reading: Duration,
}

impl<R: Read> Read for Meter<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let started = Instant::now();
        let result = self.pipe.read(buf);
        self.reading += started.elapsed();
        self.bytes += result.as_ref().copied().unwrap_or_default();
        result
    }
}

pub(super) fn read_pipe(batch: Batch, pipe: impl Read, api: &str) -> io::Result<Output> {
    if !log::log_enabled!(log::Level::Debug) {
        return read(batch, pipe);
    }
    let mut meter = Meter { pipe, bytes: 0, reading: Duration::ZERO };
    let started = Instant::now();
    let result = read(batch, &mut meter);
    let outside = started.elapsed().saturating_sub(meter.reading);
    let selected = batch.downloads().len();
    log::debug!(
        "media: hardware raw pipe api={api} input_frames={} surface_preroll={} stride_skipped={} planned_bytes={} read_bytes={} read_us={} outside_read_us={} raw_complete={}",
        batch.end - batch.start,
        batch.download - batch.start,
        batch.end - batch.download - selected,
        selected * batch.format.bytes(),
        meter.bytes,
        meter.reading.as_micros(),
        outside.as_micros(),
        result.is_ok()
    );
    result
}

pub(super) fn read(batch: Batch, pipe: impl Read) -> io::Result<Output> {
    let format = batch.format;
    let mut frames = buffer(batch.retained().len())?;
    let mut sums = buffer(batch.downloads().len())?;
    let mut scratch = buffer(BLOCK)?;
    scratch.resize(BLOCK, 0);
    let mut download = Download { pipe, scratch, sum: 0 };
    for index in batch.downloads() {
        download.sum = 0;
        if index < batch.target {
            download.blocks(format.bytes(), |_| Ok(()))?;
        } else {
            frames.push(VideoFrame {
                width: format.width,
                height: format.height,
                data: download.planes(format)?,
                color: ColorInfo::REC709,
                par: (1, 1),
                pts: Tick::ZERO,
            });
        }
        sums.push(download.sum);
    }
    if download.pipe.read(&mut [0])? != 0 {
        return Err(invalid());
    }
    Ok(Output { frames, sums, first_ordinal: batch.download - batch.start, step: batch.step })
}

impl Output {
    // The native Mac helper reads hardware use back from its live session and
    // says so on the first line. The ffmpeg receipt has no such line.
    pub(super) fn verify_native(self, format: Format, receipt: &[u8]) -> io::Result<Vec<VideoFrame>> {
        self.verify(format, receipt.strip_prefix(b"#hardware 0: videotoolbox\n").ok_or_else(invalid)?)
    }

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
        for (ordinal, sum) in (self.first_ordinal..).step_by(self.step).zip(self.sums) {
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
        Batch { format: Format { width: 2, height: 2, codec: Codec::Hevc, ten }, start: 3, download: 3, target: 4, end: 5, step: 1 }
    }

    // Two synthetic NV12 frames, including the preroll. Adler sums calculated
    // independently from prefix sums of [1..6] and [7..12].
    const RECEIPT: &str = "#tb 0: 1/25\n#codec_id 0: rawvideo\n#dimensions 0: 2x2\n#sar 0: 1/1\n0,0,0,1,6,0x00380015\n0,1,1,1,6,0x00b60039\n";

    #[test]
    fn wire_checksum_matches_serial_prefixes_across_arbitrary_download_splits() {
        fn serial(seed: u32, bytes: &[u8]) -> u32 {
            let mut a = seed & 0xffff;
            let mut b = seed >> 16;
            for &byte in bytes {
                a = (a + u32::from(byte)) % 65521;
                b = (b + a) % 65521;
            }
            b << 16 | a
        }
        let mut bytes = vec![255; super::BLOCK + 13];
        for seed in [0xfff0_fff0, 0] {
            let expected = serial(seed, &bytes);
            for split in [0, 1, 7, 8, 9, 4095, 4096, 4097, super::BLOCK, bytes.len()] {
                let first = super::checksum(seed, &bytes[..split]);
                assert_eq!(first, serial(seed, &bytes[..split]));
                assert_eq!(super::checksum(first, &bytes[split..]), expected);
            }
            for (i, byte) in bytes.iter_mut().enumerate() {
                *byte = (i ^ (i >> 7)) as u8;
            }
        }
    }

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
    fn a_native_receipt_must_confirm_hardware_exactly_once() {
        let batch = batch(false);
        let raw: Vec<u8> = (1..=12).collect();
        let native = |text: &str| read(batch, &raw[..])?.verify_native(batch.format, text.as_bytes());
        let confirmed = format!("#hardware 0: videotoolbox\n{RECEIPT}");
        assert_eq!(native(&confirmed).unwrap().len(), 1);
        assert!(native(RECEIPT).is_err());
        assert!(native(&confirmed.replace("videotoolbox", "software")).is_err());
        assert!(native(&format!("#hardware 0: videotoolbox\n{confirmed}")).is_err());
        // ffmpeg cannot vouch for hardware, so its route refuses the claim.
        assert!(read(batch, &raw[..]).unwrap().verify(batch.format, confirmed.as_bytes()).is_err());
    }

    #[test]
    fn raw_traffic_includes_partial_and_excess_frames_even_on_failure() {
        let selected = Batch { start: 3, download: 5, target: 5, end: 10, step: 4, ..batch(false) };
        let expected = selected.downloads().len() * selected.format.bytes();
        for len in [expected - 1, expected, expected + 1] {
            let raw = vec![0; len];
            let mut meter = super::Meter { pipe: raw.as_slice(), bytes: 0, reading: std::time::Duration::ZERO };
            assert_eq!(read(selected, &mut meter).is_ok(), len == expected);
            assert_eq!(meter.bytes, raw.len());
        }
    }

    #[test]
    fn selected_pictures_require_original_fragment_times_and_exact_pipe_length() {
        let batch = Batch { start: 3, download: 5, target: 5, end: 10, step: 4, ..batch(false) };
        let raw: Vec<u8> = (1..=12).collect();
        let selected = RECEIPT.replace("0,0,0,", "0,2,2,").replace("0,1,1,", "0,6,6,");
        let decode = |text: &str| read(batch, &raw[..])?.verify(batch.format, text.as_bytes());
        assert_eq!(decode(&selected).unwrap().len(), 2);
        assert!(decode(RECEIPT).is_err());
        assert!(decode(&selected.replace("0,6,6,", "0,3,3,")).is_err());
        assert!(decode(&selected.replace("0,6,6,", "0,6,5,")).is_err());
        assert!(decode(&selected.replace("00b60039", "00b60038")).is_err());
        assert!(read(batch, &raw[..6]).is_err());
        assert!(read(batch, &[0; 30][..]).is_err());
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
    fn partial_final_blocks_preserve_p010_chroma_and_checksum_each_frame_independently() {
        let format = Format { width: 514, height: 258, ..batch(true).format };
        let batch = Batch { format, target: 3, ..batch(true) };
        let pixels = (format.width * format.height) as usize;
        let codes = (0..format.bytes()).map(|i| (i % 1024) as u16);
        let raw: Vec<_> = codes.flat_map(|code| (code << 6).to_le_bytes()).collect();
        let output = read(batch, &raw[..]).unwrap();
        let expected: Vec<_> = raw.chunks_exact(format.bytes()).map(|bytes| super::checksum(0, bytes)).collect();
        assert_eq!(output.sums, expected);
        for (i, frame) in output.frames.iter().enumerate() {
            let PixelData::Yuv16 { planes: [y, cb, cr], .. } = &frame.data else { panic!("expected P010") };
            let offset = i * format.bytes() / 2;
            assert!(y.iter().copied().eq((0..pixels).map(|j| ((offset + j) % 1024) as u16)));
            for (channel, plane) in [cb, cr].into_iter().enumerate() {
                assert!(plane.iter().copied().eq((0..pixels / 4).map(|j| ((offset + pixels + 2 * j + channel) % 1024) as u16)));
            }
        }
    }

    #[test]
    fn p010_padding_in_any_plane_invalidates_the_whole_download() {
        let format = Format { width: 514, height: 258, ..batch(true).format };
        let batch = Batch { format, target: 3, end: 4, ..batch(true) };
        let len = format.bytes();
        let uv = len * 2 / 3;
        let mut raw = vec![0; len];
        for at in [0, super::BLOCK - 2, super::BLOCK, uv - 2, uv, uv + 2, uv + super::BLOCK, uv + super::BLOCK + 2, len - 4, len - 2] {
            raw[at] = 32;
            assert!(read(batch, &raw[..]).is_err(), "padding at byte {at}");
            raw[at] = 0;
        }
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
