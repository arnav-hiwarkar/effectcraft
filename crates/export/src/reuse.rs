//! Within one export, reuse compression for a known hold or after comparing every final
//! RGBA byte. Dimensions and output settings are constant for the lifetime of the slot.

use std::sync::Arc;

use effectcraft_render::memory::{Accountant, Candidate, MemoryHolder};

#[cfg(not(target_arch = "wasm32"))]
use crate::credits::{self, Permit, Pool, Stage};
use crate::{Channels, Cx, JobRenderer, OutputFormat};

const PAIR_BYTES: usize = 12 << 20;

/// Reuse hits since process start, so tests can prove the slot engaged.
#[doc(hidden)]
pub static REUSE_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Non-evictable while the encoder borrows the bytes. Reserve the peak, including
/// any staged replacement, so other caches can give way as they grow.
pub(crate) struct Reservation {
    bytes: usize,
    #[cfg(not(target_arch = "wasm32"))]
    _credit: Option<Permit>,
}

impl Reservation {
    fn new(bytes: usize) -> Self {
        Self {
            bytes,
            #[cfg(not(target_arch = "wasm32"))]
            _credit: None,
        }
    }

    // The permit follows the shared holder, including when a replacement
    // still borrows the old slot. Refuse before registering any cache bytes.
    #[cfg(not(target_arch = "wasm32"))]
    fn fund(mut self, pool: &'static Pool, ceiling: usize) -> Option<Self> {
        self._credit = Some(pool.acquire(&[(Stage::Retain, self.bytes)], ceiling)?);
        Some(self)
    }

    pub(crate) fn admit(bytes: usize, budget: Option<usize>) -> Option<Arc<dyn MemoryHolder>> {
        Self::admit_with_reserved(bytes, budget, Accountant::global(), 0, |_| {})
    }

    pub(super) fn admit_with_reserved(
        bytes: usize,
        budget: Option<usize>,
        accountant: &Accountant,
        reserved: u128,
        record_window_check: impl FnOnce(bool),
    ) -> Option<Arc<dyn MemoryHolder>> {
        if budget.is_some_and(|limit| bytes > limit) {
            return None;
        }
        let holder = Self::new(bytes);
        #[cfg(not(target_arch = "wasm32"))]
        let holder = if credits::enabled() { holder.fund(&credits::SHARED, accountant.budget())? } else { holder };
        let reservation: Arc<dyn MemoryHolder> = Arc::new(holder);
        accountant.register(&reservation);
        let cached = accountant.total();
        let limit = accountant.budget();
        if cached > limit {
            return None;
        }
        // The new holder is already in cached. Window estimates are separate
        // from cache holders. Stage credits overlap both and keep their own cap.
        // Strict windows publish before their final census. Sample after
        // registering this holder so simultaneous admissions see each other.
        #[cfg(target_os = "linux")]
        let reserved =
            if limit != usize::MAX && crate::peak::installed() && crate::admission::strict_enabled() { crate::admission::reserved_bytes() } else { reserved };
        if limit != usize::MAX && reserved != 0 {
            let fits = reserved <= (limit - cached) as u128;
            record_window_check(fits);
            if !fits {
                log::info!(target: "effectcraft_export", "declined {bytes} reuse bytes ({cached} including request + {reserved} window bytes exceeds {limit})");
                return None;
            }
        }
        Some(reservation)
    }
}

impl MemoryHolder for Reservation {
    fn name(&self) -> &'static str {
        "Export frame reuse"
    }

    fn bytes(&self) -> usize {
        self.bytes
    }

    fn oldest(&self) -> Option<Candidate> {
        None
    }

    fn drop_oldest(&self) -> usize {
        0
    }
}

/// The encoded last run of a sequence. A hold seen only across single-frame batches
/// must give up its bytes before any other picture is drawn.
///
/// For a known hold of N pictures from frame zero in one-frame batches, a successful
/// seed changes N PNG compressions to one. All N files are still placed and written.
/// Later holds need two matching keys before seeding to avoid retaining each moving
/// picture. These are operation counts only. Disk bandwidth can still dominate.
/// Both kinds of hold outlive the encoding batch. Charge the allocation
/// until the file drops, even when its last run already spans several frames.
pub(crate) struct HeldFile {
    key: u64,
    pub data: Vec<u8>,
    singleton: bool,
    _reservation: Arc<dyn MemoryHolder>,
}

impl HeldFile {
    pub fn new(key: u64, data: Vec<u8>, singleton: bool, cx: &Cx) -> Option<Self> {
        let bytes = data.capacity();
        if singleton && (!cx.sound() || bytes > PAIR_BYTES || cx.free_memory().is_some_and(|free| bytes as u64 > free / 2)) {
            return None;
        }
        let reservation = Reservation::admit(bytes, cx.options.cache_budget)?;
        Some(Self { key, data, singleton, _reservation: reservation })
    }

    pub fn continues(&self, first: Option<u64>, singleton: Option<u64>) -> bool {
        first == Some(self.key) && (!self.singleton || singleton == first)
    }
}

pub(crate) struct Reuse<T> {
    previous: Option<(Vec<u8>, T)>,
    reservation: Arc<dyn MemoryHolder>,
    missed: bool,
}

impl<T> Reuse<T> {
    pub(crate) fn new(cx: &Cx, w: u32, h: u32, total: u64, batch: u64) -> Option<Self> {
        // The slot compares and replays 8-bit RGBA bytes: a 16-bit PNG would
        // be written back as Rgba8, and a deeper project feeds ProRes packed
        // chroma instead, so neither may reuse.
        let bytes = match cx.output.format {
            OutputFormat::PngSequence if cx.output.channels == Channels::Rgba && cx.output.output_bits() == 8 => 2 * PAIR_BYTES,
            OutputFormat::ProRes if cx.project.settings.bit_depth == effectcraft_project::BitDepth::Bpc8 => PAIR_BYTES,
            _ => return None,
        };
        if cfg!(target_arch = "wasm32")
            || cx.sink.is_some()
            || rayon::current_num_threads() != 1
            || batch != 2
            || total <= batch
            || u64::from(w) * u64::from(h) > 2_097_152
            || cx.choice()?.renderer != JobRenderer::Cpu
        {
            return None;
        }
        let reservation = Reservation::admit(bytes, cx.options.cache_budget)?;
        Some(Self { reservation, previous: None, missed: false })
    }

    pub(crate) fn lookup(&self, rgba: &[u8]) -> Option<&T> {
        let (raw, encoded) = self.previous.as_ref()?;
        (raw == rgba).then_some(encoded)
    }

    pub(crate) fn hit(&mut self) {
        REUSE_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.missed = false;
    }

    pub(crate) fn fits(raw: usize, encoded: usize) -> bool {
        raw.checked_add(encoded).is_some_and(|bytes| bytes <= PAIR_BYTES)
    }

    /// Seeding is free. After two consecutive misses drop the slot for the
    /// remainder of this export, even if the motion eventually stops.
    pub(crate) fn replacement(&self, rgba: Vec<u8>, encoded: T, capacity: usize) -> Option<Self> {
        if self.missed || !Self::fits(rgba.capacity(), capacity) {
            return None;
        }
        Some(Self { reservation: self.reservation.clone(), previous: Some((rgba, encoded)), missed: self.previous.is_some() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn held_pngs_charge_capacity_and_only_singletons_require_an_eligible_match() {
        use crate::{Job, JobOptions, OutputModule, Project, RenderSettings};
        let mut job = Job {
            project: &Project::default(),
            comp: effectcraft_project::ItemId(0),
            settings: &RenderSettings::default(),
            footage: &effectcraft_render::NoFootage,
            output: &OutputModule::for_format(OutputFormat::PngSequence),
            expr: None,
            accel: None,
            nested_switches: true,
            path: "test.png",
            sink: None,
            options: JobOptions { strict_footage: true, ..Default::default() },
        };
        let payload = || {
            let mut data = Vec::with_capacity(64);
            data.push(1);
            data
        };
        let data = payload();
        job.options.cache_budget = Some(data.capacity() - 1);
        assert!(HeldFile::new(5, data, false, &Cx::new(&job)).is_none());

        let data = payload();
        job.options.cache_budget = Some(data.capacity());
        let run = HeldFile::new(5, data, false, &Cx::new(&job)).unwrap();
        assert!(run.continues(Some(5), None));
        assert!(!run.continues(Some(6), None));
        drop(run);

        let file = HeldFile::new(5, payload(), true, &Cx::new(&job)).unwrap();
        assert!(file.continues(Some(5), Some(5)));
        assert!(!file.continues(Some(6), Some(6)));
        assert!(!file.continues(None, None));
        assert!(!file.continues(Some(5), None));
        job.options.cache_budget = Some(file.data.len());
        assert!(HeldFile::new(5, file.data, true, &Cx::new(&job)).is_none());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn reuse_requires_one_worker_and_room_for_both_png_pairs() {
        use crate::{Job, OutputModule, Project, RenderSettings};
        let admitted = |workers, budget, size, sink: Option<&crate::Sink>, batch| {
            rayon::ThreadPoolBuilder::new().num_threads(workers).build().unwrap().install(|| {
                let job = Job {
                    project: &Project::default(),
                    comp: effectcraft_project::ItemId(0),
                    settings: &RenderSettings::default(),
                    footage: &effectcraft_render::NoFootage,
                    output: &OutputModule { channels: Channels::Rgba, ..OutputModule::for_format(OutputFormat::PngSequence) },
                    expr: None,
                    accel: None,
                    nested_switches: true,
                    path: "test.png",
                    sink,
                    options: crate::JobOptions { cache_budget: Some(budget), ..Default::default() },
                };
                Reuse::<Vec<u8>>::new(&Cx::new(&job), size, 1080, 10, batch).is_some()
            })
        };
        assert!(admitted(1, usize::MAX, 1920, None, 2));
        assert!(!admitted(2, usize::MAX, 1920, None, 2));
        assert!(!admitted(1, PAIR_BYTES, 1920, None, 2));
        assert!(!admitted(1, usize::MAX, 3840, None, 2));
        assert!(!admitted(1, usize::MAX, 1920, Some(&|_, _| {}), 2));
        assert!(!admitted(1, usize::MAX, 1920, None, 1), "memory admission cut the batch to one frame");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn reuse_only_admits_eight_bit_png_and_bpc8_prores() {
        use crate::{Job, OutputModule, Project, RenderSettings};
        use effectcraft_project::{BitDepth, render_queue::StillBitDepth};
        let admitted = |output: OutputModule, depth: BitDepth| {
            rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap().install(|| {
                let mut project = Project::default();
                project.settings.bit_depth = depth;
                let job = Job {
                    project: &project,
                    comp: effectcraft_project::ItemId(0),
                    settings: &RenderSettings::default(),
                    footage: &effectcraft_render::NoFootage,
                    output: &output,
                    expr: None,
                    accel: None,
                    nested_switches: true,
                    path: "test.png",
                    sink: None,
                    options: crate::JobOptions { cache_budget: Some(usize::MAX), ..Default::default() },
                };
                Reuse::<Vec<u8>>::new(&Cx::new(&job), 1920, 1080, 10, 2).is_some()
            })
        };
        let png = |still| OutputModule { channels: Channels::Rgba, still_bit_depth: still, ..OutputModule::for_format(OutputFormat::PngSequence) };
        assert!(admitted(png(StillBitDepth::Bpc8), BitDepth::Bpc8));
        assert!(!admitted(png(StillBitDepth::Bpc16), BitDepth::Bpc8));
        let prores = OutputModule::for_format(OutputFormat::ProRes);
        assert!(admitted(prores.clone(), BitDepth::Bpc8));
        assert!(!admitted(prores, BitDepth::Bpc16));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn replacing_the_shared_slot_keeps_one_charge_until_the_last_picture_drops() {
        static POOL: Pool = Pool::new(PAIR_BYTES);
        let holder = Reservation::new(PAIR_BYTES).fund(&POOL, PAIR_BYTES).unwrap();
        let empty = Reuse { reservation: Arc::new(holder), previous: None, missed: false };
        let seed = empty.replacement(vec![1], vec![2], 1).unwrap();
        let cut = seed.replacement(vec![3], vec![4], 1).unwrap();
        drop(empty);
        drop(seed);
        assert!(Reservation::new(1).fund(&POOL, PAIR_BYTES).is_none());
        assert_eq!(POOL.receipt().live, cut.reservation.bytes());
        drop(cut);
        assert!(POOL.acquire(&[(Stage::Write, PAIR_BYTES)], PAIR_BYTES).is_some());
    }

    #[test]
    fn motion_stops_reuse_but_a_hold_between_cuts_resets_it() {
        let empty = Reuse { reservation: Arc::new(Reservation::new(PAIR_BYTES)), previous: None, missed: false };
        let seed = empty.replacement(vec![1, 2, 3, 4], vec![5], 1).expect("store frame");
        assert_eq!(seed.lookup(&[1, 2, 3, 4]), Some(&vec![5]));
        // Even an isolated change in the very last alpha byte must miss.
        assert!(seed.lookup(&[1, 2, 3, 6]).is_none());
        let mut cut = seed.replacement(vec![1, 2, 3, 6], vec![7], 1).expect("store frame");
        assert!(cut.replacement(vec![1, 2, 3, 8], vec![9], 1).is_none());
        assert!(cut.lookup(&[1, 2, 3, 6]).is_some());
        cut.hit();
        assert!(cut.replacement(vec![1, 2, 3, 8], vec![9], 1).is_some());
    }

    #[test]
    fn unused_vector_capacity_counts_towards_the_pair_limit() {
        let empty = Reuse { reservation: Arc::new(Reservation::new(PAIR_BYTES)), previous: None, missed: false };
        let mut rgba = Vec::with_capacity(1024);
        rgba.extend([0; 4]);
        assert!(empty.replacement(rgba, (), PAIR_BYTES - 4).is_none());
    }
}
