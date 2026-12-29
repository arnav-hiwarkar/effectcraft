//! Paired fresh renders for the soundtrack experiment. No constructor from
//! a path, no persistent keys and no route from this type to the linker.
use std::sync::atomic::Ordering;

use effectcraft_project::{Comp, Solid};

use super::{H264Preset, Index, Movie, OutputFormat, Sample, TrackKind, io, isobmff};
use crate::{ExportError, Job, Progress, Report, Result};

/// A completed MP4 and its validated, decode-ordered video manifest. The
/// immutable allocation is the evidence for every packet, so comparison can
/// use exact bytes without trusting a digest or reopening a destination.
pub struct SealedAvcTrack {
    source: Movie,
    index: Index,
    picture: (Comp, Vec<Solid>),
    report: Report,
}

/// First difference between two independently completed exports.
#[derive(Debug, PartialEq, Eq)]
pub enum TrackMismatch {
    Picture,
    Recipe,
    Provider,
    Description,
    /// Zero-based decode order, including delayed packets.
    Sample(usize),
}

impl SealedAvcTrack {
    /// Render a fresh AVC movie into a private strict sink. Accept only
    /// independent solids and optional plain sound layers, no shared caches.
    /// The limit covers encoded bytes. Allow separately for conversion to
    /// shared storage, the picture snapshot and up to 65,536 index entries.
    /// A refusal or failed export returns an error and no manifest.
    pub async fn render(job: Job<'_>, limit: u64, progress: &mut dyn FnMut(&Progress) -> bool) -> Result<Self> {
        Self::capture(job, limit, progress).await.inspect_err(|error| {
            let reason = match error {
                ExportError::Unsupported(_) => "unsupported",
                ExportError::Cancelled => "cancelled",
                _ => "capture or validation failed",
            };
            log::info!(target: "effectcraft_export", "AVC track manifest unavailable ({reason})");
        })
    }

    async fn capture(job: Job<'_>, limit: u64, progress: &mut dyn FnMut(&Progress) -> bool) -> Result<Self> {
        let stop = job.options.stop;
        let cancelled = || stop.is_some_and(|flag| flag.load(Ordering::Relaxed));
        if cancelled() {
            return Err(ExportError::Cancelled);
        }
        let frames = crate::plan::ExportPlan::compile(&job)?.frames();
        if job.output.format != OutputFormat::H264
            || job.output.h264_preset == H264Preset::Auto
            || job.sink.is_some()
            || job.options.fragmented_mp4.is_some()
            || job.options.staged_timeline
            || job.accel.is_some()
            || job.expr.is_some()
            || job.options.caches.is_some()
            || !(1..=65_536).contains(&frames)
        {
            return Err(ExportError::Unsupported("Track comparison requires a bounded CPU AVC job with an explicit preset and private MP4 sink".into()));
        }
        let picture = crate::cert::soundtrack_picture(&job)
            .ok_or_else(|| ExportError::Unsupported("Track comparison requires generated solids and independent audio".into()))?;
        let (source, report) = Movie::capture(job, limit, crate::intermediate::Capture::SealedAvc, progress).await?;
        if report.frames != frames || report.timing.movie.is_none() || report.timing.encoder.is_empty() {
            return Err(io("Missing or incomplete AVC encoder receipt"));
        }
        let index = complete_index(&source, report.audio).ok_or_else(|| io("Incomplete AVC track or unsupported timing"))?;
        if cancelled() {
            return Err(ExportError::Cancelled);
        }
        Ok(Self { source, index, picture, report })
    }

    /// Identifies the encoder that ran and any provider refusal.
    pub fn report(&self) -> &Report {
        &self.report
    }

    /// The entire captured movie, including its own audio.
    pub fn bytes(&self) -> &[u8] {
        &self.source.movie
    }

    /// Shadow evidence only. Equal provider diagnostics do not attest device
    /// identity. A match never authorizes skipping a render or reusing audio.
    pub fn compare_video(&self, revision: &Self) -> std::result::Result<(), TrackMismatch> {
        self.compare(revision).inspect_err(|reason| {
            log::info!(target: "effectcraft_export", "AVC track comparison declined ({reason:?})");
        })
    }

    fn compare(&self, revision: &Self) -> std::result::Result<(), TrackMismatch> {
        let (a, b) = (&self.source, &revision.source);
        if self.picture != revision.picture {
            return Err(TrackMismatch::Picture);
        }
        if a.settings != b.settings
            || a.output != b.output
            || a.project != b.project
            || a.nested_switches != b.nested_switches
            || a.rate != b.rate
            || a.size != b.size
        {
            return Err(TrackMismatch::Recipe);
        }
        let provider = |r: &Report| r.timing.movie.as_ref().map(|m| (m.choice, m.probe));
        if provider(&self.report) != provider(&revision.report) || self.report.timing.encoder != revision.report.timing.encoder {
            return Err(TrackMismatch::Provider);
        }
        let (left, right) = (&self.index, &revision.index);
        if left.entry != right.entry || left.edit != right.edit {
            return Err(TrackMismatch::Description);
        }
        compare_samples(&left.samples, self.bytes(), &right.samples, revision.bytes())
    }
}

// Index validation fixed duration and DTS from rate and ordinal. Interleaved
// audio can move the payloads but must never change their order or contents.
fn compare_samples(left: &[Sample], a: &[u8], right: &[Sample], b: &[u8]) -> std::result::Result<(), TrackMismatch> {
    if left.len() != right.len() {
        return Err(TrackMismatch::Description);
    }
    for (i, (x, y)) in left.iter().zip(right).enumerate() {
        let payloads = a.get(x.bytes.clone()).zip(b.get(y.bytes.clone()));
        if x.offset != y.offset || x.sync != y.sync || !payloads.is_some_and(|(a, b)| a == b) {
            return Err(TrackMismatch::Sample(i));
        }
    }
    Ok(())
}

fn complete_index(source: &Movie, audio: bool) -> Option<Index> {
    let movie = isobmff::open(source.movie.as_ref()).ok()?;
    let video = match movie.tracks.as_slice() {
        [video] if !audio => video,
        [video, sound] if audio && sound.kind == TrackKind::Audio => video,
        _ => return None,
    };
    // Accept only a full, unit-rate edit compensating the reorder delay.
    // The movie timescale can depend on audio. Require exact duration in
    // both clocks before reducing the edit to its media offset.
    let ticks = source.frames.checked_mul(u64::try_from(source.rate.den).ok()?)?;
    if movie.fragmented
        || movie.timescale == 0
        || video.duration != ticks
        || u128::from(video.tkhd_duration) * u128::from(video.timescale) != u128::from(ticks) * u128::from(movie.timescale)
    {
        return None;
    }
    match video.edits.as_slice() {
        [] if video.edit_offset == 0 => {}
        [edit]
            if edit.media_rate == 0x10000 && edit.segment_duration == video.tkhd_duration && edit.media_time >= 0 && -edit.media_time == video.edit_offset => {}
        _ => return None,
    }
    Index::from_track(source, video)
}

#[cfg(test)]
#[test]
fn sealed_track_checks_the_delayed_tail_even_when_audio_moves_the_bytes() {
    let samples = |tail| [Sample { bytes: 0..2, offset: 1, sync: true }, Sample { bytes: tail..tail + 2, offset: -1, sync: false }];
    let seed = samples(3);
    let compare = |index: &[Sample], bytes: &[u8]| compare_samples(&seed, b"ab-cd", index, bytes);
    let mut revision = samples(4);
    assert_eq!(compare(&revision, b"ab--cd"), Ok(()));
    assert_eq!(compare(&revision, b"ab--ce"), Err(TrackMismatch::Sample(1)));
    assert!(compare(&revision, b"ab--c").is_err());
    assert!(compare(&revision[..1], b"ab--cd").is_err());
    revision[1].offset = 0;
    assert_eq!(compare(&revision, b"ab--cd"), Err(TrackMismatch::Sample(1)));
}
