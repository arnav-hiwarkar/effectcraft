//! Audio-only queue siblings. Borrow the leader's one-second mix clock and
//! stage each payload separately until its original publication slot.

use std::cell::OnceCell;
use std::io::Write;
use std::sync::atomic::Ordering;

use effectcraft_project::Comp;
use effectcraft_time::Tick;

use super::{AudioFormat, PcmOutputs, audio_header, bytes_per_sample};
use crate::encode::{mix_channels, mono, pcm_bytes};
use crate::out::Out;
use crate::pipeline::Stage;
use crate::webm_av1::fanout::targets;
use crate::{Cx, ExportError, Fanout, Job, OutputFormat, OutputModule, Progress, Report, Result, StagedFile, io};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Layout {
    channels: u8,
    format: AudioFormat,
    big_endian: bool,
}

impl Layout {
    fn of(output: &OutputModule) -> Self {
        Self { channels: output.audio_channels, format: output.audio_format, big_endian: output.format == OutputFormat::Aiff }
    }
}

fn compatible(leader: &OutputModule, other: &OutputModule) -> bool {
    let valid = |o: &OutputModule| o.format.is_audio_only() && matches!(o.audio_channels, 1 | 2) && (8_000..=192_000).contains(&o.audio_sample_rate);
    valid(leader) && valid(other) && leader.audio_sample_rate == other.audio_sample_rate
}

struct Writer {
    // Close the file before the stage guard tries to remove it on failure.
    file: Out<'static>,
    stage: StagedFile,
    layout: Layout,
    pad: bool,
    expected: u64,
}

impl Writer {
    fn open(job: &Cx, comp: &Comp, output: &OutputModule, path: &str, samples: u64, total: u64) -> Result<Self> {
        let layout = Layout::of(output);
        let channels = u16::from(layout.channels);
        let header = audio_header(layout.big_endian, channels, output.audio_sample_rate, layout.format, samples)?;
        let data = samples * u64::from(channels * bytes_per_sample(layout.format));
        let expected = header.len() as u64 + data + data % 2;
        let (width, height) = output.output_size(comp, job.settings);
        let mut report = Report { path: path.into(), width, height, frames: total, bytes: expected, audio: true, ..Default::default() };
        report.timing.frames = total;
        report.timing.encoder = format!("{}, shared PCM mix", output.format.label());
        report.timing.renderer = "none was needed".into();
        let (mut file, stage) = StagedFile::open(report, output)?;
        file.write_all(&header).map_err(io)?;
        Ok(Self { file, stage, layout, pad: data % 2 == 1, expected })
    }

    fn finish(mut self) -> Result<StagedFile> {
        if self.pad {
            self.file.write_all(&[0]).map_err(io)?;
        }
        if self.file.finish()? != self.expected {
            return Err(io("incomplete staged PCM file"));
        }
        Ok(self.stage)
    }
}

struct Batch<'a> {
    targets: Vec<(&'a OutputModule, &'a str)>,
    active: Vec<Writer>,
    ready: Vec<StagedFile>,
}

impl PcmOutputs for Batch<'_> {
    fn open(&mut self, job: &Cx, comp: &Comp, samples: u64, total: u64) {
        for &(output, path) in &self.targets {
            if job.options.stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
                break;
            }
            match Writer::open(job, comp, output, path, samples, total) {
                Ok(writer) => self.active.push(writer),
                Err(error) => {
                    log::info!("PCM staging open failed: {error}");
                    break;
                }
            }
        }
    }

    fn encode(&mut self, job: &Cx, start: Tick, frames: usize, rate: u32) -> Result<Vec<u8>> {
        if job.options.stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
            return Err(ExportError::Cancelled);
        }
        let stereo = job.timed(Stage::Audio, || mix_channels(job, start, frames, rate, 2));
        let folded = OnceCell::new();
        let pack = |layout: Layout| {
            job.timed(Stage::Audio, || {
                let source = if layout.channels == 1 { folded.get_or_init(|| mono(&stereo).collect::<Vec<_>>()) } else { &stereo };
                pcm_bytes(source, layout.format, layout.big_endian)
            })
        };
        let leader = Layout::of(job.output);
        let encoded = pack(leader);
        // Keep only the leader's bytes and one other layout live. Always
        // visit files in publication order so a failed writer loses its suffix.
        let mut keep = 0;
        'groups: for group in self.active.chunk_by_mut(|a, b| a.layout == b.layout) {
            let Some(first) = group.first() else { continue };
            let alternate = (first.layout != leader).then(|| pack(first.layout));
            let bytes = alternate.as_deref().unwrap_or(&encoded);
            for writer in group {
                if job.options.stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
                    return Err(ExportError::Cancelled);
                }
                if let Err(error) = job.timed(Stage::Write, || writer.file.write_all(bytes)) {
                    log::info!("PCM staging write failed: {error}");
                    break 'groups;
                }
                keep += 1;
            }
        }
        self.active.truncate(keep);
        Ok(encoded)
    }

    fn finish(&mut self) {
        for writer in self.active.drain(..) {
            match writer.finish() {
                Ok(stage) => self.ready.push(stage),
                Err(error) => {
                    log::info!("PCM staging close failed: {error}");
                    break;
                }
            }
        }
    }
}

/// Mix adjacent WAV and AIFF outputs of one queue item at the same sample
/// rate. Publish the returned prefix in order and run any suffix normally.
/// All stages use the leader's render span and must name fresh files in
/// its directory. The leader's timing includes all mixing and stage writes.
pub async fn export_pcm_fanout(
    job: &Job<'_>,
    followers: &[(&OutputModule, &str)],
    progress: &mut dyn FnMut(&Progress) -> bool,
) -> Result<(Report, Vec<StagedFile>)> {
    let comp = job.project.comp(job.comp).ok_or(ExportError::NoComp)?;
    let targets = targets(job, followers, job.settings.frame_count(comp), compatible);
    if targets.is_empty() {
        return crate::export_continuous_async(job, progress).await.map(|report| (report, vec![]));
    }
    let mut batch = Batch { targets, active: vec![], ready: vec![] };
    let outputs = Fanout { pcm: Some(&mut batch), ..Default::default() };
    let mut report = crate::export_with_setup(job, progress, crate::kept::RateReuse::Whole, false, outputs, |_| {}, |_| {}).await?;
    if !batch.ready.is_empty() {
        report.timing.encoder.push_str(&format!(", staged {} outputs from the same PCM mix", batch.ready.len()));
    }
    Ok((report, batch.ready))
}
