//! Keep compressed outputs by their position in one exactly witnessed period.
//! Slots are filled in parallel only after the corresponding writes succeed.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use effectcraft_render::memory::MemoryHolder;
use effectcraft_render::reads::ReadFiles;

use crate::{Comp, Cx, OutputFormat, pipeline, reuse::Reservation};

const MAX_BYTES: usize = 16 << 20;

#[derive(Default)]
struct Slot {
    representative: OnceLock<usize>,
    payload: OnceLock<Vec<u8>>,
    reads: OnceLock<ReadFiles>,
}

pub(crate) struct Frame<'a> {
    pub data: &'a [u8],
    pub reads: Option<&'a ReadFiles>,
}

pub(crate) struct Cycle {
    slots: Vec<Slot>,
    track_reads: bool,
    remaining: AtomicUsize,
    _reservation: Arc<dyn MemoryHolder>,
}

impl Cycle {
    pub fn new(cx: &Cx<'_>, comp: &Comp, total: u64) -> Option<Self> {
        if cfg!(target_arch = "wasm32")
            || cx.output.format != OutputFormat::PngSequence
            || cx.sink.is_some()
            || cx.deferred()
            || cx.settings.skip_existing
            || cx.options.staged_timeline
            || cx.output.output_bits() != 8
        {
            return None;
        }
        let budget = cx.options.cache_budget;
        let bytes = budget.unwrap_or(MAX_BYTES).min(MAX_BYTES);
        if cx.free_memory().is_some_and(|free| bytes as u64 > free / 2) {
            return None;
        }
        let reservation = Reservation::admit(bytes, budget)?;
        let frames = pipeline::period::image_period(cx, comp, total, bytes)?;
        // The existing adjacent hold path covers a single picture.
        if !(2..=256).contains(&frames) || frames >= total {
            return None;
        }
        let mut slots = Vec::new();
        slots.try_reserve_exact(frames as usize).ok()?;
        let slots_bytes = slots.capacity().checked_mul(size_of::<Slot>())?;
        let index_bytes = (frames as usize).checked_mul(size_of::<Frame<'_>>())?;
        let remaining = bytes.checked_sub(slots_bytes)?.checked_sub(index_bytes)?;
        slots.resize_with(frames as usize, Slot::default);
        Some(Self { slots, track_reads: cx.kept.is_some(), remaining: AtomicUsize::new(remaining), _reservation: reservation })
    }

    pub fn frames(&self) -> u64 {
        self.slots.len() as u64
    }

    /// Snapshot before `put_file` consumes the representative's log. The proof
    /// accepts only self-contained solids. A missing or nonempty record is a
    /// reason to fall back, never evidence that no files were read.
    pub fn note_reads(&self, cx: &Cx, run: &[u64]) {
        if let Some(&first) = run.first()
            && let Some(slot) = self.slots.get(first as usize)
            && let Some(files) = cx.kept.as_ref().and_then(|kept| kept.files(first))
            && files.is_complete()
            && files.is_empty()
            && !files.is_partial()
            && !files.is_unkeyed()
        {
            let _ = slot.reads.set(files);
        }
    }

    pub fn keep(&self, run: &[u64], data: Vec<u8>) {
        let Some(&first) = run.first() else { return };
        if first >= self.frames() || data.is_empty() {
            return;
        }
        if self.remaining.try_update(Ordering::Relaxed, Ordering::Relaxed, |left| left.checked_sub(data.capacity())).is_err() {
            return;
        }
        let index = first as usize;
        if self.slots[index].payload.set(data).is_err() {
            return;
        }
        for &frame in run {
            if frame < self.frames() {
                let _ = self.slots[frame as usize].representative.set(index);
            }
        }
    }

    /// Resolve all bytes and source records before writing the first repeat.
    pub fn complete(&self) -> Option<Vec<Frame<'_>>> {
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
                path: "out_[###].png",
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
            let cycle = Cycle::new(&cx, cx.comp().unwrap(), 8);
            if last == 24.0 {
                assert!(cycle.is_none(), "one changed tail sample must invalidate replay");
                continue;
            }
            let cycle = cycle.unwrap();
            assert_eq!(cycle.frames(), 3);
            let kept = cx.kept.as_ref().unwrap();
            for i in 0..cycle.frames() {
                let mut files = kept.log().into_files();
                if i == 1 {
                    files.mark_incomplete();
                }
                kept.note(i, files);
                cycle.note_reads(&cx, &[i]);
                cycle.keep(&[i], vec![i as u8]);
            }
            assert!(cycle.complete().is_none(), "an empty incomplete log is insufficient");
            kept.note(1, kept.log().into_files());
            cycle.note_reads(&cx, &[1]);
            let seed = cycle.complete().unwrap();
            let tail: Vec<_> = seed.iter().cycle().take(5).map(|frame| frame.data[0]).collect();
            assert_eq!(tail, [0, 1, 2, 0, 1]);
            assert!(seed.iter().all(|frame| frame.reads.is_some_and(ReadFiles::is_complete)));
        }
    }
}
