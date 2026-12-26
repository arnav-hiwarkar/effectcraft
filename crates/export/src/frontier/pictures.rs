//! Request-private, all-or-nothing CPU encoder inputs. The owner only hands
//! this to compression variants of one immutable composition and sample clock.
use std::sync::atomic::{AtomicU64, Ordering};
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
    _charge: Arc<dyn MemoryHolder>,
}

impl Pictures {
    pub(super) fn new(job: &Job<'_>, limit: usize) -> Option<Arc<Self>> {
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
            crate::cert::ExactBatch::new(job, None, &[0])?;
        }
        let samples = (w as usize).checked_mul(h as usize)?;
        let per_frame = samples.checked_add(samples / 2)?.checked_add(size_of::<Pixels>() + size_of::<OnceLock<Arc<Pixels>>>() + 128)?;
        let bytes = per_frame.checked_mul(count)?;
        if bytes > limit.min(256 << 20) || job.options.free_memory.and_then(|read| read()).is_some_and(|free| bytes as u64 > free / 4) {
            return None;
        }
        let charge = crate::reuse::Reservation::admit(bytes, job.options.cache_budget)?;
        let mut frames = Vec::new();
        frames.try_reserve_exact(count).ok()?;
        frames.resize_with(count, OnceLock::new);
        Some(Arc::new(Self { frames, size: (w, h), ready: OnceLock::new(), hits: AtomicU64::new(0), _charge: charge }))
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
        self.size == size && matches!(input, Input::Yuv420(to) if to == Yuv420::default())
    }

    pub(crate) fn capture(&self, indices: &[u64], batch: &[Arc<Pixels>]) {
        if self.ready.get().is_some() || indices.len() != batch.len() {
            return;
        }
        for (&k, picture) in indices.iter().zip(batch) {
            let Some(slot) = self.frames.get(k as usize) else { continue };
            let Pixels::Yuv420(to, Frame420::Bits8(p)) = picture.as_ref() else { continue };
            if *to == Yuv420::default() && p.fits(self.size.0, self.size.1) && [&p.y, &p.u, &p.v].iter().all(|v| v.capacity() == v.len()) {
                let _ = slot.set(Arc::clone(picture));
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
