//! Keep compressed outputs by their position in one exactly witnessed period.
//! Slots are filled in parallel only after the corresponding writes succeed.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use effectcraft_render::memory::MemoryHolder;

use crate::{Comp, Cx, OutputFormat, pipeline, reuse::Reservation};

const MAX_BYTES: usize = 16 << 20;

#[derive(Default)]
struct Slot {
    representative: OnceLock<usize>,
    payload: OnceLock<Vec<u8>>,
}

pub(crate) struct Cycle {
    slots: Vec<Slot>,
    remaining: AtomicUsize,
    _reservation: Arc<dyn MemoryHolder>,
}

impl Cycle {
    pub fn new(cx: &Cx<'_>, comp: &Comp, total: u64) -> Option<Self> {
        if cfg!(target_arch = "wasm32")
            || cx.output.format != OutputFormat::PngSequence
            || cx.sink.is_some()
            || cx.settings.skip_existing
            || cx.options.kept.is_some()
            || cx.options.staged_timeline
            || cx.output.output_bits() != 8
            || std::env::var_os("EFFECTCRAFT_PNG_CYCLE").is_none_or(|v| v != "1")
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
        if !(2..=256).contains(&frames) || frames >= total || !total.is_multiple_of(frames) {
            return None;
        }
        let mut slots = Vec::new();
        slots.try_reserve_exact(frames as usize).ok()?;
        let slots_bytes = slots.capacity().checked_mul(size_of::<Slot>())?;
        let index_bytes = (frames as usize).checked_mul(size_of::<&[u8]>())?;
        let remaining = bytes.checked_sub(slots_bytes)?.checked_sub(index_bytes)?;
        slots.resize_with(frames as usize, Slot::default);
        Some(Self { slots, remaining: AtomicUsize::new(remaining), _reservation: reservation })
    }

    pub fn frames(&self) -> u64 {
        self.slots.len() as u64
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

    /// Resolve all references before writing the first repeat. There are no
    /// further cache reads, locks on mutable files or allocations per picture.
    pub fn complete(&self) -> Option<Vec<&[u8]>> {
        let mut files = Vec::new();
        files.try_reserve_exact(self.slots.len()).ok()?;
        if files.capacity() > self.slots.len() {
            return None;
        }
        for slot in &self.slots {
            let first = *slot.representative.get()?;
            files.push(self.slots.get(first)?.payload.get()?.as_slice());
        }
        Some(files)
    }
}
