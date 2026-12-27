//! One source per clock tick. Never resize from another rendition
//! or restart a bitrate controller at a cluster or keyframe boundary.

mod poses;
mod reconstruct;

use std::sync::Arc;

use effectcraft_project::Comp;
use effectcraft_project::render_queue::{RateControlMode, ResizeQuality, WebmVideoCodec};
use effectcraft_raster::Image;
use effectcraft_time::{FrameRate, Tick};
use rayon::prelude::{IndexedParallelIterator, IntoParallelIterator, IntoParallelRefMutIterator, ParallelIterator};

use super::{Block, MAX_GROUP_BYTES, StagedWebm, Writer, file_targets, frame_ms, video_for_delivery, video_track};
use crate::credits::{self, Permit, Stage};
use crate::encode::{Input, Packet, Pixels, VideoEncoder, output_codes};
use crate::hevc_av1::Av1;
use crate::hevc_av1::ladder::{Input as LadderInput, Scaled};
use crate::pipeline::{Stage as Phase, resize_output};
use crate::webm::OpusMix;
use crate::webm_av1::Renditions;
use crate::{Channels, Cx, ExportError, Fanout, Job, OutputFormat, OutputModule, Progress, Report, Result};

fn webm_av1(output: &OutputModule) -> bool {
    output.format == OutputFormat::WebM && output.webm_codec == WebmVideoCodec::Av1 && output.channels != Channels::Rgba
}

/// The command API allows missing footage by default. Share a live frame
/// across rates only when no visual or audio input can be a file. Walk even
/// hidden layers and matte providers. This grants no cross-time reuse.
pub(super) fn generated_queue(job: &Job<'_>) -> bool {
    use std::collections::HashSet;

    use effectcraft_project::{GroupKind, ItemKind, LayerSource, Node};

    if !webm_av1(job.output) || job.options.renderer.is_none() {
        return false;
    }
    let mut seen = HashSet::from([job.comp]);
    let mut pending = vec![job.comp];
    let mut remaining = 4096;
    while let Some(id) = pending.pop() {
        let Some(item) = job.project.item(id) else { return false };
        let ItemKind::Comp(comp) = &item.kind else { return false };
        if item.id != id || item.proxy.is_some() || comp.essential.is_some() || comp.layers.len() > remaining {
            return false;
        }
        remaining -= comp.layers.len();
        for layer in &comp.layers {
            if layer.props.any_prop(&mut |p| p.has_expression()) {
                return false;
            }
            if layer.effects().is_some_and(|fx| {
                !fx.children.iter().all(|node| {
                    let Node::Group(group) = node else { return false };
                    let GroupKind::Effect { effect } = &group.kind else { return false };
                    matches!(effect.as_str(), "ec.blur.fastbox" | "ec.stylize.glow" | "ec.perspective.dropshadow")
                })
            }) {
                return false;
            }
            match layer.source {
                LayerSource::Comp { item } => {
                    if seen.insert(item) {
                        pending.push(item);
                    }
                }
                LayerSource::Solid { item } => {
                    let Some(solid) = job.project.item(item) else { return false };
                    if solid.id != item || solid.proxy.is_some() || !matches!(solid.kind, ItemKind::Solid(_)) {
                        return false;
                    }
                }
                LayerSource::Shape | LayerSource::Null | LayerSource::Camera | LayerSource::Light { .. } => {}
                _ => return false,
            }
        }
    }
    true
}

fn rated(output: &OutputModule) -> bool {
    webm_av1(output) && output.codec.rate_control == RateControlMode::Bitrate && output.bitrate_kbps >= 50
}

fn same_resize(a: &OutputModule, b: &OutputModule) -> bool {
    // frame_size returns the crop unchanged when disabled. With aspect
    // locked it derives height from width and the common cropped frame.
    let mut resize = a.resize;
    if !resize.enabled && !b.resize.enabled {
        return true;
    }
    if resize.lock_aspect && b.resize.lock_aspect {
        resize.height = b.resize.height;
    }
    resize == b.resize
}

fn same_picture(leader: &OutputModule, other: &OutputModule) -> bool {
    // Templates keep dormant controls across format and mode changes.
    // Compare a projection only. Publication still checks the raw module.
    let mut video = video_for_delivery(leader, other);
    if same_resize(leader, other) {
        video.resize = other.resize;
    }
    if !leader.crop.enabled && !other.crop.enabled {
        video.crop = other.crop;
    }
    // WebM AV1 takes its rate mode and quantizer from av1_config. The
    // legacy WebM switch and generic quality slider belong to VP9 here.
    video.webm_bitrate = other.webm_bitrate;
    video.quality = other.quality;
    if video.codec.rate_control == RateControlMode::Bitrate {
        video.codec.quality = other.codec.quality;
    }
    video == *other
}

fn compatible(leader: &OutputModule, other: &OutputModule, copies_only: bool) -> bool {
    // Parallel quality GOPs and cache hits can bypass picture() entirely.
    // Only exact video copies can consume their completed groups.
    if leader.codec.rate_control == RateControlMode::Quality {
        return webm_av1(leader) && webm_av1(other) && same_picture(leader, other);
    }
    if !rated(leader) || !rated(other) {
        return false;
    }
    if copies_only {
        return same_picture(leader, other);
    }
    let projected = OutputModule { bitrate_kbps: other.bitrate_kbps, resize: other.resize, ..leader.clone() };
    same_picture(&projected, other)
}

// A mux group can span GOPs or end mid-GOP. Only the start of the movie
// must be a keyframe. Opus blocks may have the same timestamps as video.
fn complete_group(rate: FrameRate, start: u64, end: u64, blocks: &[Block]) -> bool {
    let mut video = blocks.iter().filter(|b| b.track == 1);
    start < end
        && (start..end).all(|k| video.next().is_some_and(|b| b.ms == frame_ms(rate, k) && (k != 0 || b.key) && !b.data.is_empty() && b.discard_ns == 0))
        && video.next().is_none()
}

// Admission fixes the crop, channel selection, depth, colour and AV1 input
// layout. Only the resolved size and filter can change the packed picture.
struct Scale {
    size: (u32, u32),
    quality: Option<ResizeQuality>,
    pixels: Arc<Scaled>,
}

struct Rung {
    writer: Writer,
    share_opus: bool,
    // None borrows the leader's actual video track and accepted blocks.
    video: Option<usize>,
}

impl Rung {
    // Only a suffix can disappear. The first track in an adjacent run
    // therefore keeps its codec history as long as any copy needs it.
    fn same_sound(&self, other: &Self) -> bool {
        self.share_opus == other.share_opus && self.writer.soundtrack == other.writer.soundtrack
    }

    fn open(job: &Cx, output: &OutputModule, path: &str, rate: FrameRate, total: u64, track: &[u8], video: Option<usize>) -> Result<Self> {
        let writer = Writer::new(job, output, path, track, rate, total)?;
        // All rungs share a snapshot, span and admission clock. Opus always
        // mixes at 48 kHz, independent of the saved PCM format and rate.
        // Only share when both tracks are present and every encoder input
        // in webm::opus_encoder matches. Keep each file's own validated header.
        let share_opus = writer.audio.enabled()
            && crate::wants_audio(job)
            && output.audio_channels == job.output.audio_channels
            && output.opus_application == job.output.opus_application
            && output.opus_bitrate_kbps == job.output.opus_bitrate_kbps;
        Ok(Self { writer, share_opus, video })
    }
}

// Allocate a continuous controller and packet storage only for the first
// occurrence of each distinct non-leader recipe. The index is in file order.
struct Video {
    first: usize,
    track: Vec<u8>,
    encoder: Av1<'static>,
    scale: Option<usize>,
    packet_room: usize,
    pending: Option<Packet>,
    group: Vec<Block>,
    mux: Vec<Permit>,
    _working_set: Option<Permit>,
}

impl Video {
    fn open(job: &Cx, output: &OutputModule, first: usize, rate: FrameRate, room: &mut u64, scales: &mut Vec<Scale>) -> Result<Self> {
        let comp = job.comp().ok_or(ExportError::NoComp)?;
        let (w, h) = output.output_size(comp, job.settings);
        let leader = job.output.output_size(comp, job.settings);
        let mut source = job.output.clone();
        source.resize.enabled = false;
        let (width, height) = source.output_size(comp, job.settings);
        // Same conservative padded working-set estimate as GOP lanes, plus
        // the scaled image and the possible 2x bicubic prefilter surface.
        let padded = u64::from(w.max(128)) * u64::from(h.max(128));
        let work = 40 * padded;
        let quality = ((w, h) != (width, height)).then_some(output.resize.quality);
        let from_leader = (w, h) == leader && quality.is_none_or(|q| q == job.output.resize.quality);
        // The first user owns the conversion permit. Prefix truncation can
        // never retire that user while another rung still needs the planes.
        let shared = scales.iter().position(|s| s.size == (w, h) && s.quality == quality);
        let surfaces = match quality {
            None => 0,
            Some(_) if from_leader || shared.is_some() => 0,
            Some(ResizeQuality::High) if width > 2 * w && height > 2 * h => 5,
            Some(_) => 1,
        };
        let scratch = surfaces * 16 * u64::from(w) * u64::from(h);
        let supported = |size: (u32, u32)| (size.0 <= width && size.1 <= height) || reconstruct::enlargement((width, height), size);
        if !supported(leader) || !supported((w, h)) || work + scratch > *room {
            return Err(ExportError::Unsupported("AV1 ladder dimensions or encoder budget exceeded".into()));
        }
        let permit = if credits::enabled() {
            let request = [(Stage::Encode, work as usize), (Stage::Convert, scratch as usize)];
            Some(credits::try_acquire_set(&request).ok_or_else(|| ExportError::Unsupported("AV1 ladder credits unavailable".into()))?)
        } else {
            None
        };
        let codes = output_codes(&job.project.settings, output.channels);
        let encoder = Av1::new(w, h, rate, output, codes)?;
        let video = video_track("V_AV1", Some(&encoder.av1c()), rate, w, h, false, codes);
        *room -= work + scratch;
        let scale = if from_leader {
            None
        } else if let Some(slot) = shared {
            Some(slot)
        } else {
            let slot = scales.len();
            scales.push(Scale { size: (w, h), quality, pixels: Arc::default() });
            Some(slot)
        };
        Ok(Self {
            first,
            track: video,
            encoder,
            scale,
            packet_room: (4 * padded) as usize,
            pending: None,
            group: vec![],
            mux: vec![],
            _working_set: permit,
        })
    }

    fn encode(&mut self, scales: &[Scale], pixels: LadderInput<'_>, index: u64, key: bool, limit: usize) -> Option<Packet> {
        let input = match self.scale {
            Some(slot) => scales.get(slot)?.pixels.input()?,
            None => pixels,
        };
        let packet = self.encoder.encode_rendition(input, index)?;
        if packet.key != key || packet.cto != 0 || packet.data.is_empty() || packet.data.capacity() > limit {
            return None;
        }
        Some(packet)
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
    fn prepare(job: &Cx, rungs: &mut [Rung], until: Tick, last: bool, mix: &mut OpusMix) -> Option<Self> {
        let independent = |r: &Rung| !r.share_opus && r.writer.audio.enabled();
        let count = rungs.chunk_by(Rung::same_sound).filter(|run| run.first().is_some_and(independent)).count();
        if count < 2 || stopped(job) {
            return None;
        }
        let width = count.min(rayon::current_num_threads()).min(job.cpu_cap().unwrap_or(usize::MAX));
        if width < 2 {
            return None;
        }
        // At most one second per track, including PCM, packet storage and
        // scratch headroom. No new thread pool and no queued file writes.
        let grant = crate::resources::try_acquire(width, count << 20, 0)?;
        let mux = if credits::enabled() { Some(credits::try_acquire(Stage::Mux, count << 18)?) } else { None };
        let first = rungs.iter().find(|r| independent(r))?;
        job.timed(Phase::Audio, || first.writer.audio.seed_mix(job, until, last, mix));
        if !mix.fits_parallel_group() || stopped(job) {
            return None;
        }
        let mix = &*mix;
        // Keep one result slot per audio run, including the leader's
        // soundtrack and silent runs, so drain can use the same indices.
        let tracks: Vec<_> = rungs
            .chunk_by_mut(Rung::same_sound)
            .filter_map(|run| run.first_mut())
            .map(|r| independent(r).then_some(&mut r.writer.audio))
            .collect();
        let packets = job.timed(Phase::Audio, || {
            tracks
                .into_par_iter()
                // Reserving a width does not constrain Rayon's shared pool.
                // Complete one indexed block before starting the next.
                .by_uniform_blocks(width)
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
    drained: u64,
    reused_audio_groups: u64,
    scales: Vec<Scale>,
    poses: poses::Poses,
    draws: u64,
    packs: u64,
    parallel_pictures: u64,
    superres: bool,
    reconstruct_leader: bool,
    reconstructions: u64,
    workers: Option<crate::resources::Grant>,
    videos: Vec<Video>,
    active: Vec<Rung>,
    ready: Vec<StagedWebm>,
    remaining: usize,
    pool: Option<&'static credits::Pool>,
}

impl Ladder<'_> {
    fn truncate(&mut self, keep: usize) {
        let videos = self.videos.partition_point(|v| v.first < keep);
        let slots = self.videos[..videos].iter().filter_map(|v| v.scale).max().map_or(0, |i| i + 1);
        if slots < self.scales.len() {
            self.poses.clear();
        }
        self.scales.truncate(slots);
        self.videos.truncate(videos);
        self.active.truncate(keep);
    }

    fn keep_videos(&mut self, count: usize) {
        if let Some(failed) = self.videos.get(count) {
            // Later files may depend on an earlier, still valid encoder.
            // They must nevertheless retry after the first failed file.
            self.truncate(failed.first);
        }
    }

    fn resize(&mut self, job: &Cx, comp: &Comp, image: Image, input: Input, size: (u32, u32)) -> Image {
        for scale in &mut self.scales {
            if stopped(job) {
                continue;
            }
            let (w, h) = scale.size;
            let mut scaled = scale.quality.map(|quality| resize_output(&image, w, h, quality));
            if self.superres
                && scale.quality == Some(ResizeQuality::High)
                && reconstruct::enlargement((image.width, image.height), scale.size)
                && let Some(output) = &mut scaled
            {
                reconstruct::refine(&image, output);
                self.reconstructions += 1;
            }
            let pixels = input.pack(job, comp, scaled.as_ref().unwrap_or(&image), job.output.channels, w, h);
            // A cached scale is immutable. Reuse its widened scratch only
            // once the last returning-pose reservation has released it.
            if let Some(slot) = Arc::get_mut(&mut scale.pixels) {
                slot.set(pixels, scale.size);
            } else {
                let mut slot = Scaled::default();
                slot.set(pixels, scale.size);
                scale.pixels = Arc::new(slot);
            }
            self.packs += u64::from(scaled.is_some());
        }
        if self.reconstruct_leader {
            let mut output = resize_output(&image, size.0, size.1, ResizeQuality::High);
            reconstruct::refine(&image, &mut output);
            self.reconstructions += 1;
            output
        } else {
            job.resize_cropped(image, size.0, size.1)
        }
    }

    fn open_rung(&mut self, job: &Cx, leader: &[u8], index: usize, room: &mut u64) -> Result<Rung> {
        let (output, path) = self.targets[index];
        // Admission permitted different rates and resizes. Recompare the
        // active video settings before borrowing any track or packets.
        if same_picture(job.output, output) {
            return Rung::open(job, output, path, self.rate, self.total, leader, None);
        }
        let slot = match self.videos.iter().position(|v| same_picture(self.targets[v.first].0, output)) {
            Some(slot) => slot,
            None => {
                let slot = self.videos.len();
                self.videos.push(Video::open(job, output, index, self.rate, room, &mut self.scales)?);
                slot
            }
        };
        Rung::open(job, output, path, self.rate, self.total, &self.videos[slot].track, Some(slot))
    }
}

impl Renditions for Ladder<'_> {
    fn open(&mut self, job: &Cx, video_track: &[u8], live: bool) {
        let mut room = job.free_memory().map_or(320 << 20, |bytes| (bytes / 4).min(320 << 20));
        for index in 0..self.targets.len() {
            if stopped(job) {
                break;
            }
            let output = self.targets[index].0;
            if !live && !same_picture(job.output, output) {
                log::info!("AV1 ladder stopped at a different video recipe during leader replay");
                break;
            }
            if !same_resize(job.output, output) && !job.ladder_resize_compatible(output) {
                log::info!("AV1 ladder kept the device conversion for a different resize");
                break;
            }
            match self.open_rung(job, video_track, index, &mut room) {
                Ok(rung) => self.active.push(rung),
                Err(error) => {
                    self.truncate(index);
                    log::info!("AV1 ladder stopped admitting outputs: {error}");
                    break;
                }
            }
        }
        self.poses.limit(room);
    }

    fn needs_image(&self) -> bool {
        self.reconstruct_leader || !self.scales.is_empty()
    }

    fn prepare(&mut self, job: &Cx, comp: &Comp, first: u64, input: Input, size: (u32, u32)) -> Result<Arc<Pixels>> {
        let pose = self.poses.representative(job, first, self.total);
        if let Some(owner) = pose
            && let Some(leader) = self.poses.restore(job, owner, first, &mut self.scales)
        {
            return Ok(leader);
        }
        let image = job.ladder_source(comp, first).ok_or_else(|| crate::io("missing ladder source frame"))?;
        self.draws += 1;
        let leader = job.timed(Phase::Render, || {
            let leader = self.resize(job, comp, image, input, size);
            Arc::new(input.pack(job, comp, &leader, job.output.channels, size.0, size.1))
        });
        if let Some(owner) = pose
            && job.sound()
            && !stopped(job)
        {
            self.poses.save(job, owner, first, &leader, &self.scales);
        }
        Ok(leader)
    }

    fn picture(&mut self, job: &Cx, index: u64, encoder: &Av1, pixels: &Pixels, packets: &[Packet]) {
        if self.videos.is_empty() {
            return;
        }
        let [leader] = packets else {
            self.truncate(0);
            return;
        };
        if index != self.seen || index >= self.total || leader.cto != 0 || leader.data.is_empty() || (index == 0 && !leader.key) || !job.sound() {
            self.truncate(0);
            return;
        }
        self.seen += 1;
        // Reserve the workers once per mux group. Encoder and conversion
        // storage already have their own permits. Refusal keeps the serial path.
        if self.videos.len() > 1 && self.videos.first().is_some_and(|r| r.group.is_empty()) {
            let width = self.videos.len().min(rayon::current_num_threads()).min(job.cpu_cap().unwrap_or(usize::MAX));
            if width > 1 {
                self.workers = crate::resources::try_acquire(width, 0, 0);
            }
        }
        let width = self.workers.as_ref().map_or(1, |g| g.reserved().workers);
        let pixels = encoder.ladder_input(pixels, index);
        let scales = &self.scales;
        let mut keep = 0;
        let mut parallel = false;
        'batches: for batch in self.videos.chunks_mut(width) {
            // The codec's output size is unknown until its history advances.
            // Split unused group space before dispatch. Near the limit, give
            // each rung the whole remainder in turn to avoid needless refusals.
            let limit = self.remaining / batch.len();
            let concurrent = batch.len() > 1 && batch.iter().all(|r| r.packet_room <= limit);
            if concurrent {
                parallel = true;
                job.timed(Phase::Encode, || {
                    batch.par_iter_mut().for_each(|r| {
                        if !stopped(job) {
                            r.pending = r.encode(scales, pixels, index, leader.key, limit);
                        }
                    });
                });
            }
            // Only the owner transfers packets into mux storage, in queue
            // order. A failure drops the advanced suffix with its histories.
            for video in batch {
                if stopped(job) {
                    break 'batches;
                }
                let packet = if concurrent {
                    video.pending.take()
                } else {
                    job.timed(Phase::Encode, || video.encode(scales, pixels, index, leader.key, self.remaining))
                };
                let Some(packet) = packet else { break 'batches };
                let bytes = packet.data.capacity();
                if let Some(pool) = self.pool {
                    let ceiling = effectcraft_render::memory::Accountant::global().budget();
                    let acquire = || pool.acquire(&[(Stage::Mux, bytes)], ceiling);
                    // Drop optional retention before abandoning an advanced
                    // encoder. Retry once without waiting for other owners.
                    let permit = acquire().or_else(|| if self.poses.yield_to_mux() { acquire() } else { None });
                    let Some(permit) = permit else { break 'batches };
                    video.mux.push(permit);
                }
                self.remaining -= bytes;
                video.group.push(Block { ms: frame_ms(self.rate, index), track: 1, key: packet.key, data: packet.data, discard_ns: 0 });
                keep += 1;
            }
        }
        self.parallel_pictures += u64::from(parallel);
        self.keep_videos(keep);
    }

    fn drain(&mut self, job: &Cx, until: Tick, end: u64, leader: &[Block], mix: &mut OpusMix) {
        self.workers = None;
        if self.active.is_empty() {
            return;
        }
        // Observe the ordered stream after every producer, including replay.
        // A refused rate can leave only leader copies partway through a group.
        if end > self.total || (!self.videos.is_empty() && self.seen != end) || !job.sound() || !complete_group(self.rate, self.drained, end, leader) {
            self.truncate(0);
            return;
        }
        self.drained = end;
        let last = end == self.total;
        let mut prepared = EncodedAudio::prepare(job, &mut self.active, until, last, mix);
        let mut keep = 0;
        'runs: for (index, run) in self.active.chunk_by_mut(Rung::same_sound).enumerate() {
            if stopped(job) {
                break;
            }
            let Some(first) = run.first_mut() else { break };
            let sound = if first.share_opus {
                None
            } else {
                let encoded = prepared.as_mut().and_then(|batch| batch.packets.get_mut(index)).and_then(Option::take);
                match encoded.unwrap_or_else(|| first.writer.audio_group(job, until, last, mix)) {
                    Ok(sound) => Some(sound),
                    Err(error) => {
                        log::info!("AV1 ladder audio refused: {error}");
                        break;
                    }
                }
            };
            for (copy, rung) in run.iter_mut().enumerate() {
                let video = match rung.video {
                    Some(slot) => &self.videos[slot].group[..],
                    None => leader,
                };
                if stopped(job) || !video.iter().any(|b| b.track == 1) {
                    break 'runs;
                }
                let result = job.timed(Phase::Write, || match &sound {
                    Some(track) => rung.writer.write_group(video, track),
                    None => rung.writer.write_group(video, leader.iter().filter(|b| b.track == 2)),
                });
                if let Err(error) = result {
                    log::info!("AV1 ladder group refused: {error}");
                    break 'runs;
                }
                if copy > 0 && sound.as_ref().is_some_and(|packets| !packets.is_empty()) {
                    self.reused_audio_groups += 1;
                }
                keep += 1;
            }
        }
        self.truncate(keep);
        // Keep each borrowed payload and its permit through the last writer.
        for video in &mut self.videos {
            video.group.clear();
            video.mux.clear();
        }
        self.remaining = MAX_GROUP_BYTES;
        if last && job.sound() {
            self.poses.clear();
            self.scales.clear();
            if let Some(failed) = self.videos.iter_mut().position(|v| stopped(job) || !v.encoder.flush().is_ok_and(|tail| tail.is_empty())) {
                self.keep_videos(failed);
            }
            for (index, rung) in self.active.drain(..).enumerate() {
                if stopped(job) {
                    break;
                }
                let shared = rung.video.is_none_or(|slot| self.videos[slot].first != index);
                let kind = if shared { "shared" } else { "independent" };
                let label = match job.output.codec.rate_control {
                    RateControlMode::Quality => format!("AV1 ladder, {kind} constant quality"),
                    RateControlMode::Bitrate => format!("AV1 ladder, {kind} {} kbps target", self.targets[index].0.bitrate_kbps),
                };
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

// The native queue supplies a shared renderer choice. Let the exact
// generated-picture proof decide eligibility there, while preserving the
// standalone API's opt-in and the per-feature and global opt-outs.
fn retain_poses(job: &Job<'_>) -> bool {
    let holds = crate::switch::Exact::Holds;
    if job.options.renderer.is_some() { holds.allowed() } else { holds.on() }
}

/// Render an AV1 WebM and a prefix of WebM renditions with independent audio.
/// Live bitrate jobs may also vary resize and bitrate. Quality and retained
/// jobs require identical video. Publish in order, then export any suffix normally.
pub async fn export_av1_ladder(
    job: &Job<'_>,
    followers: &[(&OutputModule, &str)],
    progress: &mut dyn FnMut(&Progress) -> bool,
) -> Result<(Report, Vec<StagedWebm>)> {
    run(job, followers, progress, credits::enabled().then_some(&credits::SHARED), false, retain_poses(job)).await
}

/// Like [`export_av1_ladder`], with one pre-encode back-projection pass for
/// High RGB enlargements up to 2× per axis. Pass an empty follower slice for
/// a standalone reference or a declined suffix. AV1 still codes the full size.
pub async fn export_av1_superres_ladder(
    job: &Job<'_>,
    followers: &[(&OutputModule, &str)],
    progress: &mut dyn FnMut(&Progress) -> bool,
) -> Result<(Report, Vec<StagedWebm>)> {
    run(job, followers, progress, credits::enabled().then_some(&credits::SHARED), true, retain_poses(job)).await
}

async fn run(
    job: &Job<'_>,
    followers: &[(&OutputModule, &str)],
    progress: &mut dyn FnMut(&Progress) -> bool,
    pool: Option<&'static credits::Pool>,
    superres: bool,
    holds: bool,
) -> Result<(Report, Vec<StagedWebm>)> {
    let comp = job.project.comp(job.comp).ok_or(ExportError::NoComp)?;
    let total = job.settings.frame_count(comp);
    // A native queue shares the renderer decision across output modules.
    // Keep the packet-only contract for isolated calls with disk history.
    let copies_only = job.options.kept.is_some() && job.options.renderer.is_none();
    let targets = if effectcraft_render::passes::is_deferred(job.accel) || (job.options.storage.is_some() && job.settings.storage_overflow) {
        Vec::new()
    } else {
        file_targets(job, followers, total, |leader, other| compatible(leader, other, copies_only))
    };
    // Use identical reconstruction for a leader, a follower and its solo
    // retry. Never look up ordinary encoded history for reconstructed frames.
    let superres = superres
        && rated(job.output)
        && job.output.channels == Channels::Rgb
        && job.options.strict_footage
        && job.options.kept.is_none()
        && job.options.hardware.is_none()
        && !job.options.staged_timeline
        && job.options.log == crate::RenderLog::ErrorsOnly
        && job.sink.is_none()
        && job.accel.is_none();
    let reconstruct_leader = if superres && job.output.resize.enabled && job.output.resize.quality == ResizeQuality::High {
        let mut source = job.output.clone();
        source.resize.enabled = false;
        reconstruct::enlargement(source.output_size(comp, job.settings), job.output.output_size(comp, job.settings))
    } else {
        false
    };
    if targets.is_empty() && !reconstruct_leader {
        return crate::export_continuous_async(job, progress).await.map(|report| (report, vec![]));
    }
    let mut ladder = Ladder {
        targets,
        rate: job.settings.rate(comp),
        total,
        seen: 0,
        drained: 0,
        reused_audio_groups: 0,
        scales: vec![],
        poses: poses::Poses::new(holds, job.options.cache_budget),
        draws: 0,
        packs: 0,
        parallel_pictures: 0,
        superres,
        reconstruct_leader,
        reconstructions: 0,
        workers: None,
        videos: vec![],
        active: vec![],
        ready: vec![],
        remaining: MAX_GROUP_BYTES,
        pool,
    };
    let outputs = Fanout { ladder: Some(&mut ladder), ..Default::default() };
    let mut report = crate::export_with_setup(job, progress, crate::kept::RateReuse::Whole, false, outputs, |_| {}, |_| {}).await?;
    let shared = ladder.ready.len().saturating_sub(ladder.videos.iter().take_while(|v| v.first < ladder.ready.len()).count());
    if shared > 0 {
        report.timing.encoder.push_str(&format!(", {shared} WebM outputs reused AV1 packets"));
    }
    if ladder.reused_audio_groups > 0 {
        report.timing.encoder.push_str(&format!(", {} follower Opus groups reused", ladder.reused_audio_groups));
    }
    if ladder.draws > 0 {
        report.timing.encoder.push_str(&format!(", {} ladder source draws, {} certified ladder returns", ladder.draws, ladder.poses.hits));
    }
    if ladder.reconstructions > 0 {
        report.timing.encoder.push_str(&format!(", {} pre-encode back-projections", ladder.reconstructions));
    }
    report.timing.encoder.push_str(&format!(
        ", staged {} of {} AV1 ladder outputs, {} pictures dispatched in parallel, {} scaled pictures packed",
        ladder.ready.len(),
        ladder.targets.len(),
        ladder.parallel_pictures,
        ladder.packs
    ));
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
    fn borrowed_group_requires_one_video_per_tick_even_with_interleaved_opus() {
        let rate = FrameRate::FPS_29_97;
        let block = |k, track| Block { ms: frame_ms(rate, k), track, key: k == 0, data: vec![1], discard_ns: 0 };
        let mut group = [block(0, 1), block(0, 2), block(1, 1), block(2, 1)];
        assert!(complete_group(rate, 0, 3, &group));
        assert!(complete_group(rate, 1, 3, &group[1..]));
        assert!(!complete_group(rate, 0, 3, &group[..3]));
        assert!(!complete_group(rate, 0, 2, &group));
        group[0].key = false;
        assert!(!complete_group(rate, 0, 3, &group));
        group[2].ms = group[3].ms;
        assert!(!complete_group(rate, 1, 3, &group[1..]));
        group[3].data.clear();
        assert!(!complete_group(rate, 2, 3, &group[3..]));
    }

    #[test]
    fn returning_poses_reuse_both_filters_but_preserve_the_pulse_and_every_rate_history() {
        use effectcraft_project::render_queue::{CodecProfile, Resize};
        use effectcraft_project::{Keyframe, LayerSource, Value, build};

        let rate = FrameRate::FPS_30;
        let mut project = Project::default();
        let mut comp = Comp::new(48, 32, rate, rate.tick_of(64));
        let mut layer = build::layer(&mut project, &comp, "Pulse", LayerSource::Shape, (48, 32), None);
        let ids = &mut build::Ids(&mut project.next_id);
        let contents = layer.props.sub_mut("contents").unwrap();
        contents.children.push(build::shape_rect(ids, [19.0, 11.0], [0.0; 2], 0.0).into());
        contents.children.push(build::shape_fill(ids, [1.0, 0.2, 0.0, 1.0]).into());
        // A third pose appears exactly when the first proof window ends.
        layer.props.prop_mut("transform/opacity").unwrap().keys = (0..64)
            .map(|k| {
                let opacity = match k {
                    56 => 50.0,
                    n if n % 2 == 0 => 100.0,
                    _ => 10.0,
                };
                Keyframe::new(rate.tick_of(k), Value::Scalar(opacity))
            })
            .collect();
        comp.layers.push(layer);
        let id = project.add_item("Return", Default::default(), None, ItemKind::Comp(comp.into()));
        let mut master = OutputModule {
            webm_codec: WebmVideoCodec::Av1,
            audio: AudioOutput::Off,
            keyframe_interval: 7,
            bitrate_kbps: 500,
            ..OutputModule::for_format(OutputFormat::WebM)
        };
        master.codec.profile = CodecProfile::Main10;
        let high = Resize { enabled: true, width: 23, height: 15, lock_aspect: false, quality: ResizeQuality::High };
        let low = Resize { quality: ResizeQuality::Low, ..high };
        let outputs = [(50, high), (90, low), (140, high)].map(|(bitrate_kbps, resize)| OutputModule { bitrate_kbps, resize, ..master.clone() });
        let export = |holds: Option<bool>, budget| {
            let dir = tempfile::tempdir().unwrap();
            let renderer = std::sync::Mutex::new(None);
            let paths = ["master", "high", "low", "shared"].map(|name| dir.path().join(format!("{name}.webm")));
            let job = Job {
                project: &project,
                comp: id,
                settings: &RenderSettings::default(),
                output: &master,
                path: paths[0].to_str().unwrap(),
                footage: &effectcraft_render::NoFootage,
                expr: None,
                accel: None,
                sink: None,
                nested_switches: true,
                options: crate::JobOptions {
                    strict_footage: true,
                    cache_budget: Some(budget),
                    renderer: holds.is_none().then_some(&renderer),
                    ..Default::default()
                },
            };
            let targets: Vec<_> = outputs.iter().zip(&paths[1..]).map(|(o, path)| (o, path.to_str().unwrap())).collect();
            let (report, stages) = match holds {
                Some(enabled) => block_on(run(&job, &targets, &mut |_| true, None, false, enabled)),
                None => block_on(export_av1_ladder(&job, &targets, &mut |_| true)),
            }
            .unwrap();
            assert_eq!(stages.len(), outputs.len());
            for stage in stages {
                stage.publish(None).unwrap();
            }
            let count = |suffix| report.timing.encoder.split(", ").find_map(|s| s.strip_suffix(suffix)?.parse::<u64>().ok()).unwrap();
            let draws = count(" ladder source draws");
            let packs = count(" scaled pictures packed");
            let hits = count(" certified ladder returns");
            (paths.map(|path| fs::read(path).unwrap()), draws, packs, hits)
        };

        let (reference, full, packed, _) = export(Some(false), 1 << 20);
        let (cached, draws, packs, hits) = export(Some(true), 1 << 20);
        assert!(cached == reference);
        assert_eq!(draws, 3, "two returning poses and one distinct pulse");
        assert!(draws * 10 < full && packs * 10 < packed);
        assert_eq!(draws + hits, full);
        assert_eq!(packs, 2 * draws);
        let (queued, queued_draws, queued_packs, queued_hits) = export(None, 1 << 20);
        assert!(queued == reference);
        let expected = if crate::switch::Exact::Holds.allowed() { (draws, packs, hits) } else { (full, packed, 0) };
        assert_eq!((queued_draws, queued_packs, queued_hits), expected);
        // Even a single complete set cannot fit. Ordinary rendering must
        // still finish every output, including the second user of High.
        let (refused, draws, packs, hits) = export(Some(true), 1);
        assert!(refused == reference);
        assert_eq!((draws, packs, hits), (full, packed, 0));
    }

    #[test]
    fn zero_spare_mux_bytes_keep_the_leader_copies_before_a_failed_new_rate() {
        static POOL: credits::Pool = credits::Pool::new(1);
        let held = POOL.acquire(&[(Stage::Mux, 1)], 1).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let rate = FrameRate::FPS_30;
        let mut project = Project::default();
        let comp = Comp::new(33, 25, rate, rate.tick_of(9));
        let id = project.add_item("Copies", Default::default(), None, ItemKind::Comp(comp.into()));
        let output = OutputModule {
            webm_codec: WebmVideoCodec::Av1,
            audio: AudioOutput::Off,
            keyframe_interval: 3,
            bitrate_kbps: 500,
            ..OutputModule::for_format(OutputFormat::WebM)
        };
        let other = OutputModule { bitrate_kbps: 100, ..output.clone() };
        let master = dir.path().join("master.webm");
        let paths: Vec<_> = (0..13).map(|i| dir.path().join(format!("copy-{i}.webm"))).collect();
        let targets: Vec<_> = paths.iter().enumerate().map(|(i, p)| (if i == 11 { &other } else { &output }, p.to_str().unwrap())).collect();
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
        let workers = rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap();
        workers.install(|| {
            let (_, stages) = block_on(run(&job, &targets, &mut |_| true, Some(&POOL), false, false)).unwrap();
            assert!(POOL.receipt().denied > 0);
            assert_eq!(stages.len(), 11);
            let reference = fs::read(&master).unwrap();
            for (stage, path) in stages.into_iter().zip(&paths) {
                stage.publish(None).unwrap();
                assert!(fs::read(path).unwrap() == reference);
            }
        });
        drop(held);
        assert_eq!(POOL.receipt().live, 0);
        assert!(!paths[11].exists() && !paths[12].exists());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 12);
    }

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
        let (_, stages) = block_on(run(&job, &targets, &mut pressure, Some(&POOL), false, false)).unwrap();
        assert!(held.is_some() && POOL.receipt().denied > 0);
        assert!(stages.is_empty() && !first.exists());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        drop(held);
        assert_eq!(POOL.receipt().live, 0);
        crate::export(&Job { path: reference.to_str().unwrap(), ..job }, &mut |_| true).unwrap();
        assert!(fs::read(master).unwrap() == fs::read(reference).unwrap());
    }
}
