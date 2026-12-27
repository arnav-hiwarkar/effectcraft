//! Independent native encoders and decoders on the exact same input planes.
use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::Path;

use craft_media::{CodecId, ReadSeekSource, isobmff as mov, matroska as mkv};
use craft_video::{ffv1, prores};

use crate::Result;

const FRAME_NS: u64 = 40_000_000;
const MAX_INPUT: u64 = 256 << 20;

#[derive(Clone, Copy, PartialEq)]
pub enum Codec {
    ProRes,
    Ffv1,
}

impl Codec {
    pub fn encoder(self) -> &'static str {
        match self {
            Self::ProRes => "prores_vulkan",
            Self::Ffv1 => "ffv1_vulkan",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::ProRes => "mov",
            Self::Ffv1 => "mkv",
        }
    }
}

pub struct Clip {
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub bytes: Vec<u8>,
    stride: usize,
}

impl Clip {
    pub fn new(codec: Codec, width: u32, height: u32, input: Option<(u64, &Path)>) -> Result<Self> {
        if !(64..=4096).contains(&width) || !(64..=2160).contains(&height) || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return Err("the trial needs even dimensions in 64..4096 by 64..2160".into());
        }
        let pixels = width as usize * height as usize;
        let stride = pixels * 4;
        let mut bytes = Vec::new();
        if let Some((frames, path)) = input {
            let meta = path.metadata()?;
            if !meta.is_file() || meta.len() > MAX_INPUT || frames == 0 || frames.checked_mul(stride as u64) != Some(meta.len()) {
                return Err("expected the declared number of planar 422p10le frames in a regular file up to 256 MiB".into());
            }
            let mut file = File::open(path)?;
            bytes.resize(meta.len() as usize, 0);
            file.read_exact(&mut bytes)?;
            if file.read(&mut [0])? != 0 || bytes.as_chunks::<2>().0.iter().any(|&pair| u16::from_le_bytes(pair) > 1023) {
                return Err("changed file length or samples outside 10-bit range".into());
            }
        } else {
            // A non-neutral, asymmetric plate exercises both chroma planes and low bits.
            bytes.reserve(stride);
            for i in 0..pixels * 2 {
                let value = match i {
                    n if n < pixels => 64 + (n % width as usize + 3 * (n / width as usize)) % 877,
                    n if n < pixels + pixels / 2 => 256 + n % 128,
                    n => 640 + n % 128,
                };
                bytes.extend_from_slice(&(value as u16).to_le_bytes());
            }
        }
        Ok(Self { codec, width, height, bytes, stride })
    }

    pub fn frames(&self) -> usize {
        self.bytes.len() / self.stride
    }

    pub fn output_limit(&self, frames: usize) -> u64 {
        2 * self.stride as u64 * frames as u64 + (1 << 20)
    }

    fn planes(&self, i: usize) -> Result<[Vec<u16>; 3]> {
        let frame = self.bytes.get(i * self.stride..(i + 1) * self.stride).ok_or("missing input frame")?;
        let (y, uv) = frame.split_at(self.stride / 2);
        let (cb, cr) = uv.split_at(uv.len() / 2);
        Ok([y, cb, cr].map(|plane| plane.as_chunks::<2>().0.iter().copied().map(u16::from_le_bytes).collect()))
    }

    fn lossless(&self, i: usize) -> Result<ffv1::Frame> {
        Ok(ffv1::Frame {
            width: self.width,
            height: self.height,
            colorspace: ffv1::Colorspace::YCbCr,
            bit_depth: 10,
            chroma_shift: (1, 0),
            planes: self.planes(i)?.into(),
        })
    }

    pub fn native(&self, path: &Path) -> Result<()> {
        let output = BufWriter::new(File::create_new(path)?);
        match self.codec {
            Codec::ProRes => {
                let mut enc = prores::Encoder::new(prores::Profile::Standard, self.width, self.height);
                let mut mux = mov::Mp4Writer::new(output, mov::WriterOptions::new(mov::Brand::Mov))?;
                let mut entry = mov::SampleEntry::prores(mov::FourCc(*b"apcn"), self.width as u16, self.height as u16);
                entry.video.as_mut().ok_or("missing video entry")?.color = Some(mov::ColorInfo::Nclc { primaries: 1, transfer: 1, matrix: 1 });
                let track = mux.add_track(mov::TrackConfig::new(entry, 25))?;
                let mut frame = prores::Frame::new(self.width, self.height, prores::ChromaFormat::Yuv422, 10, false)?;
                for i in 0..self.frames() {
                    [frame.y, frame.cb, frame.cr] = self.planes(i)?;
                    let data = enc.encode(&frame)?;
                    mux.write_sample(track, mov::WriteSample { data: &data, duration: 1, composition_offset: 0, is_sync: true })?;
                }
                mux.finish()?.flush()?;
            }
            Codec::Ffv1 => {
                let enc = ffv1::Encoder::new(&self.lossless(0)?, ffv1::EncoderConfig { slices_v: 4, ..Default::default() })?;
                let mut track = mkv::TrackSpec::new(mkv::TrackKind::Video, "V_FFV1");
                track.video_size = Some((self.width, self.height));
                track.default_duration_ns = Some(FRAME_NS);
                track.codec_private = enc.config_record();
                track.color = Some(mkv::Color {
                    primaries: Some(1),
                    matrix_coefficients: Some(1),
                    transfer_characteristics: Some(1),
                    range: Some(1),
                    ..Default::default()
                });
                let mut mux = mkv::MkvWriter::new(output, vec![track], mkv::MuxOptions::default())?;
                for i in 0..self.frames() {
                    let data = enc.encode(&self.lossless(i)?)?;
                    mux.write_frame(0, i as i64 * FRAME_NS as i64, true, &data, None)?;
                }
                mux.finish()?.flush()?;
            }
        }
        Ok(())
    }

    // Worst per-frame, per-plane mean absolute error in 10-bit code values.
    pub fn verify(&self, path: &Path, count: usize) -> Result<f64> {
        let src = ReadSeekSource::new(File::open(path)?)?;
        match self.codec {
            Codec::ProRes => self.verify_mov(&src, count),
            Codec::Ffv1 => self.verify_mkv(&src, count),
        }
    }

    fn verify_mkv(&self, src: &ReadSeekSource<File>, count: usize) -> Result<f64> {
        let file = mkv::open(src)?;
        let [track] = file.tracks.as_slice() else { return Err("expected one Matroska track".into()) };
        let params = track.codec_params();
        if track.kind != mkv::TrackKind::Video
            || params.codec != CodecId::Ffv1
            || (params.width, params.height) != (Some(self.width), Some(self.height))
            || track.samples.len() != count
            || file.duration_ns() != Some(count as u64 * FRAME_NS)
        {
            return Err("wrong FFV1 track or frame count".into());
        }
        let video = track.video.as_ref().ok_or("missing video")?;
        let color = video.color.as_ref().ok_or("missing colour")?;
        if [color.range, color.primaries, color.matrix_coefficients, color.transfer_characteristics] != [Some(1); 4] || video.alpha_mode != 0 {
            return Err("wrong FFV1 colour or alpha".into());
        }
        let decoder = ffv1::Decoder::new(&params.extradata, self.width, self.height)?;
        for (i, sample) in track.samples.iter().enumerate() {
            let scale = i128::from(file.info.timestamp_scale);
            if !sample.keyframe
                || i128::from(sample.pts) * scale != i as i128 * i128::from(FRAME_NS)
                || u128::from(sample.duration) * u128::from(file.info.timestamp_scale) != u128::from(FRAME_NS)
            {
                return Err("FFV1 keyframe or timing mismatch".into());
            }
            let packet = file.read_sample(src, 0, i)?;
            if decoder.decode(&packet)? != self.lossless(i)? {
                return Err("FFV1 failed exact sample comparison".into());
            }
        }
        Ok(0.0)
    }

    fn verify_mov(&self, src: &ReadSeekSource<File>, count: usize) -> Result<f64> {
        let file = mov::open(src)?;
        let [track] = file.tracks.as_slice() else { return Err("expected one MOV track".into()) };
        let [entry] = track.entries.as_slice() else { return Err("unexpected sample description count".into()) };
        if !file.is_quicktime
            || track.kind != mov::TrackKind::Video
            || entry.format.0 != *b"apcn"
            || track.samples.len() != count
            || !track.edits.is_empty()
            || track.timescale == 0
            || file.timescale == 0
            || file.duration.checked_mul(25) != Some(count as u64 * u64::from(file.timescale))
        {
            return Err("wrong ProRes profile, frame count or clock".into());
        }
        let video = entry.video.as_ref().ok_or("missing ProRes video entry")?;
        if (track.width, track.height) != (self.width, self.height)
            || (u32::from(video.width), u32::from(video.height)) != (self.width, self.height)
            || video.color != Some(mov::ColorInfo::Nclc { primaries: 1, transfer: 1, matrix: 1 })
        {
            return Err("wrong ProRes presentation size or colour".into());
        }
        let mut worst = 0.0_f64;
        for (i, sample) in track.samples.iter().enumerate() {
            if !sample.is_sync
                || sample.pts != sample.dts
                || sample.pts != i as i64 * i64::from(sample.duration)
                || u64::from(sample.duration) * 25 != u64::from(track.timescale)
            {
                return Err("ProRes keyframe or timing mismatch".into());
            }
            let f = prores::decode_frame(&file.read_sample(src, 0, i)?)?;
            if (f.width, f.height) != (self.width, self.height)
                || f.bit_depth != 10
                || f.chroma != prores::ChromaFormat::Yuv422
                || f.alpha.is_some()
                || f.interlace != prores::Interlace::Progressive
                || f.color != prores::ColorInfo::default()
            {
                return Err("wrong ProRes picture layout or colour".into());
            }
            for (actual, expected) in [f.y, f.cb, f.cr].into_iter().zip(self.planes(i)?) {
                if actual.len() != expected.len() {
                    return Err("wrong ProRes plane length".into());
                }
                let sum: u64 = actual.iter().zip(expected).map(|(a, b)| u64::from(a.abs_diff(b))).sum();
                worst = worst.max(sum as f64 / actual.len() as f64);
            }
        }
        Ok(worst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lossless_comparison_includes_low_chroma_bits() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let mut clip = Clip::new(Codec::Ffv1, 128, 64, None)?;
        let movie = scratch.path().join("one.mkv");
        clip.native(&movie)?;
        clip.verify(&movie, 1)?;
        let cr = clip.bytes.len() * 3 / 4;
        clip.bytes[cr] ^= 1;
        assert!(clip.verify(&movie, 1).is_err());
        Ok(())
    }

    #[test]
    fn raw_input_rejects_wrong_extent_and_depth() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let raw = scratch.path().join("in.yuv");
        let mut plate = Clip::new(Codec::ProRes, 128, 64, None)?;
        std::fs::write(&raw, &plate.bytes)?;
        let load = |frames| Clip::new(Codec::ProRes, 128, 64, Some((frames, &raw)));
        assert_eq!(load(1)?.bytes, plate.bytes);
        assert!(load(2).is_err());
        assert!(Clip::new(Codec::ProRes, 127, 64, None).is_err());
        assert!(Clip::new(Codec::Ffv1, 128, 65, None).is_err());
        plate.bytes[1] |= 4;
        std::fs::write(&raw, &plate.bytes)?;
        assert!(load(1).is_err());
        plate.bytes[1] &= !4;
        plate.bytes.extend_from_within(..128 * 64 * 2);
        std::fs::write(&raw, &plate.bytes)?;
        assert!(load(1).is_err());
        Ok(())
    }
}
