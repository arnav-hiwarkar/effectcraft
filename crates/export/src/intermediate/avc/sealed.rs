//! Paired fresh renders for the soundtrack experiment. No constructor from
//! a path, no persistent keys and no route from this type to the linker.
use std::sync::atomic::Ordering;

use effectcraft_project::{Comp, Solid};

use super::{H264Preset, Index, Movie, OutputFormat, Sample, TrackKind, io, isobmff};
use crate::render_queue::EncoderChoice;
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
    /// The encoder choice (including fallback) or validated probe differs.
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
        let Some(movie) = &report.timing.movie else {
            return Err(io("Missing AVC encoder receipt"));
        };
        if report.frames != frames || report.timing.encoder.is_empty() {
            return Err(io("Missing or incomplete AVC encoder receipt"));
        }
        if matches!(movie.choice, EncoderChoice::ExternalAccepted | EncoderChoice::LiveProbeAccepted | EncoderChoice::PreparedSettingsAccepted) {
            log::info!(target: "effectcraft_export", "External AVC encoder accepted ({:?}). Device and driver identity unverified", movie.choice);
        }
        let index = complete_index(&source, report.audio).ok_or_else(|| io("Incomplete AVC track or unsupported timing"))?;
        if cancelled() {
            return Err(ExportError::Cancelled);
        }
        Ok(Self { source, index, picture, report })
    }

    /// Full per-run diagnostics, including provider refusals and measured waits.
    /// External provider reports cannot attest device or driver identity.
    pub fn report(&self) -> &Report {
        &self.report
    }

    /// The entire captured movie, including its own audio.
    pub fn bytes(&self) -> &[u8] {
        &self.source.movie
    }

    /// Compare the picture, recipe, encoder choice and probe, then exact video
    /// samples. Inspect [`Self::report`] separately for provider diagnostics.
    /// A match never authorizes skipping a render or reusing audio.
    pub fn compare_video(&self, revision: &Self) -> std::result::Result<(), TrackMismatch> {
        self.compare(revision).inspect_err(|reason| {
            log::info!(target: "effectcraft_export", "AVC track comparison declined ({reason:?})");
        })
    }

    fn identity(&self, revision: &Self) -> std::result::Result<(), TrackMismatch> {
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
        Ok(())
    }

    fn compare(&self, revision: &Self) -> std::result::Result<(), TrackMismatch> {
        self.identity(revision)?;
        self.compare_packets(revision)
    }

    fn compare_packets(&self, revision: &Self) -> std::result::Result<(), TrackMismatch> {
        // The encoder label includes per-run measurements such as buffer fill time.
        let provider = |r: &Report| r.timing.movie.as_ref().map(|m| (m.choice, m.probe));
        if provider(&self.report) != provider(&revision.report) {
            return Err(TrackMismatch::Provider);
        }
        let (left, right) = (&self.index, &revision.index);
        if left.entry != right.entry || left.edit != right.edit {
            return Err(TrackMismatch::Description);
        }
        compare_samples(&left.samples, self.bytes(), &right.samples, revision.bytes())
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn audit(
        &self,
        fresh: &Self,
        control: &Self,
        mut current: impl FnMut() -> bool,
    ) -> std::result::Result<crate::speculate::AvcShadow, crate::speculate::AvcShadowFailure> {
        use crate::speculate::{AvcShadow as Outcome, AvcShadowFailure as Failure};
        if std::ptr::eq(self, fresh) || std::ptr::eq(self, control) || std::ptr::eq(fresh, control) {
            return Err(Failure::RepeatedCapture);
        }
        if !current() {
            return Ok(Outcome::Interrupted);
        }
        // Compare the controls even for an identity miss. A broken reference
        // must not be counted as a correctly rejected prediction.
        let controls = fresh.compare_video(control);
        if !current() {
            return Ok(Outcome::Interrupted);
        }
        controls.map_err(Failure::Control)?;
        let outcome = if let Err(reason) = self.identity(fresh) {
            Ok(Outcome::IdentityMiss(reason))
        } else if let Err(reason) = self.compare_packets(fresh) {
            Err(Failure::FalseHit(reason))
        } else {
            // Equal probe receipts cannot establish external device identity.
            Ok(match self.report.timing.movie.as_ref().map(|m| m.choice) {
                Some(EncoderChoice::BuiltInDefault | EncoderChoice::BuiltInFormat) => Outcome::Matched { frames: fresh.report.frames },
                _ => Outcome::UnverifiedProvider,
            })
        };
        if current() { outcome } else { Ok(Outcome::Interrupted) }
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
fn capture_panels((project, comp): &(effectcraft_project::Project, effectcraft_project::ItemId)) -> SealedAvcTrack {
    use crate::render_queue::{OutputModule, RenderSettings, TimeSpan};
    use effectcraft_render::{NoFootage, passes::block_on};
    use effectcraft_time::{FrameRate, Tick};

    let settings = RenderSettings { time_span: TimeSpan::Custom { start: Tick::ZERO, end: FrameRate::FPS_25.tick_of(2) }, ..Default::default() };
    let output = OutputModule { h264_preset: H264Preset::Balanced, ..OutputModule::for_format(OutputFormat::H264) };
    let job = Job {
        project,
        comp: *comp,
        footage: &NoFootage,
        settings: &settings,
        output: &output,
        path: "panels.mp4",
        expr: None,
        accel: None,
        sink: None,
        options: Default::default(),
        nested_switches: true,
    };
    block_on(SealedAvcTrack::render(job, 1 << 20, &mut |_| true)).unwrap()
}

#[cfg(test)]
#[test]
fn sealed_track_wait_times_do_not_mask_packet_equality_or_corruption() {
    use crate::render_queue::EncoderProbe;
    use std::sync::Arc;

    let panels = crate::cert::visibility_tests::panels(176.0, false);
    let capture = |fill| {
        let mut track = capture_panels(&panels);
        // Simulate two helper receipts over real, independently indexed AVC.
        let movie = track.report.timing.movie.as_mut().unwrap();
        movie.choice = EncoderChoice::LiveProbeAccepted;
        movie.probe = Some(EncoderProbe { checked_packets: Some(2), delay_bound_frames: 0, pair_key: None });
        track.report.timing.encoder = format!("AVC helper, fill {fill} ns");
        track
    };
    let seed = capture(7);
    let mut revision = capture(8);
    assert_eq!(seed.compare_video(&revision), Ok(()));
    #[cfg(not(target_arch = "wasm32"))]
    {
        use crate::speculate::{AvcShadow, AvcShadowFailure};

        let control = capture(9);
        assert_eq!(seed.audit(&revision, &control, || true), Ok(AvcShadow::UnverifiedProvider));
        assert_eq!(capture_panels(&panels).audit(&revision, &control, || true), Err(AvcShadowFailure::FalseHit(TrackMismatch::Provider)));
    }
    let byte = revision.index.samples[0].bytes.end - 1;
    Arc::make_mut(&mut revision.source.movie)[byte] ^= 1;
    assert_eq!(seed.compare_video(&revision), Err(TrackMismatch::Sample(0)));
    revision.report.timing.movie.as_mut().unwrap().probe.as_mut().unwrap().pair_key = Some(1);
    assert_eq!(seed.compare_video(&revision), Err(TrackMismatch::Provider));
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

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn sealed_track_shadow_fails_on_a_wrong_frame_in_either_comparison() {
    use crate::speculate::{AvcShadow as Outcome, AvcShadowFailure as Failure, Revision, audit_avc};
    use std::sync::{Arc, atomic::AtomicU64};

    let panels = crate::cert::visibility_tests::panels(176.0, false);
    let mut donor = capture_panels(&panels);
    let fresh = capture_panels(&panels);
    let control = capture_panels(&panels);
    let revision = Revision { clock: Arc::new(AtomicU64::new(1)), expected: 1 };
    assert_eq!(audit_avc(&donor, &fresh, &control, &revision, Default::default), Ok(Outcome::Interrupted));
    assert_eq!(donor.audit(&fresh, &fresh, || true), Err(Failure::RepeatedCapture));
    assert_eq!(donor.audit(&fresh, &control, || true), Ok(Outcome::Matched { frames: fresh.report.frames }));
    let mut checks = 0;
    assert_eq!(
        donor.audit(&fresh, &control, || {
            checks += 1;
            if checks == 3 {
                revision.clock.fetch_add(1, Ordering::Release);
            }
            revision.current()
        }),
        Ok(Outcome::Interrupted)
    );

    let last = donor.index.samples.len() - 1;
    let byte = donor.index.samples[last].bytes.end - 1;
    Arc::make_mut(&mut donor.source.movie)[byte] ^= 1;
    assert_eq!(donor.audit(&fresh, &control, || true), Err(Failure::FalseHit(TrackMismatch::Sample(last))));
    assert_eq!(fresh.audit(&control, &donor, || true), Err(Failure::Control(TrackMismatch::Sample(last))));
    // Expiry during either failing comparison invalidates the trial.
    let mut checks = 0;
    assert_eq!(
        fresh.audit(&control, &donor, || {
            checks += 1;
            checks < 2
        }),
        Ok(Outcome::Interrupted)
    );
    let mut checks = 0;
    assert_eq!(
        donor.audit(&fresh, &control, || {
            checks += 1;
            checks < 3
        }),
        Ok(Outcome::Interrupted)
    );
    // A real changed picture is a miss. Simulate a broken prediction by
    // giving that different render the same picture identity.
    let mut changed = capture_panels(&crate::cert::visibility_tests::panels(160.0, false));
    assert_eq!(changed.audit(&fresh, &donor, || true), Err(Failure::Control(TrackMismatch::Sample(last))));
    assert_eq!(changed.audit(&fresh, &control, || true), Ok(Outcome::IdentityMiss(TrackMismatch::Picture)));
    changed.picture = fresh.picture.clone();
    assert!(matches!(changed.audit(&fresh, &control, || true), Err(Failure::FalseHit(_))));
}
