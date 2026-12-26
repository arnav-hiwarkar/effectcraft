//! Keep independent files from a proven period or a short prefix containing
//! every generated pose. Reuse never depends on a destination path.
//! Slots are filled in parallel only after the corresponding writes succeed.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use effectcraft_render::memory::MemoryHolder;
use effectcraft_render::reads::ReadFiles;

use crate::{Comp, Cx, ExportError, OutputFormat, Result, State, kept, pipeline, reuse::Reservation, sequence_path};

const MAX_BYTES: usize = 16 << 20;

pub(crate) enum Capture {
    Period,
    Poses,
}

/// Reject ordinary moving media and non-candidates before reserving the
/// capture budget. Auto may still be timing the first native batch.
pub(crate) fn candidate(cx: &Cx<'_>, comp: &Comp, total: u64) -> bool {
    use effectcraft_project::LayerSource;
    (4..=4096).contains(&total)
        && cx.options.strict_footage
        && cx.frame_times.is_none()
        && cx.sink.is_none()
        && !cx.deferred()
        && !cx.settings.skip_existing
        && !cx.options.staged_timeline
        && cx.output.output_bits() == 8
        && cx.choice().is_none_or(|choice| choice.renderer == crate::JobRenderer::Cpu)
        && matches!(
            cx.output.format,
            OutputFormat::PngSequence
                | OutputFormat::PngLibdeflateSequence
                | OutputFormat::QoiSequence
                | OutputFormat::JxlSequence
                | OutputFormat::TiffSequence
                | OutputFormat::TargaSequence
        )
        && (1..=crate::cert::MAX_LAYERS).contains(&comp.layers.len())
        && comp.layers.iter().all(|l| matches!(l.source, LayerSource::Solid { .. } | LayerSource::Shape | LayerSource::Text))
}

/// The classification numbers are local to one batch. Present the same
/// prefix alongside every window and store the absolute first appearance
/// relative to the start. A new pose even at the last frame vetoes replay.
fn poses(cx: &Cx<'_>, total: u64, start: u64, room: usize) -> Option<(u64, Vec<u8>)> {
    const PREFIX: usize = 8;
    let count = usize::try_from(total.checked_sub(start)?).ok()?;
    if !(20..=4096).contains(&count) || room < 256 << 10 || cx.settings.frame_count(cx.comp()?) != total {
        return None;
    }
    let mut map = Vec::new();
    map.try_reserve_exact(count).ok()?;
    let mut indices = [0; 64];
    for (i, frame) in indices[..PREFIX].iter_mut().enumerate() {
        *frame = start + i as u64;
    }
    let mut seed = 0;
    let mut runs = 0;
    while map.len() < count {
        let next = map.len().max(PREFIX);
        let n = (count - next).min(indices.len() - PREFIX);
        for (j, frame) in indices[PREFIX..PREFIX + n].iter_mut().enumerate() {
            *frame = start + (next + j) as u64;
        }
        let batch = crate::cert::ExactBatch::for_sequence(cx, &indices[..PREFIX + n])?;
        if batch.slots.len() != PREFIX + n {
            return None;
        }
        let skip = if map.is_empty() { 0 } else { PREFIX };
        for &slot in &batch.slots[skip..] {
            let offset = batch.draw.get(slot)?.checked_sub(start)?;
            if offset >= PREFIX as u64 {
                return None;
            }
            seed = seed.max(offset + 1);
            let position = offset as u8;
            if map.last() != Some(&position) {
                runs += 1;
            }
            map.push(position);
        }
    }
    // A static canvas is already served by the adjacent file hold.
    (seed >= 2 && runs >= seed * 10 && cx.sound()).then_some((seed, map))
}

#[derive(Default)]
struct Slot {
    representative: OnceLock<usize>,
    payload: OnceLock<Vec<u8>>,
    reads: OnceLock<ReadFiles>,
}

struct Frame<'a> {
    data: &'a [u8],
    reads: Option<&'a ReadFiles>,
}

pub(crate) struct Cycle {
    start: u64,
    slots: Vec<Slot>,
    poses: Option<Vec<u8>>,
    track_reads: bool,
    remaining: AtomicUsize,
    _reservation: Arc<dyn MemoryHolder>,
}

impl Cycle {
    pub fn new(cx: &Cx<'_>, comp: &Comp, total: u64, start: u64, capture: Capture) -> Option<Self> {
        if cfg!(target_arch = "wasm32") || !std::ptr::eq(cx.comp()?, comp) || !candidate(cx, comp, total) {
            return None;
        }
        let budget = cx.options.cache_budget;
        let bytes = budget.unwrap_or(MAX_BYTES).min(MAX_BYTES);
        if cx.free_memory().is_some_and(|free| bytes as u64 > free / 2) {
            return None;
        }
        let reservation = Reservation::admit(bytes, budget)?;
        let (frames, poses) = match capture {
            Capture::Period if cx.output.format == OutputFormat::PngSequence => (pipeline::period::image_period(cx, comp, total, bytes)?, None),
            Capture::Poses => {
                let (frames, map) = poses(cx, total, start, bytes)?;
                (frames, Some(map))
            }
            _ => return None,
        };
        let bytes = bytes.checked_sub(poses.as_ref().map_or(0, Vec::capacity))?;
        // The existing adjacent hold path covers a single picture.
        if !(2..=256).contains(&frames) || frames >= total.checked_sub(start)? {
            return None;
        }
        let mut slots = Vec::new();
        slots.try_reserve_exact(frames as usize).ok()?;
        let slots_bytes = slots.capacity().checked_mul(size_of::<Slot>())?;
        let index_bytes = (frames as usize).checked_mul(size_of::<Frame<'_>>())?;
        let remaining = bytes.checked_sub(slots_bytes)?.checked_sub(index_bytes)?;
        slots.resize_with(frames as usize, Slot::default);
        Some(Self { start, slots, poses, track_reads: cx.kept.get().is_some(), remaining: AtomicUsize::new(remaining), _reservation: reservation })
    }

    pub fn end(&self) -> u64 {
        self.start + self.slots.len() as u64
    }

    fn index(&self, frame: u64) -> Option<usize> {
        (self.start..self.end()).contains(&frame).then(|| (frame - self.start) as usize)
    }

    /// Snapshot before `put_file` consumes the representative's log. The proof
    /// accepts only self-contained solids. A missing or nonempty record is a
    /// reason to fall back, never evidence that no files were read.
    pub fn note_reads(&self, cx: &Cx, run: &[u64]) {
        if let Some(&first) = run.first()
            && let Some(index) = self.index(first)
            && let Some(files) = cx.kept.get().and_then(|kept| kept.files(first))
            && files.is_complete()
            && files.is_empty()
            && !files.is_partial()
            && !files.is_unkeyed()
        {
            let _ = self.slots[index].reads.set(files);
        }
    }

    pub fn keep(&self, run: &[u64], data: Vec<u8>) {
        let Some(index) = run.first().and_then(|&first| self.index(first)) else { return };
        if data.is_empty() {
            return;
        }
        if self.remaining.try_update(Ordering::Relaxed, Ordering::Relaxed, |left| left.checked_sub(data.capacity())).is_err() {
            return;
        }
        if self.slots[index].payload.set(data).is_err() {
            return;
        }
        for &frame in run {
            if let Some(slot) = self.index(frame) {
                let _ = self.slots[slot].representative.set(index);
            }
        }
    }

    /// Resolve all bytes and source records before writing the first repeat.
    fn complete(&self) -> Option<Vec<Frame<'_>>> {
        let mut files = Vec::new();
        files.try_reserve_exact(self.slots.len()).ok()?;
        if files.capacity() > self.slots.len() {
            return None;
        }
        for slot in &self.slots {
            let first = *slot.representative.get()?;
            let source = self.slots.get(first)?;
            let reads = if self.track_reads { Some(source.reads.get()?) } else { None };
            files.push(Frame { data: source.payload.get()?, reads });
        }
        Some(files)
    }

    /// A cycle captured after Auto settled can begin at any phase. One
    /// complete period later its first file is again the next output.
    pub fn replay(&self, cx: &Cx, stream: Option<&kept::Stream<'_, '_>>, st: &mut State<'_>, f0: i64) -> Result<Option<u64>> {
        if !cx.sound() || self.end() != st.done {
            return Ok(None);
        }
        let Some(files) = self.complete() else { return Ok(None) };
        let mut bytes = 0;
        if let Some(map) = &self.poses {
            if map.len() as u64 != st.total - self.start || map.iter().any(|&index| index as usize >= files.len()) {
                return Ok(None);
            }
        } else {
            cx.plan_replay(st.total - self.end());
        }
        for (i, periodic) in (self.end()..st.total).zip(files.iter().cycle()) {
            let frame = match &self.poses {
                Some(map) => &files[map[(i - self.start) as usize] as usize],
                None => periodic,
            };
            if cx.options.stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
                return Err(ExportError::Cancelled);
            }
            let path = sequence_path(cx.path, f0 + i as i64);
            bytes += cx.timed(pipeline::Stage::Render, || {
                if let (Some(stream), Some(kept), Some(reads)) = (stream, cx.kept.get(), frame.reads) {
                    kept.note(i, reads.clone());
                    stream.put_file(&[i], frame.data);
                }
                cx.write_frame(&cx.place(&path, frame.data.len() as u64), frame.data)
            })?;
            if self.poses.is_some() {
                cx.sequence_repeats.fetch_add(1, Ordering::Relaxed);
            } else {
                cx.wrote_replay(1);
            }
            st.advance(1)?;
        }
        Ok(Some(bytes))
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::{Job, JobCaches, JobOptions, OutputModule, Project, RenderSettings};
    use effectcraft_project::{ItemKind, Keyframe, LayerSource, Solid, Value, build};
    use effectcraft_render::{LayerCache, NoFootage, disk_cache::DiskCache};
    use effectcraft_time::FrameRate;

    #[test]
    fn cold_queue_cycle_requires_every_read_record_and_checks_the_partial_tail() {
        let dir = tempfile::tempdir().unwrap();
        let disk = DiskCache::open(dir.path(), 1 << 20).unwrap();
        let layers = LayerCache::new(1 << 20);
        let out = tempfile::tempdir().unwrap();
        let path = out.path().join("out_[###].png").to_string_lossy().into_owned();
        let rate = FrameRate::FPS_25;
        for last in [16.0, 24.0] {
            let mut project = Project::default();
            let mut comp = Comp::new(33, 17, rate, rate.tick_of(8));
            let solid = Solid { color: [0.5, 0.2, 0.1], width: 8, height: 8, pixel_aspect: 1.0 };
            let item = project.add_item("Card", Default::default(), None, ItemKind::Solid(solid));
            let mut layer = build::layer(&mut project, &comp, "Moving", LayerSource::Solid { item }, (8, 8), None);
            layer.props.prop_mut("transform/position").unwrap().keys = [8.0, 16.0, 24.0, 8.0, 16.0, 24.0, 8.0, last]
                .into_iter()
                .enumerate()
                .map(|(i, x)| Keyframe::new(rate.tick_of(i as i64), Value::Vec3([x, 8.0, 0.0])))
                .collect();
            comp.layers.push(layer);
            let id = project.add_item("Comp", Default::default(), None, ItemKind::Comp(comp.into()));
            let job = Job {
                project: &project,
                footage: &NoFootage,
                expr: None,
                accel: None,
                comp: id,
                settings: &RenderSettings::default(),
                output: &OutputModule::for_format(OutputFormat::PngSequence),
                path: &path,
                sink: None,
                nested_switches: true,
                options: JobOptions {
                    strict_footage: true,
                    caches: Some(JobCaches { cpu: &layers, gpu: &layers }),
                    kept: Some(disk.as_ref()),
                    cache_budget: Some(1 << 20),
                    ..Default::default()
                },
            };
            let cx = Cx::new(&job);
            // The first frame went to an Auto probe. Seed B C A, then
            // deliver B C A B, including the one-frame final suffix.
            let cycle = Cycle::new(&cx, cx.comp().unwrap(), 8, 1, Capture::Period);
            if last == 24.0 {
                assert!(cycle.is_none(), "one changed tail sample must invalidate replay");
                continue;
            }
            let cycle = cycle.unwrap();
            assert_eq!(cycle.end(), 4);
            let kept = cx.kept.get().unwrap();
            let mut originals = Vec::new();
            for i in 1..cycle.end() {
                let mut files = kept.log().into_files();
                if i == 1 {
                    files.mark_incomplete();
                }
                kept.note(i, files);
                cycle.note_reads(&cx, &[i]);
                let mut png = Vec::new();
                let pixels = vec![i as u8; 33 * 17 * 4];
                crate::sequence_encode::Png::Fast.write(&mut png, &pixels, 33, 17, image::ExtendedColorType::Rgba8).unwrap();
                originals.push(png.clone());
                cycle.keep(&[i], png);
            }
            assert!(cycle.complete().is_none(), "an empty incomplete log is insufficient");
            kept.note(1, kept.log().into_files());
            cycle.note_reads(&cx, &[1]);
            let mut state =
                State { vector_failure: &cx.vector_failure, t0: web_time::Instant::now(), total: 8, done: cycle.end(), progress: &mut |_| true, movie: None };
            let stream = kept::Stream::new(&cx, cx.comp().unwrap(), kept::StreamPlan::independent(8), String::new).unwrap();
            let bytes = cycle.replay(&cx, Some(&stream), &mut state, -2).unwrap();
            assert_eq!(state.done, state.total);
            let tail: Vec<_> = (2..6).map(|n| std::fs::read(sequence_path(&path, n)).unwrap()).collect();
            assert_eq!(bytes, Some(tail.iter().map(|file| file.len() as u64).sum::<u64>()));
            assert_eq!(&tail[..3], originals.as_slice());
            assert_eq!(tail[3], originals[0]);
            assert!(!std::path::Path::new(&sequence_path(&path, 6)).exists());
            assert_eq!(cx.timing(1.0, 8).reused_frames, 0);
        }
    }
}
