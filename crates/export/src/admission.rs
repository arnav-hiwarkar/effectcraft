//! Host memory for export batches. A GPU render cap alone doesn't limit the
//! completed images waiting for conversion or the next batch beside the encoder.

mod governor;
#[cfg(target_os = "linux")]
mod strict;

use std::sync::{Mutex, PoisonError};

use effectcraft_project::Comp;
#[cfg(any(test, not(target_arch = "wasm32")))]
use effectcraft_project::render_queue::OutputFormat;
use effectcraft_project::render_queue::{FieldRender, OutputModule, RenderSettings};

#[cfg(not(target_arch = "wasm32"))]
use crate::credits::{self, Permit, Pool, Stage};

/// Reserve before spawning work. Never wait for another job: a progress
/// callback or a nested Rayon task can run one.
static RESERVED: Mutex<u128> = Mutex::new(0);

/// Snapshot only. Never hold the window lock while sampling cache holders.
pub(super) fn reserved_bytes() -> u128 {
    *RESERVED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Held through rendering and encoding, including overlapping batches.
pub(crate) struct Window<'a> {
    reserved: &'a Mutex<u128>,
    bytes: u128,
    shared_excess_at_admission: u128,
    pub frames: u64,
    group: u64,
    #[cfg(not(target_arch = "wasm32"))]
    permit: Option<Permit>,
    #[cfg(not(target_arch = "wasm32"))]
    unfunded: Option<credits::Unfunded>,
}

pub(crate) fn next_group_end(start: u64, total: u64, group: u64) -> Option<u64> {
    (start < total).then(|| start.saturating_add(group - start % group).min(total))
}

impl Window<'_> {
    // Prior windows may already exceed this job's ceiling. Only a forced
    // single frame can add excess, and stage credits cannot shrink it further.
    fn progress_overrun_bytes(&self) -> u128 {
        self.shared_excess_at_admission.min(self.bytes)
    }

    /// Align audio to the independent video groups, regardless of the
    /// worker pool. Keep the usual upper bound on the mix window and
    /// leave the memory-limited render batch unchanged.
    pub fn align_audio(&mut self, keyint: u32) {
        self.group = u64::from(keyint.clamp(1, 16));
    }

    pub fn limited(&self) -> bool {
        self.frames < self.group
    }

    /// Keep audio mixing, interleaving and WebM clusters on the original
    /// frame boundaries, even when the render batch doesn't divide the group.
    pub fn movie_end(&self, start: u64, total: u64) -> u64 {
        let remaining = self.group - start % self.group;
        (start + self.frames.min(remaining)).min(total)
    }

    /// The next boundary after frame `start` ([`Window::ends_group`]); `None` at the end.
    pub fn next_end(&self, start: u64, total: u64) -> Option<u64> {
        next_group_end(start, total, self.group)
    }

    /// Last complete mix boundary at or before `end`, including a short final group.
    pub fn mixed_through(&self, end: u64, total: u64) -> u64 {
        if end >= total { total } else { end - end % self.group }
    }

    pub fn ends_group(&self, end: u64, total: u64) -> bool {
        end == total || end.is_multiple_of(self.group)
    }

    /// The legacy reservation already limits concurrent jobs. Only narrow
    /// it here, releasing its surplus before dispatch. Never change the
    /// original group clock or retry a size that has already been declined.
    #[cfg(not(target_arch = "wasm32"))]
    fn with_credits(mut self, pool: &'static Pool, cost: &FrameCost<'_>, limit: usize) -> Self {
        let mut frames = self.frames;
        loop {
            let request = cost.request(frames, self.group);
            if let Some(request) = &request
                && let Some(permit) = pool.acquire(request, limit)
            {
                self.permit = Some(permit);
                break;
            }
            if frames == 1 {
                // No full vector fits. Keep the soft one-frame exception
                // charged to RESERVED, never report it as a credit grant.
                self.unfunded = Some(pool.fallback(request.as_ref().map(|r| r.as_slice()), limit));
                break;
            }
            frames = batch_size(self.group, frames - 1, cost.output.format.is_movie());
        }
        if frames < self.frames {
            let bytes = self.bytes / u128::from(self.frames) * u128::from(frames);
            *self.reserved.lock().unwrap_or_else(PoisonError::into_inner) -= self.bytes - bytes;
            self.bytes = bytes;
            self.frames = frames;
        }
        self
    }
}

impl Drop for Window<'_> {
    fn drop(&mut self) {
        *self.reserved.lock().unwrap_or_else(PoisonError::into_inner) -= self.bytes;
    }
}

fn reserve(reserved: &Mutex<u128>, limit: u64, frame: u64, requested: u64, movie: bool) -> Window<'_> {
    let mut used = reserved.lock().unwrap_or_else(PoisonError::into_inner);
    let room = u128::from(limit).saturating_sub(*used);
    // One frame must make progress even if it alone exceeds the estimate.
    // Charge that frame too until the job ends.
    let frames = (room / u128::from(frame.max(1))).min(u128::from(requested)).max(1) as u64;
    let frames = batch_size(requested, frames, movie);
    let bytes = u128::from(frames) * u128::from(frame);
    *used += bytes;
    Window {
        reserved,
        bytes,
        // Snapshot before another job can release its reservation.
        shared_excess_at_admission: used.saturating_sub(u128::from(limit)),
        frames,
        group: requested,
        #[cfg(not(target_arch = "wasm32"))]
        permit: None,
        #[cfg(not(target_arch = "wasm32"))]
        unfunded: None,
    }
}

fn reserve_remux(reserved: &Mutex<u128>, frame: u64, group: u64) -> Window<'_> {
    let mut window = reserve(reserved, frame, frame, 1, true);
    window.group = group;
    window
}

// A movie must stop at every mux boundary. Use the smallest reservation
// that still gets there in the same number of batches (e.g. 2+2, not 3+1).
fn batch_size(requested: u64, frames: u64, movie: bool) -> u64 {
    if movie && frames < requested { requested.div_ceil(requested.div_ceil(frames)) } else { frames }
}

struct FrameCost<'a> {
    remux: bool,
    decode: u64,
    composite: u64,
    rgba: u64,
    output: &'a OutputModule,
}

impl FrameCost<'_> {
    // Conversion plus the previous batch and its pending packets for
    // movies that render ahead. Preserve the legacy saturating estimate.
    fn legacy(&self) -> u64 {
        if self.remux {
            return self.rgba.saturating_mul(2);
        }
        self.decode.saturating_add(self.composite).saturating_add(self.rgba.saturating_mul(if self.output.format.is_movie() { 3 } else { 1 }))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn request(&self, frames: u64, group: u64) -> Option<[(Stage, usize); 6]> {
        let bytes = |n: u64, size: u64| usize::try_from(n.checked_mul(size)?).ok();
        // Price a full-resolution four-channel fallback at the storage
        // precision. A packed or subsampled fast path may need less.
        let picture = self.rgba.checked_mul(u64::from(self.output.output_bits().div_ceil(8)))?;
        if self.remux {
            // Borrow one compressed sample at a time. Preserve a full
            // picture of headroom for each output stage, even on fallback.
            let one = bytes(1, picture)?;
            return Some([(Stage::Decode, 0), (Stage::Composite, 0), (Stage::Convert, 0), (Stage::Encode, 0), (Stage::Mux, one), (Stage::Write, one)]);
        }
        // The input being encoded overlaps conversion of the next batch.
        // Include a delayed input and its flush packet even at width one.
        // This is headroom, not a bound on codec or provider internals.
        let delay = u64::from(matches!(self.output.format, OutputFormat::H264 | OutputFormat::Hevc | OutputFormat::Av1));
        let inputs = frames.checked_add(delay)?;
        let (packets, writes) = match self.output.format {
            // Both WebM writers retain packets up to the original boundary.
            OutputFormat::WebM => (group, 1),
            format if format.is_movie() => (inputs, 1),
            // Sequence jobs can write every prepared frame in parallel.
            _ => (0, frames),
        };
        Some([
            (Stage::Decode, bytes(frames, self.decode)?),
            (Stage::Composite, bytes(frames, self.composite)?),
            (Stage::Convert, bytes(frames, picture)?),
            (Stage::Encode, bytes(inputs, picture)?),
            (Stage::Mux, bytes(packets, picture)?),
            (Stage::Write, bytes(writes, picture)?),
        ])
    }
}

/// Estimate full-frame buffers, not the content-dependent cost of effects,
/// decoders or codec internals. Allow for full float readback even on the
/// packed H.264 path: any frame can fall back.
fn frame_cost<'a>(comp: &Comp, settings: &RenderSettings, output: &'a OutputModule) -> FrameCost<'a> {
    let (w, h) = settings.output_size(comp);
    let scale = settings.effective_scale(comp);
    let (t, l, b, r) = output.crop.edges(w, h, scale);
    let cropped = |side: u32, a: i32, b: i32| (i64::from(side) - i64::from(a) - i64::from(b)).max(1) as u64;
    let crop = cropped(w, l, r).saturating_mul(cropped(h, t, b));
    let pixels = |(w, h): (u32, u32)| u64::from(w) * u64::from(h);
    let size = output.frame_size(w, h, scale);
    let resized = pixels(size);
    let coded = pixels(output.format.coded_size(size.0, size.1));
    // Source and destination (including pad before a downsize), or two
    // fields and their woven result. Crop then resize keeps three live:
    // the original, the cropped image and the resized result.
    let source = pixels((w, h));
    let cropped_dims = (cropped(w, l, r), cropped(h, t, b));
    let surfaces = if (t, l, b, r) != (0, 0, 0, 0) && output.resize.enabled && size != (cropped_dims.0 as u32, cropped_dims.1 as u32) {
        source.saturating_add(crop).saturating_add(resized)
    } else {
        source.max(crop).max(resized).saturating_mul(2)
    };
    let surfaces = if settings.field_render == FieldRender::Off { surfaces } else { surfaces.max(source.saturating_mul(3)) };
    FrameCost {
        remux: false,
        decode: source.saturating_mul(16),
        composite: surfaces.saturating_sub(source).saturating_mul(16),
        rgba: coded.max(resized).saturating_mul(4),
        output,
    }
}

#[cfg(target_os = "linux")]
pub(super) fn strict_enabled() -> bool {
    std::env::var_os("EFFECTCRAFT_EXPORT_STRICT_WINDOW").is_some_and(|v| v == "1")
}

pub(crate) fn vp9_screen_enabled() -> bool {
    !cfg!(target_arch = "wasm32") && std::env::var_os("EFFECTCRAFT_VP9_SCREEN").is_some_and(|v| v == "1")
}

pub(crate) fn admit(job: &crate::Cx<'_>, comp: &Comp, total: u64) -> crate::Result<Window<'static>> {
    admit_cost(job, comp, total, false)
}

pub(crate) fn admit_remux(job: &crate::Cx<'_>, comp: &Comp, total: u64) -> crate::Result<Window<'static>> {
    admit_cost(job, comp, total, true)
}

fn admit_cost(job: &crate::Cx<'_>, comp: &Comp, total: u64, remux: bool) -> crate::Result<Window<'static>> {
    let cost = FrameCost { remux, ..frame_cost(comp, job.settings, job.output) };
    let frame = cost.legacy();
    let requested = rayon::current_num_threads().clamp(2, 16) as u64;
    let requested = requested.min(total).max(1);
    // Only the private idle writer can have both a sink and a Kept
    // stream. Its foreground reader retains ordinary mux boundaries.
    #[cfg(not(target_arch = "wasm32"))]
    let requested = if job.sink.is_some() && job.kept.get().is_some() {
        crate::speculate::render_window(job.settings.output_size(comp), total, requested)
    } else {
        requested
    };
    #[cfg(target_os = "linux")]
    let strict = strict_enabled();
    #[cfg(target_os = "linux")]
    if strict && (!crate::peak::installed() || vp9_screen_enabled()) {
        return Err(crate::ExportError::Unsupported("Strict export windows require the Linux peak guard and VP9 screen mode disabled".into()));
    }
    // Legacy single-frame and remux jobs always progress. Strict jobs
    // must check available memory even for their smallest reservation.
    let query = requested > 1 && !cost.remux;
    #[cfg(target_os = "linux")]
    let query = query || strict;
    let free = if query { job.free_memory() } else { None };
    // Free RAM already excludes resident caches. Leave half for their growth
    // and unmeasured allocations. Respect a smaller session budget too.
    let accountant = effectcraft_render::memory::Accountant::global();
    let budget = accountant.budget() as u64;
    let available = free.map_or(crate::CACHE_BUDGET as u64, |n| n / 2);
    let limit = available.min(budget);
    #[cfg(target_os = "linux")]
    if strict {
        crate::peak::enforce_at(crate::peak::Checkpoint::Admission)?;
    }
    #[cfg(target_os = "linux")]
    let limit = crate::peak::batch_budget(limit);
    #[cfg(target_os = "linux")]
    if strict {
        let session = if budget == usize::MAX as u64 { budget } else { budget.saturating_sub(accountant.total() as u64) };
        let window = strict::reserve(&RESERVED, &credits::SHARED, &cost, requested, limit.min(session), limit as usize)
            .ok_or_else(|| crate::ExportError::Unsupported("Strict export window could not reserve a complete frame before dispatch".into()))?;
        // A reuse holder could have registered between census and grant.
        // Check again after publishing our window, outside both locks.
        if budget != usize::MAX as u64 && reserved_bytes() > u128::from(budget.saturating_sub(accountant.total() as u64)) {
            return Err(crate::ExportError::Unsupported("Strict export window lost session headroom before dispatch".into()));
        }
        log::info!(target: "effectcraft_export", "{}: strict reservation {} bytes for {} of {requested} frames", job.options.label, window.bytes, window.frames);
        return Ok(window);
    }
    // Retained caches may already own stage credits. Debit only RESERVED,
    // sampling before its lock, and keep the original stage ceiling.
    let flag = (!cfg!(target_arch = "wasm32")).then(|| std::env::var_os("EFFECTCRAFT_EXPORT_MEMORY_GOVERNOR")).flatten();
    let enabled = flag.as_deref() == Some(std::ffi::OsStr::new("1"));
    let decline = enabled.then(|| governor::decline(cost.remux, requested, budget)).flatten();
    let shared = if let Some(reason) = decline {
        log::info!(target: "effectcraft_export", "{}: memory governor declined for {reason}", job.options.label);
        limit
    } else {
        let shared = governor::limit(flag.as_deref(), limit, budget, || accountant.total() as u64);
        if shared < limit {
            log::info!(target: "effectcraft_export", "{}: memory governor reduced shared bytes from {limit} to {shared}", job.options.label);
        } else if enabled {
            // Count successful samples even when another ceiling already binds.
            log::info!(target: "effectcraft_export", "{}: memory governor sampled caches, shared bytes unchanged at {limit}", job.options.label);
        }
        shared
    };
    // A remux needs one packet slot, but the audio mix and progress clock
    // must still use the original group even under memory pressure.
    let window =
        if cost.remux { reserve_remux(&RESERVED, frame, requested) } else { reserve(&RESERVED, shared, frame, requested, job.output.format.is_movie()) };
    if enabled && decline.is_none() && window.progress_overrun_bytes() > 0 {
        log::info!(
            target: "effectcraft_export",
            "{}: memory governor used one-frame progress exception ({frame} estimated bytes exceed remaining shared room by {} bytes), total excess at admission {} bytes",
            job.options.label,
            window.progress_overrun_bytes(),
            window.shared_excess_at_admission
        );
    }
    #[cfg(not(target_arch = "wasm32"))]
    let window = if credits::enabled() {
        let window = window.with_credits(&credits::SHARED, &cost, limit as usize);
        if window.permit.is_none() {
            log::info!(target: "effectcraft_export", "{}: stage credits declined, using the legacy one-frame reservation", job.options.label);
        }
        window
    } else {
        window
    };
    if !cost.remux && window.limited() {
        log::info!(target: "effectcraft_export", "{}: {} of {requested} frames per batch ({frame} estimated bytes/frame, {shared} shared bytes)", job.options.label, window.frames);
    }
    Ok(window)
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_time::{FrameRate, Tick};

    fn frame_bytes(comp: &Comp, settings: &RenderSettings, output: &OutputModule) -> u64 {
        frame_cost(comp, settings, output).legacy()
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn remux_preserves_audio_boundaries_and_leaves_picture_stages_free() {
        static POOL: Pool = Pool::new(usize::MAX);
        let used = Mutex::new(0);
        let comp = Comp::new(320, 180, FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let output = OutputModule::for_format(OutputFormat::H264);
        let cost = frame_cost(&comp, &RenderSettings::default(), &output);
        let full = cost.legacy();
        let cost = FrameCost { remux: true, ..cost };
        let window = reserve_remux(&used, cost.legacy(), 5).with_credits(&POOL, &cost, usize::MAX);
        assert!(window.bytes < u128::from(full));
        assert_eq!(window.next_end(0, 8), Some(5));
        assert_eq!(window.next_end(5, 8), Some(8));
        let grant = window.permit.as_ref().unwrap();
        for stage in [Stage::Decode, Stage::Composite, Stage::Convert, Stage::Encode] {
            assert_eq!(grant.bytes(stage), 0);
        }
        assert!(grant.bytes(Stage::Mux) > 0 && grant.bytes(Stage::Write) > 0);
        drop(window);

        static FULL: Pool = Pool::new(0);
        let declined = reserve_remux(&used, cost.legacy(), 5).with_credits(&FULL, &cost, usize::MAX);
        assert!(declined.permit.is_none());
        assert_eq!(declined.next_end(0, 8), Some(5));
        assert_eq!(FULL.receipt().fallback_bytes, cost.legacy() as usize);
        drop(declined);
        assert_eq!(FULL.receipt().fallback_bytes, 0);
        assert_eq!(used.into_inner().unwrap(), 0);
        assert_eq!(POOL.receipt().live, 0);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn smaller_render_windows_still_fund_the_whole_cluster_through_drain() {
        static POOL: Pool = Pool::new(usize::MAX);
        let used = Mutex::new(0);
        let comp = Comp::new(320, 180, FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let output = OutputModule::for_format(OutputFormat::WebM);
        let cost = frame_cost(&comp, &RenderSettings::default(), &output);
        let group = 5;
        let limit = cost.request(2, group).unwrap().iter().map(|(_, n)| n).sum();
        let window = reserve(&used, u64::MAX, cost.legacy(), group, true).with_credits(&POOL, &cost, limit);
        assert!(window.frames > 1 && window.frames < group);
        assert_eq!(*used.lock().unwrap(), u128::from(cost.legacy()) * u128::from(window.frames));
        let grant = window.permit.as_ref().unwrap();
        assert!(grant.bytes(Stage::Mux) > grant.bytes(Stage::Convert));
        assert_eq!(window.movie_end(group - 1, group + 1), group);
        assert_eq!(window.next_end(0, group + 1), Some(group));
        assert!(window.ends_group(group, group + 1));
        assert!(window.ends_group(group + 1, group + 1));
        assert!(POOL.acquire(&[(Stage::Write, 1)], limit).is_none());
        drop(window);
        assert_eq!(used.into_inner().unwrap(), 0);
        assert_eq!(POOL.receipt().live, 0);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn declined_progress_window_keeps_one_legacy_frame_without_claiming_a_grant() {
        static POOL: Pool = Pool::new(0);
        let used = Mutex::new(0);
        let comp = Comp::new(320, 180, FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let output = OutputModule::for_format(OutputFormat::H264);
        let cost = frame_cost(&comp, &RenderSettings::default(), &output);
        let window = reserve(&used, u64::MAX, cost.legacy(), 4, true).with_credits(&POOL, &cost, usize::MAX);
        assert_eq!(window.frames, 1);
        assert!(window.permit.is_none());
        assert_eq!(*used.lock().unwrap(), u128::from(cost.legacy()));
        assert!(!window.ends_group(window.frames, 10));
        let receipt = POOL.receipt();
        assert!(receipt.fallbacks > 0 && receipt.grants == 0);
        drop(window);
        assert_eq!(used.into_inner().unwrap(), 0);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn nested_unfunded_windows_do_not_leave_illusory_room_for_lookahead() {
        static POOL: Pool = Pool::new(1 << 20);
        let used = Mutex::new(0);
        let comp = Comp::new(3840, 2160, FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let output = OutputModule::for_format(OutputFormat::Hevc);
        let cost = frame_cost(&comp, &RenderSettings::default(), &output);
        let window = || reserve(&used, u64::MAX, cost.legacy(), 4, true).with_credits(&POOL, &cost, usize::MAX);
        let extra = || POOL.acquire(&[(Stage::Mux, 1024)], usize::MAX);
        let held = extra().unwrap();
        let outer = window();
        let nested = window();
        assert!(extra().is_none());
        drop(outer);
        assert!(extra().is_none());
        assert_eq!(POOL.receipt().live, held.bytes(Stage::Mux));
        drop(nested);
        assert!(extra().is_some());
        drop(held);
        assert_eq!(POOL.receipt().live, 0);
        assert_eq!(POOL.receipt().unfunded, 0);
    }

    #[test]
    fn progress_exception_distinguishes_exact_fit_from_a_forced_frame() {
        let used = Mutex::new(0);
        let other = reserve(&used, 80, 30, 2, false);
        let exact = reserve(&used, 80, 20, 4, true);
        assert_eq!(exact.frames, 1);
        assert_eq!(exact.progress_overrun_bytes(), 0);
        drop(exact);

        let forced = reserve(&used, 80, 21, 4, true);
        let beyond = reserve(&used, 80, u64::MAX, 4, false);
        drop(other);
        assert_eq!(forced.frames, 1);
        assert_eq!(forced.progress_overrun_bytes(), 1);
        assert_eq!(beyond.progress_overrun_bytes(), beyond.bytes);
        assert_eq!(beyond.shared_excess_at_admission, forced.progress_overrun_bytes() + beyond.bytes);
    }

    #[test]
    fn simultaneous_jobs_share_bytes_and_return_them_on_drop() {
        let used = Mutex::new(0);
        let first = reserve(&used, 100, 30, 2, false);
        let second = reserve(&used, 100, 20, 8, false);
        assert_eq!(first.bytes + second.bytes, 100);
        let oversized = reserve(&used, 100, u64::MAX, 8, false);
        assert_eq!(oversized.frames, 1);
        drop(first);
        assert_eq!(reserve(&used, 100, 20, 8, false).frames, 1);
        drop(oversized);
        assert_eq!(reserve(&used, 100, 20, 8, false).frames, 3);
        drop(second);
        assert_eq!(reserve(&used, 100, 20, 8, false).frames, 5);
        assert_eq!(reserve(&used, 0, u64::MAX, 8, false).frames, 1);
        assert_eq!(used.into_inner().unwrap(), 0);
    }

    #[test]
    fn even_movie_batches_leave_room_for_another_export() {
        let used = Mutex::new(0);
        let window = reserve(&used, 30, 10, 4, true);
        assert_eq!(window.frames * 2, window.group, "split the group evenly");
        assert_eq!(reserve(&used, 30, 5, 4, false).frames, 2, "another job gets the spare slot's bytes");
    }

    #[test]
    fn partial_batches_keep_mux_boundaries_and_flush_the_tail() {
        let used = Mutex::new(0);
        let window = reserve(&used, 30, 10, 5, true);
        let mut i = 0;
        let mut groups = vec![];
        while i < 11 {
            let end = window.movie_end(i, 11);
            assert!(end > i && end - i <= window.frames);
            if window.ends_group(end, 11) {
                groups.push(end);
            }
            i = end;
        }
        assert_eq!(groups, [5, 10, 11]);
        for taken in 0..=11 {
            let heard = groups.iter().copied().take_while(|&end| end <= taken).last().unwrap_or(0);
            assert_eq!(window.mixed_through(taken, 11), heard);
        }
    }

    #[test]
    fn downsizing_does_not_hide_the_source_or_padded_canvas() {
        let comp = Comp::new(1920, 1080, FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let settings = RenderSettings::default();
        let mut output = OutputModule::for_format(OutputFormat::PngSequence);
        output.resize.enabled = true;
        output.resize.width = 320;
        output.resize.height = 180;
        let down = frame_bytes(&comp, &settings, &output);
        assert!(down >= 1920 * 1080 * 16);
        let fields = RenderSettings { field_render: FieldRender::UpperFirst, ..settings.clone() };
        assert!(frame_bytes(&comp, &fields, &output) > down);
        output.crop.enabled = true;
        output.crop.left = -1024;
        assert!(frame_bytes(&comp, &settings, &output) > down);
        // Crop one pixel, resize back: original, cropped and resized images
        // are live together, so the estimate exceeds a plain same-size resize.
        let mut plain = OutputModule::for_format(OutputFormat::PngSequence);
        plain.resize.enabled = true;
        plain.resize.width = 1920;
        plain.resize.height = 1080;
        plain.resize.lock_aspect = false;
        let mut cropped = plain.clone();
        cropped.crop.enabled = true;
        cropped.crop.left = 1;
        assert!(frame_bytes(&comp, &settings, &cropped) > frame_bytes(&comp, &settings, &plain));
    }

    #[test]
    fn formats_that_render_ahead_count_the_previous_batch() {
        let comp = Comp::new(1920, 1080, FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let settings = RenderSettings::default();
        let bytes = |format| frame_bytes(&comp, &settings, &OutputModule::for_format(format));
        let sequence = bytes(OutputFormat::PngSequence);
        for format in [OutputFormat::H264, OutputFormat::Hevc, OutputFormat::Av1, OutputFormat::ProRes, OutputFormat::Uncompressed, OutputFormat::WebM] {
            assert!(bytes(format) > sequence, "{format:?}");
        }
    }
}
