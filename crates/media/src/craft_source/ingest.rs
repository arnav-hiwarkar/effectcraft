//! Opt-in MP4/MOV preview ingest. Open once, validate the seek index on demand,
//! then decode only the requested probes. No proxy is installed or used for export.

use super::{
    ContainerFile, CraftMediaSource, VideoState, cached_picture, continuous_edit_mapping, isobmff, open_isobmff_with_workers, tick_to_units, worker_cap,
};
use crate::{MediaError, Result};
use craft_color::Transfer;
use craft_frame::{PixelData, VideoFrame};
use craft_media_source::{MediaInfo, SharedBytes};
use effectcraft_time::Tick;
use std::sync::Arc;

/// The metadata rung retains the reader and demuxer's indexes for later requests.
pub struct MovieProbe(Arc<CraftMediaSource>);

impl MovieProbe {
    /// Use a pinned byte source, including an in-memory movie (Arc::new(bytes)).
    pub fn open(name: &str, bytes: SharedBytes) -> Result<Self> {
        let source =
            open_isobmff_with_workers(name, bytes, worker_cap()).ok_or_else(|| MediaError::Unsupported("ingest requires a shared MP4/MOV reader".into()))??;
        Ok(Self(source))
    }

    /// Read the container in place, retaining the same file handle for probes.
    #[cfg(any(unix, windows))]
    pub fn open_file(path: &std::path::Path) -> Result<Self> {
        let reader = crate::stream::FileReader::open(path).map_err(|e| MediaError::Io(e.to_string()))?;
        Self::open(&path.to_string_lossy(), Arc::new(reader))
    }

    pub fn info(&self) -> &MediaInfo {
        &self.0.info
    }

    /// Validate single-description, unambiguous picture identity before offering
    /// seek plans. Playback can clamp missing sync entries to zero or pick one
    /// of several equal PTS values. Neither is evidence for an exact probe.
    pub fn index(&self) -> Result<KeyframeIndex<'_>> {
        let source = &self.0;
        let track_idx = source.video_track_idx.ok_or_else(|| MediaError::Unsupported("no video track".into()))?;
        let ContainerFile::Isobmff(file) = &source.file else {
            return Err(MediaError::Unsupported("expected MP4/MOV".into()));
        };
        let track = &file.tracks[track_idx];
        let keys = track.sync_samples();
        if track.edits.len() > 1
            || continuous_edit_mapping(track, file.timescale).is_none()
            || source.apv_cache.is_some()
            || track.entries.len() != 1
            || keys.first() != Some(&0)
        {
            return Err(MediaError::Unsupported("unsupported ingest timing, descriptions or sync table".into()));
        }
        let mut gop_start = 0;
        let mut max_gop = 0;
        for (i, sample) in track.samples.iter().enumerate() {
            if craft_media_source::cancel::cancelled() {
                return Err(MediaError::Cancelled);
            }
            if sample.description_index != 1
                || sample.size == 0
                || sample.duration == 0
                || sample.offset.checked_add(u64::from(sample.size)).is_none_or(|end| end > source.source.len())
                || track.sample_at_pts(sample.pts) != Some(i)
            {
                return Err(MediaError::Decode("missing or ambiguous ingest sample".into()));
            }
            if sample.is_sync {
                gop_start = i;
            }
            max_gop = max_gop.max(i - gop_start + 1);
        }
        let mut end = source.info.duration;
        if let [edit] = track.edits.as_slice() {
            let units = i64::try_from(edit.segment_duration).map_err(|_| MediaError::Decode("edit duration overflow".into()))?;
            end = end.min(Tick::from_units(units, i64::from(file.timescale)));
        }
        Ok(KeyframeIndex { source, track_idx, track, max_gop, end })
    }
}

/// Borrows the existing sync and presentation indexes. Sample numbers are in decode order.
pub struct KeyframeIndex<'a> {
    source: &'a CraftMediaSource,
    track_idx: usize,
    track: &'a isobmff::Track,
    max_gop: usize,
    end: Tick,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SeekPlan {
    /// Decoder restart point only. Never substitute its pixels for the target.
    pub sync_sample: usize,
    pub target_sample: usize,
    /// Original media PTS in track units, before edits or tick rounding.
    pub pts: i64,
    pub timescale: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxyProfile {
    ProRes422Proxy,
    DnxHrLb,
    H264ShortGop { max_frames: u8 },
}

impl KeyframeIndex<'_> {
    pub fn sync_samples(&self) -> &[u32] {
        self.track.sync_samples()
    }

    /// Resolve the edit and presentation order first, then look backwards in decode order.
    pub fn seek(&self, time: Tick) -> Result<SeekPlan> {
        let timescale = self.track.timescale;
        let t = tick_to_units(time, timescale);
        let missing = || MediaError::Decode("no picture at requested ingest time".into());
        let (target_sample, pts) = self.source.file.target_sample(self.track_idx, time).ok_or_else(missing)?;
        let start = pts.checked_add(self.track.edit_offset).ok_or_else(missing)?;
        if time < Tick::ZERO || time >= self.end || t < start || t.saturating_sub(start) >= i64::from(self.track.samples[target_sample].duration) {
            return Err(missing());
        }
        Ok(SeekPlan { sync_sample: self.track.sync_sample_before(target_sample), target_sample, pts, timescale })
    }

    /// Full-resolution software reference probe. Reject the ordinary player's
    /// nearby-frame fallback before returning any pixels to the caller.
    pub fn decode_exact(&self, time: Tick) -> Result<Arc<VideoFrame>> {
        let plan = self.seek(time)?;
        let video = self.source.video.as_ref().ok_or_else(|| MediaError::Unsupported("no video decoder".into()))?;
        let mut guard = video.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let VideoState::Packet(state) = &mut *guard else {
            return Err(MediaError::Unsupported("expected packet decoder".into()));
        };
        // This cursor belongs exclusively to the probe.
        state.require_pts = true;
        if let Some(hit) = cached_picture(&state.decoded, plan.pts, false) {
            return Ok(hit.frame.clone());
        }
        let (frame, pts) = self.source.software_picture(state, self.track_idx, plan.target_sample, plan.pts, false, 0)?;
        if pts != plan.pts {
            return Err(MediaError::Decode(format!("expected ingest PTS {}, decoded {pts}", plan.pts)));
        }
        Ok(frame)
    }

    /// First available profile in caller preference order that reduces worst-case
    /// preroll. Confirm opaque SDR on the first displayed frame too, since
    /// bitstream tags can override the container. Later frames still need
    /// validation before a proxy can be used.
    pub fn proxy_profile(&self, available: &[ProxyProfile]) -> Result<Option<ProxyProfile>> {
        let Some(video) = self.source.info.video.as_ref() else { return Ok(None) };
        if video.has_alpha || video.dolby_vision.is_some() || video.hdr.is_some() || !matches!(video.color.transfer, Transfer::Bt709 | Transfer::Srgb) {
            return Ok(None);
        }
        let candidate = available.iter().copied().find(|profile| match profile {
            ProxyProfile::ProRes422Proxy | ProxyProfile::DnxHrLb => self.max_gop > 1,
            ProxyProfile::H264ShortGop { max_frames } => (2..=12).contains(max_frames) && usize::from(*max_frames) < self.max_gop,
        });
        if candidate.is_none() {
            return Ok(None);
        }
        let first = self.decode_exact(Tick::ZERO)?;
        let opaque = matches!(first.data, PixelData::Yuv8 { alpha: None, .. } | PixelData::Yuv16 { alpha: None, .. });
        Ok(candidate.filter(|_| opaque && matches!(first.color.transfer, Transfer::Bt709 | Transfer::Srgb)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::craft_source::tests::generated_h264_movie;
    use craft_media_source::{FrameRequest, MediaSource};

    fn movie(frames: usize, keyint: u32, bframes: u8) -> MovieProbe {
        let bytes = generated_h264_movie(frames, keyint, bframes).bytes;
        MovieProbe::open("test.mp4", Arc::new(bytes)).unwrap()
    }

    #[test]
    fn reordered_seeks_match_sequential_pixels_across_gops() {
        let bytes = generated_h264_movie(24, 12, 2).bytes;
        let probe = MovieProbe::open("seek.mp4", Arc::new(bytes.clone())).unwrap();
        let reference = open_isobmff_with_workers("linear.mp4", Arc::new(bytes), 1).unwrap().unwrap();
        let index = probe.index().unwrap();
        assert!(index.sync_samples().len() > 1);
        let frames: Vec<_> = (0..24)
            .map(|i| {
                let time = Tick::from_units(i, 25);
                (time, reference.video_frame(FrameRequest::full(time)).unwrap())
            })
            .collect();
        let mut reordered = false;
        for (i, (time, expected)) in frames.iter().enumerate().rev() {
            let plan = index.seek(*time).unwrap();
            reordered |= plan.target_sample != i;
            assert_eq!(plan.pts, i as i64);
            assert_eq!(Some(plan.sync_sample), index.sync_samples().iter().rev().map(|&k| k as usize).find(|&k| k <= plan.target_sample));
            let actual = index.decode_exact(*time).unwrap();
            let (PixelData::Yuv8 { planes: a, .. }, PixelData::Yuv8 { planes: b, .. }) = (&actual.data, &expected.data) else { panic!("expected YUV") };
            assert!(a == b, "different pixels at {time:?}");
        }
        assert!(reordered);
        assert!(index.seek(Tick(-1)).is_err());
        assert!(index.seek(probe.info().duration).is_err());
    }

    #[test]
    fn missing_picture_cannot_return_a_cached_neighbor() {
        let probe = movie(12, 12, 0);
        let index = probe.index().unwrap();
        index.decode_exact(Tick::ZERO).unwrap();
        // Simulate a decoder which drained early with just the first picture.
        {
            let mut guard = probe.0.video.as_ref().unwrap().lock().unwrap();
            let VideoState::Packet(state) = &mut *guard else { panic!("expected packet decoder") };
            state.decoded.retain(|picture| picture.pts == 0);
            state.emitted_max_pts = Some(0);
            state.next_decode_idx = 12;
            state.flushed = true;
        }
        let time = Tick::from_units(5, 25);
        assert_eq!(probe.0.video_frame(FrameRequest::full(time)).unwrap().pts, Tick::ZERO);
        assert!(matches!(index.decode_exact(time), Err(MediaError::Decode(_))));
    }

    #[test]
    fn unstamped_output_cannot_impersonate_zero() {
        use crate::craft_source::{ColorFamily, DecodedVideoFrame, Plane, Samples, Subsampling, push_decoded};
        let probe = movie(3, 3, 0);
        let index = probe.index().unwrap();
        index.decode_exact(Tick::ZERO).unwrap();
        let mut guard = probe.0.video.as_ref().unwrap().lock().unwrap();
        let VideoState::Packet(state) = &mut *guard else { panic!("expected packet decoder") };
        let plane = Plane::packed(2, 2, 8, Samples::U8(vec![128; 4])).unwrap();
        let frame = DecodedVideoFrame::new(2, 2, ColorFamily::YCbCr, Subsampling::S444, vec![plane; 3], None).unwrap();
        let result = push_decoded(state, vec![frame], 0, false, probe.0.presentation, &probe.0.file, index.track_idx);
        assert!(matches!(result, Err(craft_media_source::MediaError::Decode(_))));
    }

    #[test]
    fn variable_duration_holds_only_until_the_end_of_the_picture() {
        let mut probe = movie(5, 5, 0);
        let ContainerFile::Isobmff(file) = &mut Arc::get_mut(&mut probe.0).unwrap().file else { panic!("expected MP4") };
        // Keep presentation order, stretch the first sample and leave a one-unit gap.
        let track = &mut file.tracks[0];
        track.samples[0].duration = 2;
        for sample in &mut track.samples[1..] {
            sample.pts += 2;
        }
        let index = probe.index().unwrap();
        let at = |i| index.seek(Tick::from_units(i, 25));
        assert_eq!(at(0).unwrap(), at(1).unwrap());
        assert!(at(2).is_err());
        assert_eq!(at(3).unwrap().target_sample, 1);
    }

    #[test]
    fn ambiguous_pts_blocks_index_but_leaves_metadata_available() {
        let mut probe = movie(4, 4, 0);
        let ContainerFile::Isobmff(file) = &mut Arc::get_mut(&mut probe.0).unwrap().file else { panic!("expected MP4") };
        file.tracks[0].samples[1].pts = file.tracks[0].samples[0].pts;
        assert!(probe.info().video.is_some());
        assert!(probe.index().is_err());
    }

    #[test]
    fn preview_profiles_respect_preference_preroll_alpha_and_hdr() {
        use ProxyProfile::*;
        let mut probe = movie(10, 10, 0);
        let index = probe.index().unwrap();
        let short = H264ShortGop { max_frames: 5 };
        let choices = [short, DnxHrLb, ProRes422Proxy];
        assert_eq!(index.proxy_profile(&choices).unwrap(), Some(short));
        assert_eq!(index.proxy_profile(&[H264ShortGop { max_frames: 10 }, DnxHrLb]).unwrap(), Some(DnxHrLb));
        assert_eq!(index.proxy_profile(&[ProRes422Proxy, short]).unwrap(), Some(ProRes422Proxy));
        assert_eq!(movie(3, 1, 0).index().unwrap().proxy_profile(&choices).unwrap(), None);
        Arc::get_mut(&mut probe.0).unwrap().info.video.as_mut().unwrap().has_alpha = true;
        assert_eq!(probe.index().unwrap().proxy_profile(&choices).unwrap(), None);
        let video = Arc::get_mut(&mut probe.0).unwrap().info.video.as_mut().unwrap();
        video.has_alpha = false;
        video.color.transfer = Transfer::Pq;
        assert_eq!(probe.index().unwrap().proxy_profile(&choices).unwrap(), None);
    }
}
