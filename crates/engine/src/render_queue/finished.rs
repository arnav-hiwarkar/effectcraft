//! Transfer a single finished CPU layer between local queue runs. Neither
//! producer nor consumer skips any of the exporter's output work.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use effectcraft_project::render_queue::{RenderLog, RenderQueueItem, sequence_path};
use effectcraft_render::{LayerCache, cache::QueueBlur};

use super::{ExportResult, Exporter, PlannedOutput, Session, Work};

pub(super) struct SessionSlot {
    cache: Arc<LayerCache>,
    closed: Arc<AtomicBool>,
}

pub(super) struct Attempt<'a> {
    slot: &'a SessionSlot,
    proof: QueueBlur,
    path: String,
    size: (u32, u32),
    seeded: bool,
}

impl SessionSlot {
    pub(super) fn enabled(session: &Session) -> Option<Self> {
        std::env::var_os("EFFECTCRAFT_QUEUE_BLUR_REUSE")
            .is_some_and(|v| v == "1")
            .then(|| Self { cache: session.layer_cache.clone(), closed: session.project_closed.clone() })
    }

    pub(super) fn prepare(&self, work: &Work, planned: &PlannedOutput, cpu: &LayerCache, cancel: &AtomicBool) -> Option<Attempt<'_>> {
        // An imported key must never leak into a later, unrelated output in
        // this run. Decline the entire run unless there is exactly one draw.
        let item = &planned.item;
        if !work.strict_footage
            || work.accel.is_some()
            || work.disk_cache.is_some()
            || work.storage.is_some()
            || !work.project.render_prefs.overflow_folders.is_empty()
            || !matches!(work.items.as_slice(), [outputs] if outputs.len() == 1)
            || planned.module != 1
            || planned.segment != 1
            || !item.extra_outputs.is_empty()
            || !item.post_render.is_none()
            || item.log != RenderLog::ErrorsOnly
            || planned.path.is_empty()
            || planned.path.len() > 4096
            || item.output.output.len() > 4096
            || item.output.name.len() > 4096
            || item.settings.name.len() > 4096
            || cancel.load(Ordering::Acquire)
        {
            self.cache.discard_queue_blur();
            return None;
        }
        // The processed layer precedes naming and publication. A strict queue
        // preview can target a different file than the repeat. Retain every
        // rendering and encoding option, and bind each actual path separately
        // to its own successful receipt below. Never consult the viewer map.
        let mut picture = RenderQueueItem::new(item.id, item.comp);
        picture.settings.clone_from(&item.settings);
        picture.output.clone_from(&item.output);
        picture.output.output.clear();
        picture.output.name.clear();
        let exporter: Weak<dyn Exporter> = Arc::downgrade(&work.exporter);
        let Some(proof) = QueueBlur::new(&work.project, &picture, "", work.nested_switches, &self.closed, exporter) else {
            self.cache.discard_queue_blur();
            return None;
        };
        let comp = work.project.comp(item.comp)?;
        let path = sequence_path(&planned.path, item.settings.first_frame(comp));
        let size = item.output.output_size(comp, &item.settings);
        let seeded = self.cache.seed_queue_blur(&proof, cpu);
        Some(Attempt { slot: self, proof, path, size, seeded })
    }
}

impl Attempt<'_> {
    pub(super) fn finish(self, result: &ExportResult, cpu: &LayerCache) {
        if result.frames != 1
            || result.bytes == 0
            || result.path != self.path
            || (result.width, result.height) != self.size
            || result.audio
            || result.log.is_some()
            || !result.overflow.is_empty()
            || !result.timing.as_ref().is_some_and(|t| t.frames == 1 && t.gpu_fallback_frames == 0 && t.reused_frames == 0)
        {
            return;
        }
        let stats = cpu.stats();
        let hit = self.seeded && stats.hits == 1 && stats.misses == 0;
        let saved = self.slot.cache.save_queue_blur(self.proof, cpu).unwrap_or(0);
        log::info!("queue blur seeded={} hit={hit} misses={} admitted_bytes={saved}", self.seeded, stats.misses);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use effectcraft_color::Label;
    use effectcraft_project::build::{self, Ids};
    use effectcraft_project::render_queue::{OutputFormat, OutputState, RenderTiming};
    use effectcraft_project::{Comp, ItemId, ItemKind, LayerSource, Project, Solid, Value};
    use effectcraft_render::{Backend, CacheStats, NoFootage, RenderOpts, Renderer, passes::block_on};
    use effectcraft_time::FrameRate;

    use super::*;
    use crate::render_queue::{ExportJob, JobShared, lock, run_work};

    type Observation = (CacheStats, Vec<[u32; 4]>);

    // Exercise the queue and actual CPU compositor without writing a file.
    #[derive(Default)]
    struct Draw {
        draw: Mutex<Option<Observation>>,
        entries: Mutex<Vec<usize>>,
        fail_path: Option<String>,
        fail: AtomicBool,
        redirect: AtomicBool,
    }

    impl Exporter for Draw {
        fn formats(&self) -> Vec<OutputFormat> {
            vec![OutputFormat::PngSequence]
        }

        fn export(&self, job: &ExportJob, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<ExportResult, String> {
            let comp = job.project.comp(job.item.comp).ok_or("missing comp")?;
            let cpu = &job.caches.ok_or("missing run caches")?.cpu;
            lock(&self.entries).push(cpu.stats().entries);
            let s = &job.item.settings;
            let opts = RenderOpts { proxy: s.proxy_use, nested_switches: job.nested_switches, ..Default::default() };
            let mut r = Renderer::new(job.project, job.footage, opts);
            r.cache = Some(cpu);
            let failure = std::sync::OnceLock::new();
            r.vector_failure = Some(&failure);
            r.job = Some(job.item.id);
            *lock(job.renderer.ok_or("missing renderer")?) = Some(Backend::Cpu);
            let image = r.comp_frame(job.item.comp, s.frame_time(comp, 0));
            *lock(&self.draw) = Some((cpu.stats(), image.data.iter().map(|p| p.map(f32::to_bits)).collect()));
            if !progress(1, 1) || self.fail.load(Ordering::Relaxed) || self.fail_path.as_deref() == Some(job.path) {
                return Err("failed after draw".into());
            }
            let actual = if self.redirect.load(Ordering::Relaxed) { "redirect_###.png" } else { job.path };
            Ok(ExportResult {
                path: sequence_path(actual, s.first_frame(comp)),
                frames: 1,
                bytes: std::mem::size_of_val(image.data.as_slice()) as u64,
                width: image.width,
                height: image.height,
                timing: Some(RenderTiming { frames: 1, ..Default::default() }),
                ..Default::default()
            })
        }
    }

    fn one_blur() -> Result<(Project, RenderQueueItem, ItemId), String> {
        let mut p = Project::default();
        let rate = FrameRate::FPS_30;
        let mut comp = Comp::new(64, 48, rate, rate.tick_of(1));
        let solid = Solid { width: 24, height: 24, color: [0.1, 0.6, 0.9], pixel_aspect: 1.0 };
        let sid = p.add_item("Panel", Label::Red, None, ItemKind::Solid(solid));
        let mut layer = build::layer(&mut p, &comp, "Panel", LayerSource::Solid { item: sid }, (24, 24), None);
        let spec = effectcraft_effects::find("ec.blur.fastbox").ok_or("missing blur")?;
        let mut blur = effectcraft_effects::instantiate(spec, &mut Ids(&mut p.next_id), spec.name, [24.0; 2]);
        blur.prop_mut("radius").ok_or("missing radius")?.value = Value::Scalar(2.25);
        layer.props.sub_mut("effects").ok_or("missing effects")?.children.push(blur.into());
        comp.layers.push(layer);
        let cid = p.add_item("Title", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let mut item = RenderQueueItem::new(1, cid);
        item.output.format = OutputFormat::PngSequence;
        item.output.output = "title_###.png".into();
        Ok((p, item, sid))
    }

    #[test]
    fn a_late_failure_ends_sharing_but_keeps_the_earlier_output_and_runs_the_next_item() -> Result<(), String> {
        let (p, item, _) = one_blur()?;
        let plan = |id, module, path: &str| {
            let mut item = item.clone();
            item.id = id;
            item.output.output = path.into();
            PlannedOutput { item, module, segment: 1, path: path.into() }
        };
        let first = vec![plan(1, 1, "first_###.png"), plan(1, 2, "fail_###.png"), plan(1, 3, "later_###.png")];
        let next = vec![plan(2, 1, "next_###.png")];
        let items = vec![first, next];
        let shared = JobShared::default();
        let outcomes: Vec<_> = items.iter().map(|outputs| outputs.iter().map(|o| o.outcome(&p, OutputState::NotRun)).collect()).collect();
        shared.plan_outputs(&[1, 2], &outcomes);
        let exporter = Arc::new(Draw { fail_path: Some("fail_###.png".into()), ..Default::default() });
        let work = Work {
            strict_footage: true,
            project: Arc::new(p),
            footage: Arc::new(NoFootage),
            expr: None,
            accel: None,
            exporter: exporter.clone(),
            storage: None,
            items,
            nested_switches: true,
            gpu_frames: None,
            cache_budget: 1 << 20,
            disk_cache: None,
            blur: None,
        };
        block_on(run_work(work, &shared, &mut |_| {}));
        let outcomes = shared.record_outputs(&mut lock(&shared.updates), true);
        let first = &outcomes[0].1;
        assert_eq!(first[0].state, OutputState::Done);
        assert_eq!(first[1].state, OutputState::Failed("failed after draw".into()));
        assert_eq!(first[2].state, OutputState::NotRun);
        assert_eq!(outcomes[1].1[0].state, OutputState::Done);
        let entries = lock(&exporter.entries);
        assert!(entries[1] > entries[0]);
        assert_eq!(entries[2], entries[0]);
        Ok(())
    }

    #[test]
    fn repeat_reuses_only_a_successful_draw_with_unchanged_solid_and_module() -> Result<(), String> {
        let (mut p, mut item, sid) = one_blur()?;
        let exporter = Arc::new(Draw::default());
        let cache = Arc::new(LayerCache::default());
        let closed = Arc::new(AtomicBool::new(false));
        let draw = |p: &Project, item: &RenderQueueItem| {
            let work = Work {
                strict_footage: true,
                project: Arc::new(p.clone()),
                footage: Arc::new(NoFootage),
                expr: None,
                accel: None,
                exporter: exporter.clone(),
                storage: None,
                items: vec![vec![PlannedOutput { item: item.clone(), path: item.output.output.clone(), module: 1, segment: 1 }]],
                nested_switches: true,
                gpu_frames: None,
                cache_budget: 1 << 20,
                disk_cache: None,
                blur: Some(SessionSlot { cache: cache.clone(), closed: closed.clone() }),
            };
            block_on(run_work(work, &JobShared::default(), &mut |_| {}));
            lock(&exporter.draw).take().ok_or("missing draw")
        };
        let (cold, original) = draw(&p, &item)?;
        let (warm, repeated) = draw(&p, &item)?;
        assert!(warm.hits > cold.hits && warm.misses < cold.misses);
        assert_eq!(original, repeated);

        item.output.output = "delivery_###.png".into();
        item.output.name = "Delivery".into();
        let (renamed, delivered) = draw(&p, &item)?;
        assert!(renamed.hits > cold.hits);
        assert_eq!(original, delivered);
        exporter.redirect.store(true, Ordering::Relaxed);
        draw(&p, &item)?;
        exporter.redirect.store(false, Ordering::Relaxed);
        assert_eq!(draw(&p, &item)?.0.hits, cold.hits);

        // The layer key alone cannot tell these output modules apart.
        item.output.quality -= 1;
        assert_eq!(draw(&p, &item)?.0.hits, cold.hits);
        // The solid lives outside the unchanged Arc<Comp>.
        let ItemKind::Solid(solid) = &mut p.item_mut(sid).ok_or("missing solid")?.kind else { return Err("wrong source".into()) };
        solid.color[0] = 0.8;
        exporter.fail.store(true, Ordering::Relaxed);
        let (edited, changed) = draw(&p, &item)?;
        assert_eq!(edited.hits, cold.hits);
        assert_ne!(original, changed);
        exporter.fail.store(false, Ordering::Relaxed);
        let (retry, fresh) = draw(&p, &item)?;
        assert_eq!(retry.hits, cold.hits);
        assert_eq!(fresh, changed);
        closed.store(true, Ordering::Release);
        assert_eq!(draw(&p, &item)?.0.hits, cold.hits);
        Ok(())
    }
}
