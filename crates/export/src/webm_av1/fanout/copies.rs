//! Independent MP4 files with one render, video encoder, audio mix and mux.
//! No public path is reopened. A copy cannot outlive a failed leader.

use std::io::{self, Seek, SeekFrom, Write};
use std::sync::atomic::AtomicBool;

use super::{Av1Muxes, Channels, Cx, Job, Ordering, Out, OutputFormat, OutputModule, Progress, Report, Result, StagedMovie, Window, WriteSample};
use crate::ExportError;

pub(super) fn identical(leader: &OutputModule, other: &OutputModule) -> bool {
    // Include every audio and metadata control, even inactive ones. Only the
    // delivery template and the module's display name are absent from MP4.
    let projected = OutputModule { output: other.output.clone(), name: other.name.clone(), ..leader.clone() };
    projected == *other
}

// Broadcast truncates a failed mirror and its suffix mid-stream. Drop each
// writer (including its worker join) before removing its private file.
pub(crate) struct Mp4Mirror {
    pub(super) file: Out<'static>,
    stage: StagedMovie,
}

impl Write for Mp4Mirror {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.file.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl Seek for Mp4Mirror {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.file.seek(pos)
    }
}

pub(super) struct Copies<'a> {
    targets: &'a [(&'a OutputModule, &'a str)],
    stop: Option<&'a AtomicBool>,
    ready: Vec<StagedMovie>,
}

impl Copies<'_> {
    // MP4 files must be ready for the initial mux header. Open intervening
    // WebMs here too so a failed slot stops both kinds of speculative work.
    pub(super) fn start_with(&mut self, job: &Cx, mut webm: impl FnMut(&OutputModule, &str) -> Result<()>) -> Vec<Mp4Mirror> {
        let mut files = Vec::new();
        for &(output, path) in self.targets {
            if job.options.stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
                break;
            }
            if output.format == OutputFormat::WebM {
                if let Err(e) = webm(output, path) {
                    log::info!("queue fanout declined WebM staging: {e}");
                    break;
                }
                continue;
            }
            let report = Report { path: path.into(), ..Default::default() };
            match StagedMovie::open(job, report, output) {
                Ok((file, stage)) => {
                    files.push(Mp4Mirror { file, stage });
                }
                Err(e) => {
                    log::info!("queue fanout declined MP4 staging: {e}");
                    break;
                }
            }
        }
        files
    }

    // The primary has closed. A shorter broadcast or a failed seek, flush
    // or sync ends the prefix across *both* containers. Do not finish a
    // later file just to discard it at publication. Drop the remaining file
    // handles before their stage guards remove the private names.
    pub(super) fn finish_with(&mut self, copies: Vec<Mp4Mirror>, bytes: u64, mut webm: impl FnMut() -> Option<Result<StagedMovie>>) {
        let mut files = copies.into_iter();
        for &(output, _) in self.targets {
            if self.stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
                break;
            }
            let stage = if output.format == OutputFormat::WebM {
                match webm() {
                    Some(Ok(stage)) => stage,
                    Some(Err(e)) => {
                        log::info!("queue fanout abandoned a WebM trailer: {e}");
                        break;
                    }
                    None => break,
                }
            } else {
                let Some(Mp4Mirror { file, stage }) = files.next() else { break };
                if !matches!(file.finish(), Ok(n) if n == bytes) {
                    log::info!("queue fanout abandoned an incomplete MP4 copy");
                    break;
                }
                stage
            };
            self.ready.push(stage);
        }
    }
}

impl Av1Muxes for Copies<'_> {
    fn start(&mut self, job: &Cx, _: Option<&[u8]>) -> Vec<Mp4Mirror> {
        self.start_with(job, |_, _| Err(crate::io("WebM requires an AV1 packet muxer")))
    }

    fn finish_copies(&mut self, copies: Vec<Mp4Mirror>, bytes: u64) {
        self.finish_with(copies, bytes, || None);
    }

    fn sample(&mut self, _: &Cx, _: WriteSample<'_>, _: &Window<'_>) {}
}

/// Stage a prefix of identical AV1 MP4 deliveries from one immutable render
/// snapshot. The caller publishes in queue order and exports the remaining
/// suffix normally. All encoding and staging costs belong to the leader.
pub async fn export_av1_copies(
    job: &Job<'_>,
    followers: &[(&OutputModule, &str)],
    progress: &mut dyn FnMut(&Progress) -> bool,
) -> Result<(Report, Vec<StagedMovie>)> {
    if job.output.format != OutputFormat::Av1 {
        return crate::export_continuous_async(job, progress).await.map(|report| (report, vec![]));
    }
    export_mp4_copies(job, followers, progress).await
}

/// Broadcast one complete AVC, HEVC or AV1 MP4, including AAC and final
/// seek patches. Only the leader negotiates the encoder. No independent
/// group or partial bitrate history participates in this export.
pub async fn export_mp4_copies(
    job: &Job<'_>,
    followers: &[(&OutputModule, &str)],
    progress: &mut dyn FnMut(&Progress) -> bool,
) -> Result<(Report, Vec<StagedMovie>)> {
    let comp = job.project.comp(job.comp).ok_or(ExportError::NoComp)?;
    let vfr = job.output.format == OutputFormat::Hevc && std::env::var_os("EFFECTCRAFT_HEVC_VFR").is_some_and(|v| v == "1");
    let targets = if matches!(job.output.format, OutputFormat::H264 | OutputFormat::Hevc | OutputFormat::Av1)
        && !vfr
        && job.output.channels != Channels::Rgba
        && !job.output.include_project_link
        && !effectcraft_render::passes::is_deferred(job.accel)
        && (job.options.storage.is_none() || !job.settings.storage_overflow)
    {
        super::file_targets(job, followers, job.settings.frame_count(comp), identical)
    } else {
        Vec::new()
    };
    let policy = if job.options.kept.is_some()
        && job.options.strict_footage
        && !job.options.staged_timeline
        && job.sink.is_none()
        && matches!(job.output.format, OutputFormat::H264 | OutputFormat::Hevc)
        && std::env::var_os("EFFECTCRAFT_CONTINUOUS_SPILL").map_or(cfg!(unix), |v| v == "1")
    {
        crate::kept::RateReuse::Spill
    } else {
        crate::kept::RateReuse::Whole
    };
    let admitted = !targets.is_empty();
    let mut batch = Copies::new(&targets, job.options.stop);
    let muxes = admitted.then_some(&mut batch as &mut dyn Av1Muxes);
    let mut leader = crate::export_with_policy(job, progress, policy, false, muxes, |_| {}).await?;
    let stages = batch.completed(&leader);
    if !stages.is_empty() {
        leader.timing.encoder.push_str(&format!(", staged {} identical MP4 outputs", stages.len()));
    }
    Ok((leader, stages))
}

impl<'a> Copies<'a> {
    pub(super) fn new(targets: &'a [(&'a OutputModule, &'a str)], stop: Option<&'a AtomicBool>) -> Self {
        Self { targets, stop, ready: vec![] }
    }

    pub(super) fn completed(&mut self, leader: &Report) -> Vec<StagedMovie> {
        // Only successful leader validation and publication reach this point.
        for stage in &mut self.ready {
            if stage.recipe.format == OutputFormat::WebM {
                continue;
            }
            if let Some(report) = &mut stage.report {
                report.frames = leader.frames;
                report.width = leader.width;
                report.height = leader.height;
                report.bytes = leader.bytes;
                report.audio = leader.audio;
                report.timing.frames = leader.frames;
                report.timing.renderer.clone_from(&leader.timing.renderer);
                report.timing.encoder = match stage.recipe.format {
                    OutputFormat::H264 => "shared H.264 MP4 stream",
                    OutputFormat::Hevc => "shared HEVC MP4 stream",
                    _ => "shared AV1 MP4 stream",
                }
                .into();
            }
        }
        std::mem::take(&mut self.ready)
    }
}
