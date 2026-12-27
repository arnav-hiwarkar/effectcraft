//! Private movie stages from identical MP4s, shared packets or independent ladder encoders.
//! Only a successful leader can hand stages to the queue.

mod copies;
mod ladder;
pub use copies::{export_av1_copies, export_mp4_copies};
pub use ladder::{export_av1_ladder, export_av1_superres_ladder};

use std::collections::VecDeque;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use craft_media::isobmff::WriteSample;
use effectcraft_project::render_queue::{OpusApplication, RenderSettings, WebmVideoCodec};
use effectcraft_project::{ItemId, Project};
use effectcraft_time::{FrameRate, Tick};

use super::Block;
use crate::admission::Window;
use crate::credits::{self, Permit, Stage};
use crate::encode::{Av1Muxes, output_codes};
use crate::out::{Broadcast, Out, Written};
use crate::webm::cluster::{Packet as WebmPacket, write_clusters};
use crate::webm::{OpusTrack, frame_ms, patch_segment, video_track, webm_head};
use crate::{Channels, Cx, ExportError, Job, OutputFormat, OutputModule, Progress, RenderLog, Report, Result, io};

// Bound file handles and independent Opus states. Video payload is shared
// across all of them for at most one admission group.
const MAX_FOLLOWERS: usize = 15;
const MAX_GROUP_BYTES: usize = 64 << 20;
// Once a packet fills a native writer block, spend a cluster header to
// consume the original borrow instead of staging another full packet.
const BORROW_PACKET_BYTES: usize = 256 << 10;

fn compatible(leader: &OutputModule, other: &OutputModule) -> bool {
    if leader.format != OutputFormat::Av1 || leader.channels == Channels::Rgba || other.format != OutputFormat::WebM || other.webm_codec != WebmVideoCodec::Av1
    {
        return false;
    }
    same_picture(leader, other)
}

fn same_picture(leader: &OutputModule, other: &OutputModule) -> bool {
    // Omit only the container, delivery name and audio. New output controls
    // fail closed until accounted for. Both formats use av1_config and leave
    // the requested dimensions intact, including odd dimensions.
    let projected = OutputModule {
        output: other.output.clone(),
        name: other.name.clone(),
        format: other.format,
        webm_codec: other.webm_codec,
        audio: other.audio,
        audio_sample_rate: other.audio_sample_rate,
        audio_channels: other.audio_channels,
        audio_format: other.audio_format,
        opus_bitrate_kbps: other.opus_bitrate_kbps,
        opus_application: other.opus_application,
        ..leader.clone()
    };
    projected == *other
}

fn fresh(path: &str) -> bool {
    let path = Path::new(path);
    path.is_absolute() && path.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

/// A private, complete file. Dropping it abandons the stage. No public name
/// is created until the owner reaches this output in the queue.
#[must_use]
pub struct StagedMovie {
    recipe: Box<OutputModule>,
    project: Arc<Project>,
    comp: ItemId,
    settings: Box<RenderSettings>,
    nested_switches: bool,
    strict_footage: bool,
    written: Written,
    report: Option<Report>,
}

/// Existing name for the AV1 WebM staging API.
pub use StagedMovie as StagedFile;
pub use StagedMovie as StagedWebm;

impl StagedMovie {
    pub(crate) fn open(cx: &Cx, report: Report, output: &OutputModule) -> Result<(Out<'static>, Self)> {
        let path = report.path.clone();
        let job = cx.job;
        // cx.project may have forced depth, effects or solo overrides. The
        // queue slot still carries the original graph and render settings.
        let project = cx.staged_project.get_or_init(|| match job.options.project_snapshot {
            Some(owner) if std::ptr::eq(owner.as_ref(), job.project) => Arc::clone(owner),
            _ => Arc::new(job.project.clone()),
        });
        let mut stage = Self {
            recipe: Box::new(output.clone()),
            project: Arc::clone(project),
            comp: job.comp,
            settings: Box::new(job.settings.clone()),
            nested_switches: job.nested_switches,
            strict_footage: job.options.strict_footage,
            written: Written::default(),
            report: Some(report),
        };
        let file = stage.written.fresh_stream(&path)?;
        Ok((file, stage))
    }

    /// Check the queue slot against the immutable render snapshot. The caller
    /// must keep external media and expression providers stable for the batch.
    pub fn matches_slot(&self, job: &Job<'_>) -> bool {
        self.report.as_ref().is_some_and(|r| r.path == job.path)
            && self.recipe.as_ref() == job.output
            && self.comp == job.comp
            && self.settings.as_ref() == job.settings
            && self.nested_switches == job.nested_switches
            && self.strict_footage == job.options.strict_footage
            && job.options.log == RenderLog::ErrorsOnly
            && !job.options.staged_timeline
            && job.options.fragmented_mp4.is_none()
            && job.options.hardware.is_none()
            && job.sink.is_none()
            && (std::ptr::eq(self.project.as_ref(), job.project) || self.project.as_ref() == job.project)
    }

    /// Recheck the snapshot immediately before committing to the queue slot.
    pub fn publish_for(self, job: &Job<'_>) -> Result<Report> {
        if !self.matches_slot(job) {
            return Err(io("staged destination does not match the queue slot"));
        }
        let start = web_time::Instant::now();
        let result = self.publish(job.options.stop);
        if result.is_err() && !matches!(result, Err(ExportError::Cancelled)) {
            let _ = Cx::new(job).write_log(&result, start.elapsed().as_secs_f64(), None);
        }
        result
    }

    /// Commit this original snapshot without rebinding it to a new job.
    /// Queue callers should use [Self::publish_for] to reject stale slots.
    /// A late arrival at the destination wins.
    pub fn publish(mut self, stop: Option<&AtomicBool>) -> Result<Report> {
        if let Err(error) = self.written.publish(stop) {
            let cleanup = self.written.remove();
            self.report = None;
            return Err(match cleanup {
                Some(why) => error.with_unremoved(&why),
                None => error,
            });
        }
        self.report.take().ok_or_else(|| io("missing movie report"))
    }
}

impl Drop for StagedMovie {
    fn drop(&mut self) {
        if self.report.is_some()
            && let Some(why) = self.written.remove()
        {
            log::warn!("queue fanout could not remove a private output stage: {why}");
        }
    }
}

// Broadcast uses write_all on each matching follower. A slow final copy
// may require many partial writes without returning to the group loop.
struct FollowerSink<'a, W> {
    file: W,
    stop: Option<&'a AtomicBool>,
}

impl<W: Write> Write for FollowerSink<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let Some(stop) = self.stop else { return self.file.write(bytes) };
        if stop.load(Ordering::Relaxed) {
            // Interrupted would turn write_all into an endless retry.
            return Err(std::io::Error::other("WebM follower stopped"));
        }
        self.file.write(&bytes[..bytes.len().min(BORROW_PACKET_BYTES)])
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

// Once a group is mixed the queue can only shrink. Account for actual
// descriptor capacity once, compacting a very long consumed prefix only
// when necessary. A later split never copies or recharges the suffix.
fn bound_pending(sound: &mut VecDeque<Block>) -> Result<()> {
    const MAX_PENDING: usize = 256 << 10;
    let mut left = MAX_PENDING;
    for block in sound.iter() {
        left = left.checked_sub(block.data.capacity()).ok_or_else(|| io("WebM audio backlog exceeded"))?;
    }
    let slots = left / size_of::<Block>();
    if sound.len() <= slots && sound.capacity() > slots {
        sound.shrink_to_fit();
    }
    if sound.capacity() > slots {
        return Err(io("WebM audio backlog exceeded"));
    }
    Ok(())
}

struct Writer {
    // Close before the stage guard attempts removal, including during unwind.
    file: Out<'static>,
    stage: StagedWebm,
    audio: OpusTrack,
    // All the inputs to webm::opus_encoder. Disabled tracks carry no audio.
    soundtrack: Option<(u8, u32, OpusApplication)>,
    // Some (even when empty) means we already mixed through the original
    // group boundary. In particular, never drain the Opus tail twice.
    pending: Option<VecDeque<Block>>,
    size_pos: u64,
    len: u64,
}

impl Writer {
    fn new(job: &Cx, output: &OutputModule, path: &str, video: &[u8], rate: FrameRate, total: u64) -> Result<Self> {
        let comp = job.comp().ok_or(ExportError::NoComp)?;
        let (start, end) = job.settings.span(comp);
        let audio = OpusTrack::for_output(job, output, start, end)?;
        let (head, size_pos, start) = webm_head(audio.duration_ms(rate, total), video, &audio);
        let (width, height) = output.output_size(comp, job.settings);
        let report = Report { path: path.into(), width, height, frames: total, audio: audio.enabled(), ..Default::default() };
        let (file, stage) = StagedFile::open(job, report, output)?;
        let soundtrack = audio.enabled().then_some((output.audio_channels, output.opus_bitrate_kbps, output.opus_application));
        // On a header error, close the file worker before removing its stage.
        let mut writer = Self { file, stage, audio, soundtrack, pending: None, size_pos, len: head.len() as u64 - start };
        writer.file.write_all(&head).map_err(io)?;
        Ok(writer)
    }

    fn audio_group(&mut self, job: &Cx, until: Tick, last: bool, mix: &mut crate::webm::OpusMix) -> Result<Vec<Block>> {
        let mut sound = Vec::new();
        job.timed(crate::pipeline::Stage::Audio, || {
            self.audio.until_mixed(job, until, last, Some(mix), |ms, data, discard_ns| sound.push(Block { ms, track: 2, key: true, data, discard_ns }))
        })?;
        Ok(sound)
    }

    fn write_group<'a>(&mut self, video: &'a [Block], sound: impl IntoIterator<Item = &'a Block>) -> Result<()> {
        // A borrowed leader group is already interleaved. Select its video
        // alone before adding this file's own (possibly silent) soundtrack.
        let mut blocks: Vec<_> = video.iter().filter(|b| b.track == 1).chain(sound).collect();
        write_clusters(&mut self.file, &mut self.len, &mut blocks, |b| b.packet())
    }

    // Split only the container. Audio effects and Opus padding depend on the
    // original mix boundaries. Keep equal-time audio for the next video block
    // so the normal (time, track) ordering survives an early drain.
    fn write_slice<'a>(
        &mut self,
        later: &mut [Writer],
        job: &Cx,
        video: impl Iterator<Item = WebmPacket<'a>>,
        until: Tick,
        last: bool,
        next_ms: Option<i64>,
    ) -> Result<Option<usize>> {
        let fresh = self.pending.is_none();
        let mut sound = match self.pending.take() {
            Some(sound) => sound,
            None => {
                let mut sound = VecDeque::new();
                self.audio.until(job, until, last, |ms, data, discard_ns| sound.push_back(Block { ms, track: 2, key: true, data, discard_ns }))?;
                sound
            }
        };
        let count = next_ms.map_or(sound.len(), |ms| sound.partition_point(|b| b.ms < ms));
        // Shorten the caller's video borrows to this write. The Opus
        // payloads live in the local backlog, which we split below.
        let mut blocks = Vec::with_capacity(video.size_hint().0 + count);
        for packet in video {
            blocks.push(packet);
        }
        for block in sound.iter().take(count) {
            blocks.push(block.packet());
        }
        // Identical tracks also have identical headers and segment lengths.
        // Each destination keeps its own file, journal and final seek.
        let stop = job.options.stop;
        let first = FollowerSink { file: &mut self.file, stop };
        let copies = later.iter_mut().filter(|w| w.soundtrack == self.soundtrack).map(|w| FollowerSink { file: &mut w.file, stop }).collect();
        let mut out = Broadcast { first, copies };
        write_clusters(&mut out, &mut self.len, &mut blocks, |b| *b)?;
        let copied = out.copies.len();
        drop(out);
        // Broadcast reports a prefix of matching files. Translate the first
        // failed copy back to its position among *all* later queue slots.
        let mut matches = later.iter_mut().enumerate().filter(|(_, w)| w.soundtrack == self.soundtrack);
        for (_, writer) in matches.by_ref().take(copied) {
            writer.len = self.len;
        }
        let failed = matches.next().map(|(offset, _)| offset);
        if next_ms.is_some() {
            // Drop consumed payloads in place. Even an empty queue records
            // that this interval (including any Opus tail) is already mixed.
            drop(sound.drain(..count));
            if fresh {
                bound_pending(&mut sound)?;
            }
            self.pending = Some(sound);
        }
        Ok(failed)
    }

    // The mux has consumed its last group. Leave no codec or split-group
    // backlog attached to a file waiting for the primary to succeed.
    fn into_trailer(self) -> Trailer {
        Trailer { file: self.file, stage: self.stage, size_pos: self.size_pos, len: self.len }
    }
}

struct Trailer {
    // Field order matters on abandonment too. Join before unlinking.
    file: Out<'static>,
    stage: StagedWebm,
    size_pos: u64,
    len: u64,
}

impl Trailer {
    fn finish(mut self, encoder: String, renderer: &str) -> Result<StagedWebm> {
        let bytes = patch_segment(self.file, self.size_pos, self.len)?;
        let report = self.stage.report.as_mut().ok_or_else(|| io("missing WebM stage"))?;
        report.bytes = bytes;
        report.timing.frames = report.frames;
        report.timing.encoder = encoder;
        report.timing.renderer = renderer.into();
        Ok(self.stage)
    }
}

fn charge_trailers(report: &mut Report, start: web_time::Instant) {
    // The primary's own log has closed. Charge the remaining file work
    // to its returned batch report, including cleanup of a refused suffix.
    let elapsed = start.elapsed().as_secs_f64();
    report.seconds += elapsed;
    let timing = &mut report.timing;
    timing.wall_seconds += elapsed;
    *timing.write_seconds.get_or_insert(0.0) += elapsed;
    if timing.wall_seconds > 0.0 {
        timing.frames_per_second = timing.frames as f64 / timing.wall_seconds;
    }
}

struct Batch<'a> {
    // On late primary failure close MP4 handles before their guards in
    // copies. WebM handles and guards travel together in Trailer.
    closed: Option<(Vec<Out<'static>>, u64)>,
    copies: copies::Copies<'a>,
    rate: FrameRate,
    total: u64,
    seen: u64,
    bytes: usize,
    group: Vec<Block>,
    permits: Vec<Permit>,
    active: Vec<Writer>,
    trailers: Vec<Trailer>,
    metered: bool,
    splits: u64,
    borrowed_bytes: u64,
}

impl<'a> Batch<'a> {
    fn new(targets: &'a [(&'a OutputModule, &'a str)], stop: Option<&'a AtomicBool>, rate: FrameRate, total: u64) -> Self {
        Self {
            closed: None,
            copies: copies::Copies::new(targets, stop),
            rate,
            total,
            seen: 0,
            bytes: 0,
            group: vec![],
            permits: vec![],
            active: vec![],
            trailers: Vec::with_capacity(targets.len()),
            metered: credits::enabled(),
            splits: 0,
            borrowed_bytes: 0,
        }
    }

    fn release_group(&mut self) {
        self.bytes = 0;
        self.group.clear();
        self.permits.clear();
    }

    fn retire_from(&mut self, first: usize) {
        // Strip every retired codec and pending soundtrack before dropping
        // the first file, which can wait for outstanding worker writes.
        self.trailers.extend(self.active.drain(first..).map(Writer::into_trailer));
    }

    fn abandon(&mut self) {
        self.release_group();
        self.retire_from(0);
        self.trailers.clear();
    }

    fn completed(&mut self, report: &mut Report) -> Vec<StagedMovie> {
        let Some((files, bytes)) = self.closed.take() else { return vec![] };
        let start = web_time::Instant::now();
        {
            let mut trailers = self.trailers.drain(..);
            self.copies.finish_with(files, bytes, || {
                trailers.next().map(|trailer| trailer.finish("AV1 shared with MP4, muxed into WebM".into(), "shared with MP4"))
            });
        }
        charge_trailers(report, start);
        self.copies.completed(report)
    }

    fn reserve(&mut self, bytes: usize) -> bool {
        if self.metered {
            let Some(permit) = credits::try_acquire(Stage::Mux, bytes) else { return false };
            self.permits.push(permit);
        }
        true
    }
}

impl Drop for Batch<'_> {
    fn drop(&mut self) {
        // Early return from the primary can bypass finish_copies entirely.
        self.release_group();
        self.retire_from(0);
    }
}

impl Av1Muxes for Batch<'_> {
    fn start(&mut self, job: &Cx, av1c: Option<&[u8]>) -> Vec<Out<'static>> {
        let mut video = None;
        self.copies.start_with(job, |output, path| {
            let private = av1c.filter(|data| !data.is_empty() && job.sound()).ok_or_else(|| io("missing usable AV1 stream"))?;
            let comp = job.comp().ok_or(ExportError::NoComp)?;
            let track = video.get_or_insert_with(|| {
                let (w, h) = job.output.output_size(comp, job.settings);
                let codes = output_codes(&job.project.settings, job.output.channels);
                video_track("V_AV1", Some(private), self.rate, w, h, false, codes)
            });
            self.active.push(Writer::new(job, output, path, track, self.rate, self.total)?);
            Ok(())
        })
    }

    fn finish_copies(&mut self, copies: Vec<Out<'static>>, bytes: u64) {
        // MP4 closed, but strict source validation and publication can
        // still fail. A short sample stream cannot supply any WebM slot.
        if self.seen != self.total {
            self.abandon();
        }
        self.closed = Some((copies, bytes));
    }

    fn sample(&mut self, job: &Cx, packet: WriteSample<'_>, window: &Window<'_>) {
        if self.seen >= self.total {
            self.abandon();
            return;
        }
        if self.active.is_empty() {
            return;
        }
        if packet.composition_offset != 0
            || packet.data.is_empty()
            || (self.seen == 0 && !packet.is_sync)
            || !job.sound()
            || job.options.stop.is_some_and(|s| s.load(Ordering::Relaxed))
        {
            self.abandon();
            return;
        }
        let ms = frame_ms(self.rate, self.seen);
        let end = window.next_end(self.seen, self.total).unwrap_or(self.total);
        self.seen += 1;
        // Never copy the last packet of a cluster. A refused reservation
        // makes this packet the last one immediately, even with zero grants.
        let split = self.seen < end;
        // An early cluster borrows the current packet for *all* soundtracks.
        // Avoid speculative Opus backlog for very slow clocks. The first
        // admission group bounds all later groups, including a short tail.
        let borrow = split
            && packet.data.len() >= BORROW_PACKET_BYTES
            && (self.active.iter().all(|writer| writer.soundtrack.is_none())
                || frame_ms(self.rate, window.next_end(0, self.total).unwrap_or(self.total)) <= 1000);
        if split && !borrow && packet.data.len() <= MAX_GROUP_BYTES - self.bytes && self.reserve(packet.data.len()) {
            self.bytes += packet.data.len();
            self.group.push(Block { ms, track: 1, key: packet.is_sync, data: packet.data.to_vec(), discard_ns: 0 });
            return;
        }
        let Some(comp) = job.comp() else {
            self.abandon();
            return;
        };
        let last = end == self.total;
        let until = if last { job.settings.span(comp).1 } else { job.settings.frame_time(comp, end) };
        let next_ms = split.then(|| frame_ms(self.rate, self.seen));
        if borrow {
            self.borrowed_bytes = self.borrowed_bytes.saturating_add(packet.data.len() as u64);
        } else {
            self.splits += u64::from(split);
        }
        let tail = WebmPacket { ms, track: 1, key: packet.is_sync, prev_ms: None, data: packet.data, alpha: None, discard_ns: 0 };
        // Writes consume the borrow here. Only the bounded file worker may
        // buffer output, never a task waiting on the encoder pool.
        // Only a suffix can disappear, so each soundtrack keeps the same
        // first encoder across pressure splits. A failed copy still leaves
        // intervening soundtracks to write before we truncate the queue.
        let mut keep = self.active.len();
        for i in 0..self.active.len() {
            if i >= keep {
                break;
            }
            let (prior, rest) = self.active[..keep].split_at_mut(i);
            let Some((writer, later)) = rest.split_first_mut() else { break };
            if prior.iter().any(|w| w.soundtrack == writer.soundtrack) {
                continue;
            }
            // A previous soundtrack broadcast may have blocked on storage.
            if job.options.stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
                keep = 0;
                break;
            }
            let video = self.group.iter().map(Block::packet).chain([tail]);
            match writer.write_slice(later, job, video, until, last, next_ms) {
                Ok(Some(offset)) => keep = i + 1 + offset,
                Ok(None) => {}
                Err(e) => {
                    log::info!("queue fanout abandoned a WebM group: {e}");
                    keep = i;
                    break;
                }
            }
        }
        // A stop during the very last write has no next soundtrack or
        // sample to catch it. Discard incomplete histories before any wait.
        if job.options.stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
            self.abandon();
            return;
        }
        self.release_group();
        // A pressure split can be inside the final admission group. Keep
        // Opus history until the actual last video sample of the movie.
        if self.seen == self.total {
            self.retire_from(0);
            self.trailers.truncate(keep);
        } else if keep < self.active.len() {
            self.retire_from(keep);
            self.trailers.clear();
        }
    }
}

pub(crate) fn targets<'a>(
    job: &Job<'_>,
    followers: &[(&'a OutputModule, &'a str)],
    total: u64,
    compatible: impl Fn(&OutputModule, &OutputModule) -> bool,
) -> Vec<(&'a OutputModule, &'a str)> {
    if job.options.storage.is_some() || !job.options.overflow.is_empty() || job.accel.is_some() {
        return Vec::new();
    }
    file_targets(job, followers, total, compatible)
}

fn file_targets<'a>(
    job: &Job<'_>,
    followers: &[(&'a OutputModule, &'a str)],
    total: u64,
    compatible: impl Fn(&OutputModule, &OutputModule) -> bool,
) -> Vec<(&'a OutputModule, &'a str)> {
    let options = &job.options;
    let mut targets: Vec<(&OutputModule, &str)> = Vec::new();
    if total > 0
        && options.fragmented_mp4.is_none()
        && (options.strict_footage || ladder::generated_queue(job))
        && options.log == RenderLog::ErrorsOnly
        && !job.settings.skip_existing
        && !options.staged_timeline
        // AVC and HEVC only mirror the final MP4 byte stream. Their
        // hardware packets never enter a separate muxer or encoder.
        && (options.hardware.is_none() || matches!(job.output.format, OutputFormat::H264 | OutputFormat::Hevc))
        // The WebM ladder gates independent rates on a fully live stream.
        && (options.kept.is_none() || matches!(job.output.format, OutputFormat::H264 | OutputFormat::Hevc | OutputFormat::Av1 | OutputFormat::WebM) || job.output.format.is_audio_only())
        && job.sink.is_none()
        && fresh(job.path)
    {
        for &(output, path) in followers.iter().take(MAX_FOLLOWERS) {
            if !compatible(job.output, output)
                || Path::new(job.path).parent() != Path::new(path).parent()
                || job.path.eq_ignore_ascii_case(path)
                || targets.iter().any(|&(_, prior)| prior.eq_ignore_ascii_case(path))
                || !fresh(path)
            {
                break;
            }
            targets.push((output, path));
        }
    }
    targets
}

/// Export one native AV1 MP4 and stage an ordered prefix of identical MP4
/// copies and compatible AV1 WebM companions in any order
/// from the same snapshot. Every companion inherits the leader's composition,
/// render settings and clock. The caller must run any unstaged suffix normally.
/// Stage work is charged to the leader. A staged report has no separate encode
/// or cache-hit time. Only request fresh, distinct destinations in one folder.
pub async fn export_av1_fanout(
    job: &Job<'_>,
    followers: &[(&OutputModule, &str)],
    progress: &mut dyn FnMut(&Progress) -> bool,
) -> Result<(Report, Vec<StagedWebm>)> {
    let comp = job.project.comp(job.comp).ok_or(ExportError::NoComp)?;
    let total = job.settings.frame_count(comp);
    // Validate the entire prefix before opening either kind of writer.
    // This keeps path collisions and the handle cap global to the export.
    let targets = targets(job, followers, total, |leader, other| {
        compatible(leader, other)
            || (leader.format == OutputFormat::Av1 && leader.channels != Channels::Rgba && !leader.include_project_link && copies::identical(leader, other))
    });
    if targets.is_empty() {
        return crate::export_continuous_async(job, progress).await.map(|report| (report, vec![]));
    }
    let rate = job.settings.rate(comp);
    let _foreground = crate::qos::foreground();
    let mut batch = Batch::new(&targets, job.options.stop, rate, total);
    let mut report = crate::export_with_policy(job, progress, crate::kept::RateReuse::Whole, false, Some(&mut batch), |_| {}).await?;
    let ready = batch.completed(&mut report);
    let mirrored = ready.iter().filter(|stage| stage.recipe.format == OutputFormat::Av1).count();
    if mirrored > 0 {
        report.timing.encoder.push_str(&format!(", staged {mirrored} identical MP4 outputs"));
    }
    if ready.len() > mirrored {
        report.timing.encoder.push_str(&format!(", staged {} WebM outputs from {} shared AV1 frames", ready.len() - mirrored, batch.seen));
    }
    if batch.borrowed_bytes != 0 {
        report.timing.encoder.push_str(&format!(", {} large AV1 packet bytes borrowed for early WebM drains", batch.borrowed_bytes));
    }
    if batch.splits != 0 {
        report.timing.encoder.push_str(&format!(", {} early WebM drains under mux pressure", batch.splits));
    }
    Ok((report, ready))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Comp, JobOptions};
    use effectcraft_project::ItemKind;
    use effectcraft_project::render_queue::AudioOutput;

    // A dropped Out::Mem is silent. Finishing it invokes this sink, even
    // if a later prefix filter would hide the result from the caller.
    fn unreachable_finish(path: &str, _: Vec<u8>) {
        panic!("finished an unreachable follower {path}");
    }

    fn with_job(run: impl FnOnce(&Cx, &Window<'_>, &OutputModule, &OutputModule, &AtomicBool)) {
        with_clock(FrameRate::FPS_30, 1, run);
    }

    fn with_clock(rate: FrameRate, frames: u64, run: impl FnOnce(&Cx, &Window<'_>, &OutputModule, &OutputModule, &AtomicBool)) {
        let mut project = Project::default();
        let comp = Comp::new(32, 32, rate, rate.tick_of(frames as i64));
        let id = project.add_item("Comp", Default::default(), None, ItemKind::Comp(comp.into()));
        let mp4 = OutputModule { audio: AudioOutput::Off, ..OutputModule::for_format(OutputFormat::Av1) };
        let webm = OutputModule { format: OutputFormat::WebM, webm_codec: WebmVideoCodec::Av1, ..mp4.clone() };
        let stop = AtomicBool::new(false);
        let job = Job {
            project: &project,
            footage: &effectcraft_render::NoFootage,
            expr: None,
            accel: None,
            comp: id,
            settings: &RenderSettings::default(),
            output: &mp4,
            path: "leader.mp4",
            sink: None,
            nested_switches: true,
            options: JobOptions { strict_footage: true, stop: Some(&stop), ..Default::default() },
        };
        let cx = Cx::new(&job);
        let window = crate::admission::admit(&cx, cx.comp().unwrap(), frames);
        run(&cx, &window, &mp4, &webm, &stop);
    }

    #[test]
    fn trailer_failure_stops_both_kinds_of_followers_before_their_finish() {
        with_job(|cx, window, mp4, webm, stop| {
            let sample = WriteSample { data: &[1], duration: 1, composition_offset: 0, is_sync: true };
            // Use the real private file guards. Only the unreachable final
            // output gets a trap in place of its file. No fake media is published.
            for (outer, inner) in [(mp4, webm), (webm, mp4)] {
                let dir = tempfile::tempdir().unwrap();
                let paths = ["first", "broken", "later"].map(|name| dir.path().join(name));
                let targets = [(outer, paths[0].to_str().unwrap()), (inner, paths[1].to_str().unwrap()), (outer, paths[2].to_str().unwrap())];
                let mut batch = Batch::new(&targets, Some(stop), FrameRate::FPS_30, 1);
                let mut mirrors = batch.start(cx, Some(&[1]));
                let trap = crate::out::create(&unreachable_finish, None, targets[2].1);
                if inner.format == OutputFormat::Av1 {
                    // The middle mirror closes short. Catch even a premature
                    // WebM finish triggered by the last sample.
                    batch.active[1].file = trap;
                } else {
                    mirrors[0].write_all(&[1]).unwrap();
                    mirrors[1] = trap;
                }
                batch.sample(cx, sample, window);
                if inner.format == OutputFormat::WebM {
                    // A length outside EBML's range fails at the final patch.
                    batch.trailers[0].len = u64::MAX;
                }
                batch.finish_copies(mirrors, 1);
                let ready = batch.completed(&mut Report { frames: 1, bytes: 1, ..Default::default() });
                assert_eq!(ready.len(), 1);
                assert_eq!(ready[0].report.as_ref().unwrap().path, targets[0].1);
                drop(ready);
                assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
            }
        });
    }

    #[test]
    fn primary_failure_after_mp4_close_never_finishes_either_container() {
        with_job(|cx, window, mp4, webm, stop| {
            for (first, second) in [(mp4, webm), (webm, mp4)] {
                let dir = tempfile::tempdir().unwrap();
                let paths = ["first", "second"].map(|name| dir.path().join(name));
                let targets = [(first, paths[0].to_str().unwrap()), (second, paths[1].to_str().unwrap())];
                let mut batch = Batch::new(&targets, Some(stop), FrameRate::FPS_30, 1);
                let mut mirrors = batch.start(cx, Some(&[1]));
                batch.active[0].file = crate::out::create(&unreachable_finish, None, "WebM");
                mirrors[0] = crate::out::create(&unreachable_finish, None, "MP4");
                batch.sample(cx, WriteSample { data: &[1], duration: 1, composition_offset: 0, is_sync: true }, window);
                assert!(batch.active.is_empty());
                batch.finish_copies(mirrors, 1);
                // Source validation or publication failed. The caller returns
                // without handing the batch a successful primary report.
                drop(batch);
                assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
            }
        });
    }

    #[test]
    fn large_borrowed_packet_keeps_equal_time_opus_with_the_next_video_and_drains_once() {
        let rate = FrameRate::FPS_25;
        with_clock(rate, 2, |cx, window, _, webm, stop| {
            let dir = tempfile::tempdir().unwrap();
            let paths = ["mono", "silent", "copy"].map(|name| dir.path().join(name));
            let mono = OutputModule { audio: AudioOutput::On, audio_channels: 1, opus_bitrate_kbps: 32, ..webm.clone() };
            let targets = [(&mono, paths[0].to_str().unwrap()), (webm, paths[1].to_str().unwrap()), (&mono, paths[2].to_str().unwrap())];
            let mut batch = Batch::new(&targets, Some(stop), rate, 2);
            batch.metered = false;
            let files = batch.start(cx, Some(&[1]));
            assert!(files.is_empty());
            for writer in &mut batch.active {
                writer.file = crate::out::create(&unreachable_finish, None, "clusters");
            }
            let large = vec![17; BORROW_PACKET_BYTES + 1];
            batch.sample(cx, WriteSample { data: &large, duration: 1, composition_offset: 0, is_sync: true }, window);
            assert!(batch.group.is_empty());
            batch.sample(cx, WriteSample { data: &[23], duration: 1, composition_offset: 0, is_sync: false }, window);

            // Encode one uninterrupted audio interval independently. Serialize
            // each half with track 1 first at the shared 40 ms boundary.
            let (start, end) = cx.settings.span(cx.comp().unwrap());
            let mut audio = OpusTrack::for_output(cx, &mono, start, end).unwrap();
            let mut sound = vec![];
            audio.until(cx, end, true, |ms, data, discard_ns| sound.push(Block { ms, track: 2, key: true, data, discard_ns })).unwrap();
            let boundary = frame_ms(rate, 1);
            assert!(sound.iter().any(|b| b.ms == boundary));
            assert!(sound.last().unwrap().discard_ns > 0);
            let videos = [
                Block { ms: 0, track: 1, key: true, data: large, discard_ns: 0 },
                Block { ms: boundary, track: 1, key: false, data: vec![23], discard_ns: 0 },
            ];
            assert_eq!(batch.trailers.len(), targets.len());
            for (trailer, (output, _)) in batch.trailers.iter().zip(targets) {
                let mut expected = vec![];
                let mut len = 0;
                for (index, video) in videos.iter().enumerate() {
                    let mut blocks = vec![video.packet()];
                    if output.audio == AudioOutput::On {
                        blocks.extend(sound.iter().filter(|b| (b.ms < boundary) == (index == 0)).map(Block::packet));
                    }
                    write_clusters(&mut expected, &mut len, &mut blocks, |b| *b).unwrap();
                }
                let Out::Mem { cur, .. } = &trailer.file else { panic!("missing cluster capture") };
                assert!(cur.get_ref() == &expected);
            }
            drop(batch);
            assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
        });
    }

    #[test]
    fn repeated_early_drains_consume_only_due_opus_and_keep_the_final_trim() {
        with_job(|cx, _, _, webm, _| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("split.webm");
            let rate = FrameRate::FPS_25;
            let mut writer = Writer::new(cx, webm, path.to_str().unwrap(), &[1], rate, 4).unwrap();
            writer.file = crate::out::create(&unreachable_finish, None, "clusters");
            let mut packets = VecDeque::with_capacity(8192);
            packets.extend((0..8).map(|i| Block {
                ms: i * 20,
                track: 2,
                key: true,
                data: vec![i as u8],
                discard_ns: if i == 7 { 123 } else { 0 },
            }));
            // The live suffix fits even though the original allocation does
            // not. Each split must leave the equal-time packet for video.
            bound_pending(&mut packets).unwrap();
            writer.pending = Some(packets);
            for i in 0..4 {
                let ms = i * 40;
                let video = WebmPacket { ms, track: 1, key: i == 0, prev_ms: None, data: &[1], alpha: None, discard_ns: 0 };
                let next = (i < 3).then_some(ms + 40);
                let failed = writer.write_slice(&mut [], cx, [video].into_iter(), rate.tick_of(4), true, next).unwrap();
                assert!(failed.is_none());
                if let Some(next) = next {
                    let pending = writer.pending.as_ref().unwrap();
                    assert_eq!(pending.front().unwrap().ms, next);
                    assert_eq!(pending.back().unwrap().discard_ns, 123);
                }
            }
            assert!(writer.pending.is_none());
            let Out::Mem { cur, .. } = &writer.file else { panic!("missing cluster capture") };
            assert!(cur.get_ref().ends_with(&123i32.to_be_bytes()));
            drop(writer);
            assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
        });
    }

    #[test]
    fn a_short_audio_queue_cannot_hide_an_oversized_packet_allocation() {
        let mut data = Vec::with_capacity(300 << 10);
        data.push(1);
        let mut packets = VecDeque::from([Block { ms: 0, track: 2, key: true, data, discard_ns: 0 }]);
        assert!(bound_pending(&mut packets).is_err());
    }

    #[test]
    fn slow_audio_clock_avoids_speculative_backlog_while_silent_output_borrows() {
        let rate = FrameRate::new(1, 1);
        with_clock(rate, 2, |cx, window, _, webm, stop| {
            let large = vec![17; BORROW_PACKET_BYTES + 1];
            for audio in [AudioOutput::On, AudioOutput::Off] {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("slow.webm");
                let output = OutputModule { audio, ..webm.clone() };
                let targets = [(&output, path.to_str().unwrap())];
                let mut batch = Batch::new(&targets, Some(stop), rate, 2);
                batch.metered = false;
                assert!(batch.start(cx, Some(&[1])).is_empty());
                batch.sample(cx, WriteSample { data: &large, duration: 1, composition_offset: 0, is_sync: true }, window);
                assert_eq!(batch.active.len(), targets.len());
                assert_eq!(batch.group.is_empty(), audio == AudioOutput::Off);
                drop(batch);
                assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
            }
        });
    }

    #[test]
    fn pressure_split_inside_the_last_group_keeps_the_soundtrack_until_the_last_sample() {
        with_job(|cx, _, _, webm, stop| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("split.webm");
            let targets = [(webm, path.to_str().unwrap())];
            let window = crate::admission::admit_remux(cx, cx.comp().unwrap(), 2);
            let mut batch = Batch::new(&targets, Some(stop), FrameRate::FPS_30, 2);
            let mirrors = batch.start(cx, Some(&[1]));
            // Force the borrowed-packet path without allocating a full group.
            batch.bytes = MAX_GROUP_BYTES;
            let sample = WriteSample { data: &[1], duration: 1, composition_offset: 0, is_sync: true };
            batch.sample(cx, sample, &window);
            assert!(batch.active[0].pending.is_some());
            batch.sample(cx, sample, &window);
            assert!(batch.active.is_empty());
            batch.finish_copies(mirrors, 1);
            let ready = batch.completed(&mut Report::default());
            assert_eq!(ready.len(), targets.len());
            drop(ready);
            assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
        });
    }

    #[test]
    fn truncated_stream_returns_queued_mux_bytes_before_primary_publication() {
        static POOL: credits::Pool = credits::Pool::new(64);
        with_job(|cx, _, _, webm, stop| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("short.webm");
            let targets = [(webm, path.to_str().unwrap())];
            let window = crate::admission::admit_remux(cx, cx.comp().unwrap(), 2);
            let mut batch = Batch::new(&targets, Some(stop), FrameRate::FPS_30, 2);
            let mirrors = batch.start(cx, Some(&[1]));
            // Account against a private pool, independent of simultaneous
            // exports or the process-wide credits switch.
            batch.metered = false;
            let data = [1; 16];
            batch.permits.push(POOL.acquire(&[(Stage::Mux, data.len())], 64).unwrap());
            batch.sample(cx, WriteSample { data: &data, duration: 1, composition_offset: 0, is_sync: true }, &window);
            assert!(!batch.group.is_empty() && POOL.receipt().live > 0);
            batch.finish_copies(mirrors, 1);
            assert!(batch.group.is_empty());
            assert_eq!(POOL.receipt().live, 0);
            assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
            assert!(batch.completed(&mut Report::default()).is_empty());
        });
    }

    #[test]
    fn stop_during_the_last_short_write_prevents_retrying_or_forwarding_the_remainder() {
        struct Slow<'a>(&'a AtomicBool, Vec<u8>);
        impl Write for Slow<'_> {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                assert!(!self.0.swap(true, Ordering::Relaxed), "retried a cancelled sink");
                let n = bytes.len().min(3);
                self.1.extend_from_slice(&bytes[..n]);
                Ok(n)
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let flag = AtomicBool::new(false);
        let stop = Some(&flag);
        let mut slow = Slow(&flag, vec![]);
        let mut first = vec![];
        let mut out = Broadcast {
            first: FollowerSink { file: &mut first, stop },
            copies: vec![FollowerSink { file: &mut slow, stop }],
        };
        // The first file accepted one chunk. Broadcast drops the failed
        // copy, then the first writer must refuse the remaining chunks too.
        let payload = vec![7; 2 * BORROW_PACKET_BYTES];
        let error = out.write_all(&payload).unwrap_err();
        assert_ne!(error.kind(), std::io::ErrorKind::Interrupted);
        assert!(out.copies.is_empty());
        drop(out);
        assert!(slow.1.len() < first.len() && first.len() < payload.len());
        assert!(payload.starts_with(&first) && first.starts_with(&slow.1));
    }

    #[test]
    fn stop_inside_the_final_mixed_trailer_preserves_only_the_previous_stage() {
        static STOP: AtomicBool = AtomicBool::new(false);
        fn cancel(_: &str, _: Vec<u8>) {
            STOP.store(true, Ordering::Relaxed);
        }

        with_job(|cx, window, mp4, webm, _| {
            for (first, last) in [(mp4, webm), (webm, mp4)] {
                STOP.store(false, Ordering::Relaxed);
                let dir = tempfile::tempdir().unwrap();
                let paths = ["first", "last"].map(|name| dir.path().join(name));
                let targets = [(first, paths[0].to_str().unwrap()), (last, paths[1].to_str().unwrap())];
                let mut batch = Batch::new(&targets, Some(&STOP), FrameRate::FPS_30, 1);
                let mut mirrors = batch.start(cx, Some(&[1]));
                let trap = crate::out::create(&cancel, None, targets[1].1);
                if last.format == OutputFormat::WebM {
                    batch.active[0].file = trap;
                } else {
                    mirrors[0] = trap;
                }
                mirrors[0].write_all(&[1]).unwrap();
                batch.sample(cx, WriteSample { data: &[1], duration: 1, composition_offset: 0, is_sync: true }, window);
                batch.finish_copies(mirrors, 1);
                let ready = batch.completed(&mut Report { frames: 1, bytes: 1, ..Default::default() });
                assert!(STOP.load(Ordering::Relaxed));
                assert_eq!(ready.len(), 1);
                assert_eq!(ready[0].report.as_ref().unwrap().path, targets[0].1);
                drop(ready);
                assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
            }
        });
    }

    #[test]
    fn stop_or_incomplete_video_never_finishes_the_mixed_suffix() {
        with_job(|cx, window, mp4, webm, stop| {
            for samples in [0, 2, 1] {
                stop.store(false, Ordering::Relaxed);
                let dir = tempfile::tempdir().unwrap();
                let paths = ["first.webm", "later.mp4"].map(|name| dir.path().join(name));
                let targets = [(webm, paths[0].to_str().unwrap()), (mp4, paths[1].to_str().unwrap())];
                let mut batch = Batch::new(&targets, Some(stop), FrameRate::FPS_30, 1);
                let mut mirrors = batch.start(cx, Some(&[1]));
                batch.active[0].file = crate::out::create(&unreachable_finish, None, targets[0].1);
                mirrors[0] = crate::out::create(&unreachable_finish, None, targets[1].1);
                for _ in 0..samples {
                    batch.sample(cx, WriteSample { data: &[1], duration: 1, composition_offset: 0, is_sync: true }, window);
                }
                // In the complete case Stop arrives after the final sample,
                // before the leader asks for any companion trailers.
                stop.store(samples == 1, Ordering::Relaxed);
                batch.finish_copies(mirrors, 1);
                assert!(batch.completed(&mut Report::default()).is_empty());
                assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
            }
        });
    }
}
