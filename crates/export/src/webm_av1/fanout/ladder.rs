//! One cropped CPU image per clock tick. Never resize from another rendition
//! or restart a bitrate controller at a cluster or keyframe boundary.

use effectcraft_project::render_queue::{RateControlMode, ResizeQuality, WebmVideoCodec};
use effectcraft_raster::Image;
use effectcraft_time::{FrameRate, Tick};
use rayon::prelude::{IntoParallelIterator, ParallelIterator};

use super::{Block, MAX_GROUP_BYTES, StagedWebm, Writer, frame_ms, same_picture, targets, video_track};
use crate::credits::{self, Permit, Stage};
use crate::encode::{Packet, Pixels, VideoEncoder, output_codes};
use crate::hevc_av1::Av1;
use crate::pipeline::{Stage as Phase, resize_output};
use crate::webm::OpusMix;
use crate::webm_av1::Renditions;
use crate::{Channels, Cx, ExportError, Fanout, Job, OutputFormat, OutputModule, Progress, Report, Result};

fn compatible(leader: &OutputModule, other: &OutputModule) -> bool {
    let rated = |output: &OutputModule| {
        output.format == OutputFormat::WebM
            && output.webm_codec == WebmVideoCodec::Av1
            && output.codec.rate_control == RateControlMode::Bitrate
            && output.bitrate_kbps >= 50
            && output.channels != Channels::Rgba
    };
    if !rated(leader) || !rated(other) || leader.resize.enabled {
        return false;
    }
    let projected = OutputModule { bitrate_kbps: other.bitrate_kbps, resize: other.resize, ..leader.clone() };
    same_picture(&projected, other)
}

struct Rung {
    encoder: Av1,
    writer: Writer,
    share_opus: bool,
    size: (u32, u32),
    quality: ResizeQuality,
    kbps: u32,
    group: Vec<Block>,
    mux: Vec<Permit>,
    _working_set: Option<Permit>,
}

impl Rung {
    fn open(job: &Cx, output: &OutputModule, path: &str, rate: FrameRate, total: u64, room: &mut u64) -> Result<Self> {
        let comp = job.comp().ok_or(ExportError::NoComp)?;
        let (w, h) = output.output_size(comp, job.settings);
        let (width, height) = job.output.output_size(comp, job.settings);
        // Same conservative padded working-set estimate as GOP lanes, plus
        // the scaled image and the possible 2x bicubic prefilter surface.
        let work = 40 * u64::from(w.max(128)) * u64::from(h.max(128));
        let scale = if (w, h) == (width, height) { 0 } else { 80 * u64::from(w) * u64::from(h) };
        if w > width || h > height || work + scale > *room {
            return Err(ExportError::Unsupported("AV1 ladder dimensions or encoder budget exceeded".into()));
        }
        let permit = if credits::enabled() {
            let request = [(Stage::Encode, work as usize), (Stage::Convert, scale as usize)];
            Some(credits::try_acquire_set(&request).ok_or_else(|| ExportError::Unsupported("AV1 ladder credits unavailable".into()))?)
        } else {
            None
        };
        let codes = output_codes(&job.project.settings, output.channels);
        let encoder = Av1::new(w, h, rate, output, codes)?;
        let video = video_track("V_AV1", Some(&encoder.av1c()), rate, w, h, false, codes);
        let writer = Writer::new(job, output, path, &video, rate, total)?;
        // All rungs share a snapshot, span and admission clock. Opus always
        // mixes at 48 kHz, independent of the saved PCM format and rate.
        // Only share when both tracks are present and every encoder input
        // in webm::opus_encoder matches. Keep each file's own validated header.
        let share_opus = writer.audio.enabled()
            && crate::wants_audio(job)
            && output.audio_channels == job.output.audio_channels
            && output.opus_application == job.output.opus_application
            && output.opus_bitrate_kbps == job.output.opus_bitrate_kbps;
        *room -= work + scale;
        Ok(Self {
            encoder,
            writer,
            share_opus,
            size: (w, h),
            quality: output.resize.quality,
            kbps: output.bitrate_kbps,
            group: vec![],
            mux: vec![],
            _working_set: permit,
        })
    }

    fn encode(&mut self, job: &Cx, index: u64, image: &Image, pixels: &Pixels) -> Result<Vec<Packet>> {
        let (w, h) = self.size;
        if (w, h) == (image.width, image.height) {
            return self.encoder.encode(pixels, index);
        }
        let comp = job.comp().ok_or(ExportError::NoComp)?;
        let scaled = resize_output(image, w, h, self.quality);
        let input = self.encoder.input(job.project.settings.bit_depth);
        let converted = input.pack(job, comp, &scaled, job.output.channels, w, h);
        self.encoder.encode(&converted, index)
    }
}

/// Indexed results preserve the queue prefix even when an encoder fails.
/// Reserve through the final write. A refusal leaves every track untouched.
struct EncodedAudio {
    packets: Vec<Option<Result<Vec<Block>>>>,
    _grant: crate::resources::Grant,
    _mux: Option<Permit>,
}

impl EncodedAudio {
    fn prepare(job: &Cx, rungs: &mut [Rung], until: Tick, last: bool, mix: &OpusMix) -> Option<Self> {
        let independent = |r: &Rung| !r.share_opus && r.writer.audio.enabled();
        let count = rungs.iter().filter(|r| independent(r)).count();
        if count < 2 || !mix.fits_parallel_group() || stopped(job) {
            return None;
        }
        let width = count.min(rayon::current_num_threads());
        if width < 2 {
            return None;
        }
        // At most one second per track, including PCM, packet storage and
        // scratch headroom. No new thread pool and no queued file writes.
        let grant = crate::resources::try_acquire(width, count << 20, 0)?;
        let mux = if credits::enabled() { Some(credits::try_acquire(Stage::Mux, count << 18)?) } else { None };
        let tracks: Vec<_> = rungs.iter_mut().map(|r| independent(r).then_some(&mut r.writer.audio)).collect();
        let packets = job.timed(Phase::Audio, || {
            tracks
                .into_par_iter()
                .map(|track| {
                    let mut sound = Vec::new();
                    let push = |ms, data, discard_ns| sound.push(Block { ms, track: 2, key: true, data, discard_ns });
                    let result = track?.encode_shared(mix, until, last, push)?;
                    Some(result.map(|()| sound))
                })
                .collect()
        });
        Some(Self { packets, _grant: grant, _mux: mux })
    }
}

struct Ladder<'a> {
    targets: Vec<(&'a OutputModule, &'a str)>,
    rate: FrameRate,
    total: u64,
    seen: u64,
    active: Vec<Rung>,
    ready: Vec<StagedWebm>,
    remaining: usize,
    pool: Option<&'static credits::Pool>,
}

impl Renditions for Ladder<'_> {
    fn open(&mut self, job: &Cx) {
        let mut room = job.free_memory().map_or(320 << 20, |bytes| (bytes / 4).min(320 << 20));
        for &(output, path) in &self.targets {
            if stopped(job) {
                break;
            }
            match Rung::open(job, output, path, self.rate, self.total, &mut room) {
                Ok(rung) => self.active.push(rung),
                Err(error) => {
                    log::info!("AV1 ladder stopped admitting outputs: {error}");
                    break;
                }
            }
        }
    }

    fn picture(&mut self, job: &Cx, index: u64, image: &Image, pixels: &Pixels, packets: &[Packet]) {
        let [leader] = packets else {
            self.active.clear();
            return;
        };
        if index != self.seen || index >= self.total || leader.cto != 0 || leader.data.is_empty() || (index == 0 && !leader.key) || !job.sound() {
            self.active.clear();
            return;
        }
        self.seen += 1;
        // Retain only a complete prefix. No retries, channel waits or lock
        // held across an encode. The queue will render the suffix normally.
        let mut keep = 0;
        for rung in &mut self.active {
            if stopped(job) {
                break;
            }
            let Ok(mut output) = job.timed(Phase::Encode, || rung.encode(job, index, image, pixels)) else { break };
            let Some(packet) = output.pop() else { break };
            let bytes = packet.data.capacity();
            if !output.is_empty() || packet.key != leader.key || packet.cto != 0 || packet.data.is_empty() || bytes > self.remaining {
                break;
            }
            if let Some(pool) = self.pool {
                let ceiling = effectcraft_render::memory::Accountant::global().budget();
                let Some(permit) = pool.acquire(&[(Stage::Mux, bytes)], ceiling) else { break };
                rung.mux.push(permit);
            }
            self.remaining -= bytes;
            rung.group.push(Block { ms: frame_ms(self.rate, index), track: 1, key: packet.key, data: packet.data, discard_ns: 0 });
            keep += 1;
        }
        self.active.truncate(keep);
    }

    fn drain(&mut self, job: &Cx, until: Tick, last: bool, leader: &[Block], mix: &mut OpusMix) {
        let mut prepared = EncodedAudio::prepare(job, &mut self.active, until, last, mix);
        let mut keep = 0;
        for rung in &mut self.active {
            if stopped(job) || rung.group.is_empty() {
                break;
            }
            let result = if rung.share_opus {
                // The leader has already sorted its cluster. Borrow only
                // audio, including the one final DiscardPadding, in order.
                job.timed(Phase::Write, || rung.writer.write_group(&rung.group, leader.iter().filter(|b| b.track == 2)))
            } else if let Some(result) = prepared.as_mut().and_then(|batch| batch.packets.get_mut(keep)).and_then(Option::take) {
                result.and_then(|sound| job.timed(Phase::Write, || rung.writer.write_group(&rung.group, &sound)))
            } else {
                rung.writer.group(job, &rung.group, until, last, mix)
            };
            if let Err(error) = result {
                log::info!("AV1 ladder group refused: {error}");
                break;
            }
            rung.group.clear();
            rung.mux.clear();
            keep += 1;
        }
        self.active.truncate(keep);
        self.remaining = MAX_GROUP_BYTES;
        if last && self.seen == self.total && job.sound() {
            for mut rung in self.active.drain(..) {
                if stopped(job) || !rung.encoder.flush().is_ok_and(|tail| tail.is_empty()) {
                    break;
                }
                let label = format!("AV1 ladder, independent {} kbps target", rung.kbps);
                match job.timed(Phase::Write, || rung.writer.finish(label, "shared WebM source")) {
                    Ok(stage) => self.ready.push(stage),
                    Err(error) => {
                        log::info!("AV1 ladder trailer refused: {error}");
                        break;
                    }
                }
            }
        }
    }
}

fn stopped(job: &Cx) -> bool {
    job.options.stop.is_some_and(|stop| stop.load(std::sync::atomic::Ordering::Relaxed))
}

/// Render a bitrate-controlled AV1 WebM and a prefix of WebM renditions.
/// The leader is unresized. Followers may downsize and choose their own
/// bitrate and audio. Publish stages in order, then export any suffix normally.
pub async fn export_av1_ladder(
    job: &Job<'_>,
    followers: &[(&OutputModule, &str)],
    progress: &mut dyn FnMut(&Progress) -> bool,
) -> Result<(Report, Vec<StagedWebm>)> {
    run(job, followers, progress, credits::enabled().then_some(&credits::SHARED)).await
}

async fn run(
    job: &Job<'_>,
    followers: &[(&OutputModule, &str)],
    progress: &mut dyn FnMut(&Progress) -> bool,
    pool: Option<&'static credits::Pool>,
) -> Result<(Report, Vec<StagedWebm>)> {
    let comp = job.project.comp(job.comp).ok_or(ExportError::NoComp)?;
    let total = job.settings.frame_count(comp);
    let targets = targets(job, followers, total, compatible);
    if targets.is_empty() {
        return crate::export_continuous_async(job, progress).await.map(|report| (report, vec![]));
    }
    let mut ladder = Ladder { targets, rate: job.settings.rate(comp), total, seen: 0, active: vec![], ready: vec![], remaining: MAX_GROUP_BYTES, pool };
    let outputs = Fanout { packets: None, ladder: Some(&mut ladder) };
    let mut report = crate::export_with_setup(job, progress, crate::kept::RateReuse::Whole, false, outputs, |_| {}, |_| {}).await?;
    report.timing.encoder.push_str(&format!(", staged {} of {} AV1 ladder outputs", ladder.ready.len(), ladder.targets.len()));
    Ok((report, ladder.ready))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::mpsc;
    use std::time::Duration;

    use effectcraft_project::render_queue::{AudioOutput, RenderSettings};
    use effectcraft_project::{Comp, ItemKind, Project};
    use effectcraft_render::passes::block_on;

    use super::*;

    #[test]
    fn single_worker_mux_refusal_after_a_complete_group_abandons_private_files() {
        // The worker owns the permit until export returns. Waiting for space
        // instead of declining would deadlock. Bound that failure in CI.
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let workers = rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap();
            workers.install(refuse_next_group);
            tx.send(()).unwrap();
        });
        rx.recv_timeout(Duration::from_secs(90)).expect("one worker must finish without waiting for a mux permit");
    }

    fn refuse_next_group() {
        const LIMIT: usize = 1 << 20;
        static POOL: credits::Pool = credits::Pool::new(LIMIT);
        let dir = tempfile::tempdir().unwrap();
        let rate = FrameRate::FPS_30;
        let mut project = Project::default();
        let comp = Comp::new(32, 24, rate, rate.tick_of(7));
        let id = project.add_item("Ladder", Default::default(), None, ItemKind::Comp(comp.into()));
        let output = OutputModule { webm_codec: WebmVideoCodec::Av1, audio: AudioOutput::Off, ..OutputModule::for_format(OutputFormat::WebM) };
        let low = OutputModule { bitrate_kbps: 100, ..output.clone() };
        let [master, first, reference] = ["master.webm", "low.webm", "reference.webm"].map(|p| dir.path().join(p));
        let job = Job {
            project: &project,
            comp: id,
            settings: &RenderSettings::default(),
            output: &output,
            path: master.to_str().unwrap(),
            footage: &effectcraft_render::NoFootage,
            expr: None,
            accel: None,
            sink: None,
            nested_switches: true,
            options: crate::JobOptions { strict_footage: true, ..Default::default() },
        };
        let targets = [(&low, first.to_str().unwrap())];
        let mut held = None;
        let mut pressure = |p: &Progress| {
            if p.done > 0 && p.done < p.total && held.is_none() {
                assert!(POOL.receipt().stage(Stage::Mux).peak > 0);
                held = Some(POOL.acquire(&[(Stage::Mux, LIMIT)], LIMIT).unwrap());
            }
            true
        };
        let (_, stages) = block_on(run(&job, &targets, &mut pressure, Some(&POOL))).unwrap();
        assert!(held.is_some() && POOL.receipt().denied > 0);
        assert!(stages.is_empty() && !first.exists());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        drop(held);
        assert_eq!(POOL.receipt().live, 0);
        crate::export(&Job { path: reference.to_str().unwrap(), ..job }, &mut |_| true).unwrap();
        assert!(fs::read(master).unwrap() == fs::read(reference).unwrap());
    }
}
