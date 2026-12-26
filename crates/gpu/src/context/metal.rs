//! Scheduling estimate for integrated Metal without an allocator report.
//! No device waits or fake allocator samples. The texture pool serializes
//! observations, including a job reset while the viewer shares the device.

use super::GpuContext;
use effectcraft_render::FrameMemory;

#[derive(Default)]
pub(super) struct WorkingSet {
    current: u64,
    largest: u64,
}

impl WorkingSet {
    pub(super) fn for_adapter(info: &wgpu::AdapterInfo, cap: u64) -> Option<Self> {
        (info.backend == wgpu::Backend::Metal
            && info.device_type == wgpu::DeviceType::IntegratedGpu
            && cap > 0
            && std::env::var_os("EFFECTCRAFT_METAL_ESTIMATE").is_some_and(|v| v == "1"))
        .then(Self::default)
    }

    // Count a take from the shared pool even on a cache hit. A second
    // recorder cannot use the same texture until the owner submits it.
    pub(super) fn take(&mut self, bytes: usize) {
        self.current = self.current.saturating_add(bytes as u64);
        self.largest = self.largest.max(self.current);
    }

    pub(super) fn restart(&mut self) {
        *self = Self::default();
    }

    pub(super) fn finish(&mut self) {
        // Overlapping recorders can contribute to one interval. Err on the
        // side of fewer frames after such a burst.
        self.current = 0;
    }

    fn frame(&self, canvas: (u32, u32), max_buffer: u64) -> u64 {
        let Ok(layout) = crate::readback::Layout::new(canvas.0, canvas.1, 16, max_buffer) else { return u64::MAX };
        // A CPU fallback can require the full float readback, even for a
        // packed delivery. Allow a source and two compositing surfaces.
        self.largest.max(3 * layout.len as u64).saturating_add(layout.size)
    }
}

impl GpuContext {
    pub(crate) fn shared_frame_estimate(&self, canvas: (u32, u32)) -> Option<FrameMemory> {
        let (frame, pool) = {
            let pool = self.pool.lock().ok()?;
            let work = pool.metal.as_ref()?;
            let occupied = pool.leased.saturating_add(pool.retained()).saturating_add(pool.dying.load(std::sync::atomic::Ordering::Relaxed));
            let frame = if work.largest == 0 || pool.stalled != 0 { u64::MAX } else { work.frame(canvas, self.device.limits().max_buffer_size) };
            (frame, occupied as u64)
        };
        // Do not nest the pool lock with upload, staging or packed ring locks.
        let uploads = self.uploads.lock().ok()?.bytes as u64;
        let reserve = (self.upload_budget() as u64).saturating_sub(uploads);
        let peak = pool.max(uploads.saturating_add(frame)).saturating_add(self.auxiliary_bytes());
        Some(FrameMemory { budget: self.memcap.cap(), peak, frame, reserve })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_heavy_cut_survives_small_frames_but_not_the_next_job() {
        let mut work = WorkingSet::default();
        let canvas = (65, 37);
        work.take(1024);
        let light = work.frame(canvas, u64::MAX);
        assert!(light > 4 * 65 * 37 * 16, "the fallback rows need alignment");
        work.finish();
        work.take(1 << 20);
        work.take(1 << 20);
        work.finish();
        work.take(1024);
        assert!(work.frame(canvas, u64::MAX) > 2 << 20);
        work.restart();
        work.take(1024);
        assert_eq!(work.frame(canvas, u64::MAX), light);
        assert!(work.frame((3840, 2160), u64::MAX) > light);
        assert_eq!(work.frame(canvas, 1), u64::MAX);
    }
}
