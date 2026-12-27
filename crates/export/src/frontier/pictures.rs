//! Request-private, all-or-nothing CPU encoder inputs. The owner only hands
//! this to compression variants of one immutable composition and sample clock.
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use effectcraft_raster::yuv::{Frame420, Planes, Yuv420};
use effectcraft_render::memory::MemoryHolder;

use crate::encode::{Input, Pixels};
use crate::plan::ExportPlan;
use crate::{Channels, Job, JobRenderer, OutputFormat};

pub(crate) struct Pictures {
    frames: Vec<OnceLock<Arc<Pixels>>>,
    size: (u32, u32),
    ready: OnceLock<bool>,
    hits: AtomicU64,
    remaining: AtomicUsize,
    pub(super) spare: usize,
    _charge: Arc<dyn MemoryHolder>,
}

impl Pictures {
    pub(super) fn new(job: &Job<'_>, limit: usize, require_worst_case: bool) -> Option<Arc<Self>> {
        let plan = ExportPlan::compile(job).ok()?;
        let comp = job.project.comp(job.comp)?;
        let (w, h) = plan.coded_size();
        let count = usize::try_from(plan.frames()).ok()?;
        if limit == 0
            || !(1..=65_536).contains(&count)
            || job.output.format != OutputFormat::H264
            || job.output.channels != Channels::Rgb
            || job.accel.is_some()
            || job.expr.is_some()
            || job.options.hardware.is_some()
            || job.options.kept.is_some()
            || job.options.caches.is_some()
            || job.project.item(job.comp)?.proxy.is_some()
            || plan.requested_size() != (w, h)
            || w == 0
            || h == 0
        {
            return None;
        }
        // Reuse the closed generated-source whitelist. Only its dependency
        // proof matters here. We never infer that two different times match.
        if !comp.layers.is_empty() {
            if !comp.layers.iter().all(|l| matches!(l.source, effectcraft_project::LayerSource::Shape | effectcraft_project::LayerSource::Solid { .. })) {
                return None;
            }
            crate::cert::ExactBatch::new(job, None, &[0])?;
        }
        let samples = (w as usize).checked_mul(h as usize)?;
        let per_picture = samples.checked_add(samples / 2)?.checked_add(size_of::<Pixels>() + 128)?;
        let index = size_of::<OnceLock<Arc<Pixels>>>().checked_mul(count)?.checked_add(size_of::<Self>() + 128)?;
        let mut limit = limit.min(256 << 20).min(job.options.cache_budget.unwrap_or(usize::MAX));
        if let Some(free) = job.options.free_memory.and_then(|read| read()) {
            limit = limit.min(usize::try_from(free / 4).unwrap_or(usize::MAX));
        }
        let slots = (limit.checked_sub(index)? / per_picture).min(count);
        if slots == 0 || (require_worst_case && slots < count) {
            return None;
        }
        let reserved = index + slots * per_picture;
        let charge = crate::reuse::Reservation::admit(reserved, job.options.cache_budget)?;
        let mut frames = Vec::new();
        frames.try_reserve_exact(count).ok()?;
        frames.resize_with(count, OnceLock::new);
        Some(Arc::new(Self {
            frames,
            size: (w, h),
            ready: OnceLock::new(),
            hits: AtomicU64::new(0),
            remaining: AtomicUsize::new(slots),
            spare: limit - reserved,
            _charge: charge,
        }))
    }

    /// Called only after preflight required the same project, comp and span.
    pub(super) fn compatible(job: &Job<'_>, target: &Job<'_>) -> bool {
        let mut expected = target.output.clone();
        expected.output.clone_from(&job.output.output);
        expected.name.clone_from(&job.output.name);
        expected.bitrate_kbps = job.output.bitrate_kbps;
        expected.h264_preset = job.output.h264_preset;
        job.output == &expected
            && job.settings == target.settings
            && job.nested_switches == target.nested_switches
            && job.accel.is_none()
            && job.expr.is_none()
            && job.options.kept.is_none()
            && job.options.caches.is_none()
            && job.options.hardware.is_none()
            && std::ptr::eq(job.footage, target.footage)
    }

    pub(crate) fn accepts(&self, input: Input, size: (u32, u32)) -> bool {
        self.ready.get() != Some(&false) && self.size == size && matches!(input, Input::Yuv420(to) if to == Yuv420::default())
    }

    pub(crate) fn capture(&self, indices: &[u64], batch: &[Arc<Pixels>]) {
        if self.ready.get().is_some() || indices.len() != batch.len() {
            return;
        }
        for (&k, picture) in indices.iter().zip(batch) {
            let Ok(index) = usize::try_from(k) else { continue };
            let Some(slot) = self.frames.get(index) else { continue };
            let Pixels::Yuv420(to, Frame420::Bits8(p)) = picture.as_ref() else { continue };
            if *to == Yuv420::default() && p.fits(self.size.0, self.size.1) && [&p.y, &p.u, &p.v].iter().all(|v| v.capacity() == v.len()) {
                // The previous slot already owns this allocation. Never infer
                // equality from an index, a scene label or a short digest.
                let held = index.checked_sub(1).and_then(|i| self.frames[i].get()).is_some_and(|prev| Arc::ptr_eq(prev, picture));
                if !held && self.remaining.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1)).is_err() {
                    let _ = self.ready.set(false);
                    return;
                }
                if slot.set(Arc::clone(picture)).is_err() {
                    let _ = self.ready.set(false);
                    return;
                }
            }
        }
    }

    pub(super) fn finish(&self, cx: &crate::Cx<'_>) {
        self.ready.get_or_init(|| cx.sound() && cx.choice().is_some_and(|c| c.renderer == JobRenderer::Cpu) && self.frames.iter().all(|s| s.get().is_some()));
    }

    pub(super) fn ready(&self) -> bool {
        self.ready.get() == Some(&true)
    }

    pub(super) fn reference(&self, k: u64) -> Option<&Planes<u8>> {
        match self.frames.get(usize::try_from(k).ok()?)?.get()?.as_ref() {
            Pixels::Yuv420(_, Frame420::Bits8(planes)) if self.ready() => Some(planes),
            _ => None,
        }
    }

    pub(crate) fn batch(&self, indices: &[u64]) -> Option<Vec<Arc<Pixels>>> {
        if !self.ready() {
            return None;
        }
        let batch: Vec<_> = indices.iter().map(|&k| self.frames.get(usize::try_from(k).ok()?)?.get().cloned()).collect::<Option<_>>()?;
        self.hits.fetch_add(batch.len() as u64, Ordering::Relaxed);
        Some(batch)
    }

    pub(super) fn hits(&self) -> u64 {
        self.hits.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cx, JobOptions, OutputModule, Project, RenderSettings};
    use effectcraft_color::Label;
    use effectcraft_project::{Comp, ItemKind};
    use effectcraft_render::NoFootage;
    use effectcraft_time::FrameRate;

    #[test]
    fn a_held_allocation_fits_but_a_distinct_tail_invalidates_the_whole_cache() -> Result<(), &'static str> {
        let mut project = Project::default();
        let rate = FrameRate::FPS_25;
        let comp = Comp::new(64, 64, rate, rate.tick_of(3));
        let id = project.add_item("Hold", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let job = Job {
            project: &project,
            comp: id,
            settings: &RenderSettings::default(),
            output: &OutputModule::default(),
            path: "hold.mp4",
            footage: &NoFootage,
            expr: None,
            accel: None,
            nested_switches: true,
            sink: None,
            options: JobOptions { strict_footage: true, ..Default::default() },
        };
        let cx = Cx::new(&job);
        let picture = || Arc::new(Input::Yuv420(Yuv420::default()).of_rgba8(vec![0; 64 * 64 * 4], 64, 64));
        let held = picture();
        for tail in [Arc::clone(&held), picture()] {
            let cache = Pictures::new(&job, 8192, false).ok_or("one picture should fit")?;
            cache.capture(&[0, 1], &[Arc::clone(&held), Arc::clone(&held)]);
            cache.capture(&[2], std::slice::from_ref(&tail));
            assert!(cache.batch(&[0]).is_none());
            cache.finish(&cx);
            assert_eq!(cache.batch(&[0]).is_some(), Arc::ptr_eq(&held, &tail));
        }
        assert!(Pictures::new(&job, 8192, true).is_none());
        Ok(())
    }
}
