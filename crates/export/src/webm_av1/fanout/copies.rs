//! Independent MP4 files with one render, video encoder, audio mix and mux.
//! No public path is reopened. A copy cannot outlive a failed leader.

use super::{Av1Muxes, Channels, Cx, Job, Ordering, Out, OutputFormat, OutputModule, Progress, Report, Result, StagedMovie, Window, WriteSample};
use crate::ExportError;

fn identical(leader: &OutputModule, other: &OutputModule) -> bool {
    // Include every audio and metadata control, even inactive ones. Only the
    // delivery template and the module's display name are absent from MP4.
    let projected = OutputModule { output: other.output.clone(), name: other.name.clone(), ..leader.clone() };
    projected == *other
}

struct Copies<'a> {
    targets: Vec<(&'a OutputModule, &'a str)>,
    stages: Vec<StagedMovie>,
    closed: usize,
}

impl Av1Muxes for Copies<'_> {
    fn start_copies(&mut self, job: &Cx) -> Vec<Out<'static>> {
        let mut files = Vec::new();
        for &(output, path) in &self.targets {
            if job.options.stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
                break;
            }
            let report = Report { path: path.into(), ..Default::default() };
            match StagedMovie::open(report, output) {
                Ok((file, stage)) => {
                    files.push(file);
                    self.stages.push(stage);
                }
                Err(e) => {
                    log::info!("queue fanout declined MP4 staging: {e}");
                    break;
                }
            }
        }
        files
    }

    fn finish_copies(&mut self, copies: Vec<Out<'static>>, bytes: u64) {
        for file in copies {
            // The optional file worker can still fail after accepting writes.
            if !matches!(file.finish(), Ok(n) if n == bytes) {
                log::info!("queue fanout abandoned an incomplete MP4 copy");
                break;
            }
            self.closed += 1;
        }
    }

    fn open(&mut self, _: &Cx, _: &[u8]) {}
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
    let followers = if job.output.format == OutputFormat::Av1 { followers } else { &[] };
    export_mp4_copies(job, followers, progress).await
}

/// Mirror a software H.264, HEVC or AV1 MP4 to independent files while
/// muxing. The first change to any recipe field except path or name ends
/// the run. Explicit HEVC variable-duration encoding keeps its own writer.
pub async fn export_mp4_copies(
    job: &Job<'_>,
    followers: &[(&OutputModule, &str)],
    progress: &mut dyn FnMut(&Progress) -> bool,
) -> Result<(Report, Vec<StagedMovie>)> {
    let comp = job.project.comp(job.comp).ok_or(ExportError::NoComp)?;
    let format = job.output.format;
    let vfr = format == OutputFormat::Hevc && std::env::var("EFFECTCRAFT_HEVC_VFR").is_ok_and(|v| v == "1");
    let targets = if matches!(format, OutputFormat::H264 | OutputFormat::Hevc | OutputFormat::Av1)
        && !vfr
        && job.output.channels != Channels::Rgba
        && !job.output.include_project_link
    {
        super::targets(job, followers, job.settings.frame_count(comp), identical)
    } else {
        Vec::new()
    };
    if targets.is_empty() {
        return crate::export_continuous_async(job, progress).await.map(|report| (report, vec![]));
    }
    let mut batch = Copies { targets, stages: vec![], closed: 0 };
    let mut leader = crate::export_with_policy(job, progress, crate::kept::RateReuse::Whole, false, Some(&mut batch), |_| {}).await?;
    // Only successful leader validation and publication reach this point.
    batch.stages.truncate(batch.closed);
    for stage in &mut batch.stages {
        if let Some(report) = &mut stage.report {
            report.frames = leader.frames;
            report.width = leader.width;
            report.height = leader.height;
            report.bytes = leader.bytes;
            report.audio = leader.audio;
            report.timing.frames = leader.frames;
            report.timing.renderer.clone_from(&leader.timing.renderer);
            report.timing.encoder = format!("shared {} MP4 stream", format.label());
        }
    }
    if batch.closed > 0 {
        leader.timing.encoder.push_str(&format!(", staged {} identical MP4 outputs", batch.closed));
    }
    Ok((leader, batch.stages))
}
