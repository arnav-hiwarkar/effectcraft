//! Adjacent deliveries can share video packets or an audio-only mix.
//! The exporter owns private stages and publishes them in queue order.

use std::collections::{HashSet, VecDeque};
use std::path::Path;
use std::sync::Arc;

use effectcraft_project::render_queue::{Channels, OutputFormat, OutputModule, RateControlMode, RenderLog, ResizeQuality, WebmVideoCodec};
use effectcraft_project::{FootageKind, GroupKind, ItemId, ItemKind, LayerSource, Node, Project};
use effectcraft_render::disk_cache::{DiskCache, disk_reserve};

use super::{CANCELLED, ExportJob, ExportResult, PlannedOutput, Publication, Work};

// The continuous exporter admits a quarter of the cache, up to 64 MiB of
// packet payload per export. Bound the plan to 65,536 packets as well.
const CACHE_BYTES: u64 = 256 << 20;

pub(super) fn enabled(work: &Work) -> bool {
    std::env::var("EFFECTCRAFT_FANOUT").is_ok_and(|v| v == "1")
        && work.strict_footage
        && work.disk_cache.is_none()
        && work.accel.is_none()
        && work.storage.is_none()
        && work.project.render_prefs.overflow_folders.is_empty()
        && work.items.iter().any(|outputs| outputs.len() > 1)
}

/// A separate opt-in from disk history. MP4 companions use exactly the
/// samples accepted by the leader, including validated cached samples.
/// WebM decides whether images will be available after looking up the
/// leader's complete bitrate history. The queue shares its renderer choice.
pub(super) struct Stages {
    packets: bool,
    mirrors: bool,
    ladder: bool,
    pcm: bool,
    pending: VecDeque<Publication>,
}

impl Stages {
    pub(super) fn new() -> Self {
        Self {
            mirrors: std::env::var_os("EFFECTCRAFT_MP4_FANOUT").is_some_and(|v| v == "1"),
            packets: std::env::var("EFFECTCRAFT_AV1_FANOUT").is_ok_and(|v| v == "1"),
            ladder: std::env::var("EFFECTCRAFT_AV1_LADDER").is_ok_and(|v| v == "1"),
            pcm: std::env::var("EFFECTCRAFT_PCM_FANOUT").is_ok_and(|v| v == "1"),
            pending: VecDeque::new(),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    pub(super) fn run(
        &mut self,
        work: &Work,
        job: &ExportJob,
        remaining: &[PlannedOutput],
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Option<Result<ExportResult, String>> {
        if let Some(publish) = self.pending.pop_front() {
            let total = job.item.settings.frame_count(job.project.comp(job.item.comp)?);
            if !progress(0, total) || !progress(total, total) {
                return Some(Err(CANCELLED.into()));
            }
            let result = publish(job);
            if let Ok(output) = &result {
                log::info!("queue fanout published staged {} output ({} frames)", job.item.output.format.label(), output.frames);
            }
            return Some(result);
        }
        let enabled = match job.item.output.format {
            OutputFormat::Av1 => self.packets,
            OutputFormat::H264 | OutputFormat::Hevc => self.mirrors,
            OutputFormat::Wav | OutputFormat::Aiff => self.pcm,
            OutputFormat::WebM => self.ladder && job.item.output.webm_codec == WebmVideoCodec::Av1,
            _ => false,
        };
        // The WebM exporter can prove a generated queue has no media to
        // omit. Keep the caller's missing-footage policy unchanged.
        if !enabled || (!job.strict_footage && job.item.output.format != OutputFormat::WebM) {
            return None;
        }
        // A mixed batch must meet the stricter WebM delivery constraints
        // even if its first follower happens to be another MP4.
        let mixed =
            job.item.output.format == OutputFormat::Av1 && job.accel.is_none() && job.storage.is_none() && job.project.render_prefs.overflow_folders.is_empty();
        let followers = if mixed { prefix(remaining, true) } else { companions(remaining) };
        let followers = if job.item.output.format == OutputFormat::Av1 {
            let end = followers.iter().position(|slot| needs_reconstruction(job.project, slot)).unwrap_or(followers.len());
            &followers[..end]
        } else {
            followers
        };
        let next = followers.first()?;
        if matches!(next.item.output.format, OutputFormat::Av1 | OutputFormat::H264 | OutputFormat::Hevc) || job.item.output.format == OutputFormat::WebM {
            // Only the leader renders. Never block on deferred GPU readback
            // or bypass quota-based routing for an independent destination.
            if effectcraft_render::passes::is_deferred(job.accel) || (job.storage.is_some() && job.item.settings.storage_overflow) {
                return None;
            }
        } else if job.accel.is_some() || job.storage.is_some() || !job.project.render_prefs.overflow_folders.is_empty() {
            return None;
        }
        let result = work.exporter.export_fanout(job, followers, progress)?;
        Some(result.map(|(leader, stages)| {
            self.pending = stages.into();
            leader
        }))
    }
}

fn needs_reconstruction(project: &Project, planned: &PlannedOutput) -> bool {
    let item = &planned.item;
    let output = &item.output;
    if output.format != OutputFormat::WebM
        || output.webm_codec != WebmVideoCodec::Av1
        || output.codec.rate_control != RateControlMode::Bitrate
        || output.channels != Channels::Rgb
        || !output.resize.enabled
        || output.resize.quality != ResizeQuality::High
        || !super::superres_ladder()
    {
        return false;
    }
    let Some(comp) = project.comp(item.comp) else { return true };
    let mut source = output.clone();
    source.resize.enabled = false;
    let (sw, sh) = source.output_size(comp, &item.settings);
    let (w, h) = output.output_size(comp, &item.settings);
    w > sw || h > sh
}

fn compatible_format(leader: &OutputModule, next: &OutputModule) -> bool {
    if matches!(leader.format, OutputFormat::H264 | OutputFormat::Hevc) {
        // Avoid invoking fanout for a different rate, soundtrack or codec.
        let projected = OutputModule { name: next.name.clone(), output: next.output.clone(), ..leader.clone() };
        projected == *next
    } else if leader.format.is_audio_only() {
        next.format.is_audio_only() && leader.audio_sample_rate == next.audio_sample_rate
    } else {
        next.format == OutputFormat::WebM && next.webm_codec == WebmVideoCodec::Av1
    }
}

// Segment 1 alone is insufficient: the next entry can be its continuation.
fn companions(outputs: &[PlannedOutput]) -> &[PlannedOutput] {
    prefix(outputs, false)
}

fn prefix(outputs: &[PlannedOutput], mixed: bool) -> &[PlannedOutput] {
    let Some((first, rest)) = outputs.split_first() else { return &[] };
    let item = &first.item;
    if first.segment != 1 || item.settings.skip_existing || item.log != RenderLog::ErrorsOnly {
        return &[];
    }
    // Restricted destinations can still use a homogeneous run of copies.
    let copies = item.output.format == OutputFormat::Av1 && rest.first().is_some_and(|next| next.item.output.format == OutputFormat::Av1);
    let mut count = 0;
    for (index, next) in rest.iter().take(15).enumerate() {
        if first.module.checked_add(index + 1) != Some(next.module)
            || next.segment != 1
            || rest.get(index + 1).is_some_and(|after| after.module == next.module)
            || next.item.id != item.id
            || next.item.comp != item.comp
            || next.item.settings != item.settings
            || next.item.log != RenderLog::ErrorsOnly
            || !(match next.item.output.format {
                OutputFormat::Av1 => copies || (mixed && item.output.format == OutputFormat::Av1),
                _ => (mixed || !copies) && compatible_format(&item.output, &next.item.output),
            })
        {
            break;
        }
        count += 1;
    }
    &rest[..count]
}

// A file can change without changing length or mtime. Walk all reachable
// layers, including hidden mattes and nested comps, without evaluating them.
// With no expressions, media overrides or arbitrary effects, unrelated
// project items cannot contribute. Sound files may only reach the mixer.
fn generated_video(project: &Project, root: ItemId) -> bool {
    let mut seen = HashSet::from([root]);
    let mut pending = vec![root];
    while let Some(id) = pending.pop() {
        let Some(source) = project.item(id) else { return false };
        let ItemKind::Comp(comp) = &source.kind else { return false };
        if source.id != id || source.proxy.is_some() || comp.essential.is_some() {
            return false;
        }
        let mattes: HashSet<_> = comp.layers.iter().filter_map(|l| l.track_matte.as_ref().map(|m| m.layer)).collect();
        for layer in &comp.layers {
            if layer.props.any_prop(&mut |p| p.has_expression()) {
                return false;
            }
            for node in layer.effects().into_iter().flat_map(|fx| &fx.children) {
                let Node::Group(group) = node else { return false };
                let GroupKind::Effect { effect } = &group.kind else { return false };
                // In particular, a spectrum or waveform can make sound visible.
                let builtin_audio =
                    effectcraft_project::is_audio_effect(effect) && effectcraft_effects::registry().iter().any(|spec| spec.id == effect.as_str());
                if effect != "ec.blur.fastbox" && !builtin_audio {
                    return false;
                }
            }
            match layer.source {
                LayerSource::Comp { item } => {
                    if seen.insert(item) {
                        pending.push(item);
                    }
                }
                LayerSource::Solid { item } | LayerSource::Footage { item } => {
                    let Some(input) = project.item(item) else { return false };
                    if input.id != item || input.proxy.is_some() {
                        return false;
                    }
                    match (&layer.source, &input.kind) {
                        (LayerSource::Solid { .. }, ItemKind::Solid(_)) => {}
                        (LayerSource::Footage { .. }, ItemKind::Footage(f))
                            if f.kind == FootageKind::Audio
                                && f.has_audio
                                && !f.has_video
                                && !layer.switches.video
                                && !layer.environment
                                && !layer.environment_background
                                && !mattes.contains(&layer.id) => {}
                        _ => return false,
                    }
                }
                LayerSource::Shape | LayerSource::Null | LayerSource::Camera | LayerSource::Light { .. } => {}
                _ => return false,
            }
        }
    }
    true
}

// Keep this projection aligned with export::kept::Stream::new. It can
// authorize a packet lookup only. Never pass it to the muxer or writer.
// Comparing the remaining module wholesale includes future video options.
fn same_video(a: &OutputModule, b: &OutputModule) -> bool {
    let video = OutputModule {
        output: b.output.clone(),
        name: b.name.clone(),
        audio: b.audio,
        audio_sample_rate: b.audio_sample_rate,
        audio_channels: b.audio_channels,
        audio_format: b.audio_format,
        opus_bitrate_kbps: b.opus_bitrate_kbps,
        opus_application: b.opus_application,
        ..a.clone()
    };
    video == *b
}

// Inspect plan data only. Never open or stat a later destination.
fn has_follower(outputs: &[PlannedOutput]) -> bool {
    let [a, b, rest @ ..] = outputs else { return false };
    if a.segment != 1
        || b.segment != 1
        || a.module.checked_add(1) != Some(b.module)
        || rest.first().is_some_and(|after| after.module == b.module)
        || a.item.id != b.item.id
        || a.item.comp != b.item.comp
        || a.item.settings != b.item.settings
        || a.item.settings.skip_existing
        || a.item.log != RenderLog::ErrorsOnly
        || b.item.log != RenderLog::ErrorsOnly
        || a.path.eq_ignore_ascii_case(&b.path)
    {
        return false;
    }
    same_video(&a.item.output, &b.item.output)
}

/// One fresh cache per contiguous run. Never carry packets across an
/// incompatible module, a segment boundary, an item boundary or a failed export.
pub(super) struct History {
    cache: Arc<DiskCache>,
    _directory: tempfile::TempDir,
    follower: bool,
    more: bool,
    frames: u64,
    size: (u32, u32),
}

impl History {
    pub(super) fn cache(&self) -> &DiskCache {
        &self.cache
    }

    fn open(project: &Project, leader: &PlannedOutput) -> Option<Self> {
        let item = &leader.item;
        let comp = project.comp(item.comp)?;
        let frames = item.settings.frame_count(comp);
        // The continuous exporter reads rated streams whole and independent
        // samples or closed groups at their own boundaries. VP9 with alpha
        // stores two packets per picture. Even all-IDR AVC is one history.
        let output = &item.output;
        let packets = match output.format {
            OutputFormat::WebM if output.webm_codec == WebmVideoCodec::Vp9 && output.channels == Channels::Rgba => 2,
            OutputFormat::H264 | OutputFormat::Hevc | OutputFormat::Av1 | OutputFormat::WebM | OutputFormat::ProRes => 1,
            _ => return None,
        };
        // A temporary packet cache would disqualify this job from the image
        // path and change its pixels when another equal rate follows it.
        if !(2..=65_536 / packets).contains(&frames) || needs_reconstruction(project, leader) || !generated_video(project, item.comp) {
            return None;
        }
        let size = output.output_size(comp, &item.settings);
        let directory = tempfile::Builder::new().prefix("effectcraft-fanout-").tempdir().ok()?;
        let (total, free) = crate::sysinfo::disk_space(directory.path())?;
        if total == 0 || free.saturating_sub(disk_reserve(total)) < CACHE_BYTES || crate::sysinfo::is_memory_backed(directory.path()) {
            return None;
        }
        let cache = DiskCache::open(directory.path(), CACHE_BYTES).ok()?;
        Some(Self { cache, _directory: directory, follower: false, more: true, frames, size })
    }
}

pub(super) fn prepare(history: &mut Option<History>, project: &Project, remaining: &[PlannedOutput]) {
    let more = has_follower(remaining);
    if history.is_none() && !more {
        return;
    }
    // Probe only the current slot, after its predecessor finished. This is
    // advisory. The exporter's normal destination guards still run on every hit.
    let Some(current) = remaining.first() else { return };
    let path = Path::new(&current.path);
    if !path.is_absolute() || !path.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
        *history = None;
    } else if let Some(active) = history {
        active.follower = true;
        active.more = more;
    } else {
        *history = History::open(project, current);
    }
}

pub(super) fn finish(history: &mut Option<History>, planned: &PlannedOutput, result: Option<&ExportResult>) {
    let Some(active) = history else { return };
    // Writes are asynchronous. Drain even on failure before removing the
    // directory, and never let a follower race its leader's pending write.
    active.cache.flush();
    let complete = result.is_some_and(|r| {
        r.path == planned.path && r.frames == active.frames && (r.width, r.height) == active.size && r.bytes > 0 && r.log.is_none() && r.overflow.is_empty()
    });
    let reused = result.and_then(|r| r.timing.as_ref()).filter(|t| t.frames == active.frames && t.gpu_fallback_frames == 0).map(|t| t.reused_frames);
    if complete
        && active.follower
        && let Some(frames) = reused
    {
        log::info!("queue fanout module {} reused {frames} of {} video frames", planned.module, active.frames);
    }
    // An unexpected miss still gets an ordinary export. Stop sharing across it.
    let expected = if active.follower { active.frames } else { 0 };
    if !complete || !active.more || reused != Some(expected) || !active.cache.has_encoded() {
        *history = None;
    }
}

#[cfg(test)]
mod tests {
    use effectcraft_color::Label;
    use effectcraft_project::build::{self, Ids};
    use effectcraft_project::render_queue::{AudioFormat, AudioOutput, OpusApplication, RenderQueueItem, RenderTiming};
    use effectcraft_project::{Comp, Footage, MatteKind, TrackMatte};
    use effectcraft_render::disk_cache::{EncodedPacket, EncodedUnit};
    use effectcraft_time::FrameRate;

    use super::*;

    fn delivery(module: usize, path: &str) -> PlannedOutput {
        let mut item = RenderQueueItem::new(1, ItemId(2));
        item.output = OutputModule::for_format(OutputFormat::WebM);
        item.output.output = path.into();
        item.output.audio = AudioOutput::Off;
        PlannedOutput { item, path: path.into(), module, segment: 1 }
    }

    #[test]
    fn a_streaming_batch_stops_before_a_split_or_retimed_companion() {
        let mut outputs = [delivery(1, "a.mp4"), delivery(2, "b.webm"), delivery(3, "c.webm")];
        outputs[0].item.output.format = OutputFormat::Av1;
        for planned in &mut outputs[1..] {
            planned.item.output.webm_codec = WebmVideoCodec::Av1;
        }
        assert_eq!(companions(&outputs).len(), 2);
        let mut tail = outputs[2].clone();
        tail.segment = 2;
        let mut split = outputs.to_vec();
        split.push(tail);
        assert_eq!(companions(&split).len(), 1);
        outputs[1].item.settings.frame_rate = Some(FrameRate::FPS_29_97);
        assert!(companions(&outputs).is_empty());
    }

    #[test]
    fn mp4_mirrors_stop_at_the_first_track_or_rate_change() {
        for format in [OutputFormat::H264, OutputFormat::Hevc] {
            let mut outputs = [delivery(1, "a.mp4"), delivery(2, "b.mp4"), delivery(3, "c.mp4")];
            for planned in &mut outputs {
                planned.item.output.format = format;
            }
            assert_eq!(companions(&outputs).len(), 2);
            outputs[2].item.output.audio_channels = 1;
            outputs[0].item.output.audio_channels = 2;
            outputs[1].item.output.audio_channels = 2;
            assert_eq!(companions(&outputs).len(), 1);
            outputs[1].item.output.bitrate_kbps += 1;
            assert!(companions(&outputs).is_empty());
        }
    }

    #[test]
    fn an_mp4_run_does_not_skip_a_webm_or_a_segment() {
        let mut outputs = [delivery(1, "a.mp4"), delivery(2, "b.mp4"), delivery(3, "c.webm"), delivery(4, "d.mp4")];
        for index in [0, 1, 3] {
            outputs[index].item.output.format = OutputFormat::Av1;
        }
        outputs[2].item.output.webm_codec = WebmVideoCodec::Av1;
        assert_eq!(companions(&outputs).len(), 1);
        assert_eq!(prefix(&outputs, true).len(), 3);
        outputs[2].module = outputs[1].module;
        outputs[2].segment = 2;
        assert!(companions(&outputs).is_empty());
        assert!(prefix(&outputs, true).is_empty());
    }

    #[test]
    fn soundtrack_changes_preserve_only_the_video_opportunity() {
        let mut pair = [delivery(1, "silent.webm"), delivery(2, "speech.webm")];
        let sound = &mut pair[1].item.output;
        sound.name = "Speech".into();
        sound.audio = AudioOutput::On;
        sound.audio_channels = 1;
        sound.audio_sample_rate = 24_000;
        sound.audio_format = AudioFormat::S24;
        sound.opus_bitrate_kbps = 48;
        sound.opus_application = OpusApplication::Voip;
        assert!(has_follower(&pair));
        let mut split = pair[1].clone();
        split.segment = 2;
        assert!(!has_follower(&[pair[0].clone(), pair[1].clone(), split]));
        pair[1].item.settings.resolution = 0.5;
        assert!(!has_follower(&pair));
        pair[1].item.settings = pair[0].item.settings.clone();
        pair[1].item.output.webm_codec = WebmVideoCodec::Av1;
        assert!(!has_follower(&pair));
    }

    #[test]
    fn an_audio_file_must_be_isolated_from_every_reachable_picture() {
        let mut project = Project::default();
        let rate = FrameRate::FPS_30;
        let mut nested = Comp::new(32, 32, rate, rate.tick_of(3));
        let audio = Footage { kind: FootageKind::Audio, has_audio: true, ..Default::default() };
        let id = project.add_item("Audio", Label::Red, None, ItemKind::Footage(audio));
        let mut sound = build::layer(&mut project, &nested, "Audio", LayerSource::Footage { item: id }, (0, 0), None);
        sound.switches.video = false;
        let matte = TrackMatte { layer: sound.id, kind: MatteKind::Alpha };
        nested.layers.push(sound);
        let shape = build::layer(&mut project, &nested, "Shape", LayerSource::Shape, (32, 32), None);
        nested.layers.push(shape);
        let child = project.add_item("Child", Label::Red, None, ItemKind::Comp(nested.into()));
        let mut comp = Comp::new(32, 32, rate, rate.tick_of(3));
        let wrapper = build::layer(&mut project, &comp, "Child", LayerSource::Comp { item: child }, (32, 32), None);
        comp.layers.push(wrapper);
        let root = project.add_item("Root", Label::Red, None, ItemKind::Comp(comp.into()));
        project.add_item("Unused", Label::Red, None, ItemKind::Footage(Footage::default()));
        assert!(generated_video(&project, root));
        project.comp_mut(child).unwrap().layers.last_mut().unwrap().track_matte = Some(matte);
        assert!(!generated_video(&project, root));
        let spec = effectcraft_effects::find("ec.generate.audiospectrum").unwrap();
        let spectrum = effectcraft_effects::instantiate(spec, &mut Ids(&mut project.next_id), spec.name, [32.0; 2]);
        let shape = project.comp_mut(child).unwrap().layers.last_mut().unwrap();
        shape.track_matte = None;
        shape.props.sub_mut("effects").unwrap().children.push(spectrum.into());
        assert!(!generated_video(&project, root));
    }

    #[test]
    fn only_a_complete_commit_can_lend_packets_to_the_next_slot() {
        let dest = tempfile::tempdir().unwrap();
        let mut outputs = [1, 2, 3].map(|i| delivery(i, dest.path().join(format!("{i}.webm")).to_str().unwrap()));
        outputs[1].item.output.audio = AudioOutput::On;
        let history = || {
            let dir = tempfile::tempdir().unwrap();
            let cache = DiskCache::open(dir.path(), CACHE_BYTES).unwrap();
            let packet = EncodedPacket { data: vec![1, 2], key: true, offset: 0, after: 1 };
            let unit = EncodedUnit { packets: vec![packet; 2] };
            assert!(cache.put_encoded(1, unit, &Default::default(), cache.drop_generation(), std::time::SystemTime::now()));
            Some(History { cache, _directory: dir, follower: false, more: true, frames: 2, size: (32, 32) })
        };
        let mut result = ExportResult {
            path: outputs[0].path.clone(),
            frames: 2,
            bytes: 4,
            width: 32,
            height: 32,
            timing: Some(RenderTiming { frames: 2, ..Default::default() }),
            ..Default::default()
        };
        let mut active = history();
        finish(&mut active, &outputs[0], Some(&result));
        prepare(&mut active, &Project::default(), &outputs[1..]);
        assert!(active.as_ref().unwrap().cache().get_encoded(1).is_some());
        finish(&mut active, &outputs[1], None);
        assert!(active.is_none());

        let mut active = history();
        result.path = outputs[2].path.clone();
        finish(&mut active, &outputs[0], Some(&result));
        assert!(active.is_none());
    }
}
