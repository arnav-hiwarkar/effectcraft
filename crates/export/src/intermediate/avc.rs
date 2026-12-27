//! Only an immutable movie produced by our independent AVC encoders can
//! supply packets. A demuxer's sync flag cannot establish a closed group.
use std::ops::Range;
use std::sync::Arc;

use craft_media::isobmff::{self, CodecConfig, SampleEntry, TrackKind, WriteSample};
use effectcraft_project::{FootageKind, ItemId, ItemKind, LayerSource};
use effectcraft_time::Tick;

use super::Movie;
use crate::cuts::Cuts;
use crate::render_queue::{Channels, H264Preset, OutputFormat, OutputModule};
use crate::{ExportError, HardwareCodec, Job, Progress, Report, Result, io};

/// Video-only, closed-GOP AVC source. Retain this handle when registering
/// its bytes as footage. There is deliberately no constructor from raw bytes.
#[derive(Clone)]
pub struct AvcIntermediate {
    source: Arc<Movie>,
    index: Arc<Index>,
}

struct Sample {
    bytes: Range<usize>,
    offset: i32,
    sync: bool,
}

struct Index {
    entry: SampleEntry,
    edit: i64,
    samples: Vec<Sample>,
    ends: Vec<usize>,
}

impl Index {
    fn read(source: &Movie) -> Option<Self> {
        let movie = isobmff::open(source.movie.as_ref()).ok()?;
        let [track] = movie.tracks.as_slice() else { return None };
        let [entry] = track.entries.as_slice() else { return None };
        let CodecConfig::Avc(avc) = &entry.codec else { return None };
        let step = source.rate.den;
        if track.kind != TrackKind::Video
            || avc.length_size != 4
            || avc.sps.is_empty()
            || avc.pps.is_empty()
            || i64::from(track.timescale) != source.rate.num
            || track.samples.len() as u64 != source.frames
            || step <= 0
        {
            return None;
        }
        let mut samples = Vec::with_capacity(track.samples.len());
        let mut ends = Vec::new();
        let mut seen = vec![false; track.samples.len()];
        let mut start = 0;
        let mut high = 0;
        for (i, s) in track.samples.iter().enumerate() {
            let from = usize::try_from(s.offset).ok()?;
            let bytes = from..from.checked_add(s.size as usize)?;
            let sync = crate::hardware::picture(HardwareCodec::H264, source.movie.get(bytes.clone())?).ok()?;
            if sync != s.is_sync
                || (i == 0 && !sync)
                || s.description_index != 1
                || i64::from(s.duration) != step
                || i64::try_from(i).ok()?.checked_mul(step)? != s.dts
            {
                return None;
            }
            if sync && i != 0 {
                if high >= i {
                    return None;
                }
                ends.push(i);
                start = i;
            }
            // Display order must be a permutation inside this very group.
            // In particular no delayed picture can escape a copied interval.
            let pts = s.pts.checked_add(track.edit_offset)?;
            let display = usize::try_from(pts / step).ok()?;
            if pts % step != 0 || display < start || (sync && display != i) || std::mem::replace(seen.get_mut(display)?, true) {
                return None;
            }
            high = high.max(display);
            samples.push(Sample { bytes, offset: i32::try_from(s.pts.checked_sub(s.dts)?).ok()?, sync });
        }
        ends.push(samples.len());
        Some(Self { entry: entry.clone(), edit: track.edit_offset, samples, ends })
    }
}

impl AvcIntermediate {
    /// Capture the output of the cut encoder with a bounded in-memory sink.
    /// Use an explicit preset so the rate policy cannot change at a join.
    pub async fn render(job: Job<'_>, cuts: &[Tick], limit: u64, progress: &mut dyn FnMut(&Progress) -> bool) -> Result<Self> {
        if job.output.format != OutputFormat::H264
            || job.output.channels != Channels::Rgb
            || job.output.h264_preset == H264Preset::Auto
            || crate::wants_audio(&job)
            || job.sink.is_some()
            || job.options.fragmented_mp4.is_some()
        {
            return Err(ExportError::Unsupported("An AVC intermediate requires video-only RGB, an explicit preset and a private MP4 sink".into()));
        }
        let source = Arc::new(Movie::capture(job, limit, Some(cuts), progress).await?);
        let index = Index::read(&source).ok_or_else(|| io("AVC intermediate failed closed-group validation"))?;
        Ok(Self { source, index: Arc::new(index) })
    }

    /// Register these immutable bytes as footage at their native interpretation.
    pub fn bytes(&self) -> Arc<[u8]> {
        self.source.movie.clone()
    }

    /// Preserve complete source groups through straight cuts. Trimmed
    /// fragments render anew. A failed identity proof uses ordinary Export.
    /// The current composition supplies one continuous audio mix.
    /// Requires strict footage, identical video settings and a single source.
    /// An interior one-frame fragment declines reuse to avoid adjacent IDRs
    /// from independent encoders with the same identifier.
    pub async fn export(&self, job: &Job<'_>, progress: &mut dyn FnMut(&Progress) -> bool) -> Result<Report> {
        let Some((cuts, link)) = self.plan(job) else { return crate::export_async(job, progress).await };
        crate::export_with_setup(
            job,
            progress,
            crate::kept::RateReuse::Whole,
            true,
            Default::default(),
            |cx| {
                cx.cut_groups = Some(cuts);
                cx.source_link = Some(Box::new(link));
            },
            |_| {},
        )
        .await
    }

    fn plan(&self, job: &Job<'_>) -> Option<(Cuts, Link)> {
        let source = &self.source;
        let video = OutputModule {
            audio: source.output.audio,
            audio_sample_rate: source.output.audio_sample_rate,
            audio_channels: source.output.audio_channels,
            audio_format: source.output.audio_format,
            ..job.output.clone()
        };
        if job.options.fragmented_mp4.is_some() || !source.matches_video_recipe(job, &video) {
            return None;
        }
        let comp = job.project.comp(job.comp)?;
        let mut picture = comp.clone();
        // Keep separate sound layers in the original job for the mixer. A
        // solo switch or a proxy can change the picture, so neither is exempt.
        picture.layers.retain(|layer| {
            let LayerSource::Footage { item } = layer.source else { return true };
            layer.switches.video
                || layer.switches.solo
                || !job
                    .project
                    .item(item)
                    .is_some_and(|i| i.proxy.is_none() && matches!(&i.kind, ItemKind::Footage(f) if f.kind == FootageKind::Audio && !f.has_video))
        });
        if !source.plain_layers(job, &picture) || !source.matches_source(job, &picture) {
            return None;
        }
        let LayerSource::Footage { item } = picture.layers.first()?.source else { return None };
        let total = job.settings.frame_count(comp);
        let ranges = source.cuts(&picture, job.settings.span(comp), total)?;
        let mut ends = Vec::new();
        let mut copies = Vec::new();
        let mut at = 0u64;
        for range in ranges {
            let mut pos = range.start;
            let mut group = self.index.ends.partition_point(|&end| end <= pos);
            while pos < range.end {
                // A short source can be repeated across a very long timeline.
                if ends.len() >= 65_536 {
                    return None;
                }
                let end = *self.index.ends.get(group)?;
                let stop = end.min(range.end);
                if self.index.samples.get(pos)?.sync && stop == end {
                    copies.push(CopyRun { at, source: pos..end });
                }
                at = at.checked_add((stop - pos) as u64)?;
                ends.push(at);
                pos = stop;
                group += 1;
            }
        }
        if copies.is_empty() {
            return None;
        }
        let cuts = Cuts::linked(ends, total, video.keyint(source.rate.as_f64()))?;
        Some((cuts, Link { clip: self.clone(), item, copies }))
    }
}

struct CopyRun {
    at: u64,
    source: Range<usize>,
}

pub(crate) struct Link {
    clip: AvcIntermediate,
    item: ItemId,
    copies: Vec<CopyRun>,
}

impl Link {
    pub(crate) fn compatible(&self, entry: &SampleEntry, delay: i64) -> bool {
        let source = &self.clip.index;
        source.edit == -delay && source.entry.format == entry.format && source.entry.codec == entry.codec && source.entry.video == entry.video
    }

    pub(crate) fn current(&self, job: &Job<'_>) -> bool {
        let Some(ItemKind::Footage(f)) = job.project.item(self.item).map(|i| &i.kind) else { return false };
        job.footage.matches_movie(self.item, f, &self.clip.source.movie)
    }

    pub(crate) fn first(&self) -> u64 {
        self.copies[0].at
    }

    pub(crate) fn write(&self, at: &mut u64, total: u64, mut emit: impl FnMut(WriteSample<'_>, u64) -> Result<()>) -> Result<u64> {
        let begin = self.copies.partition_point(|run| run.at < *at);
        for run in &self.copies[begin..] {
            if run.at != *at {
                return Ok(run.at);
            }
            for sample in &self.clip.index.samples[run.source.clone()] {
                let data = &self.clip.source.movie[sample.bytes.clone()];
                *at += 1;
                emit(WriteSample { data, duration: self.clip.source.rate.den as u32, composition_offset: sample.offset, is_sync: sample.sync }, *at)?;
            }
        }
        Ok(total)
    }
}
