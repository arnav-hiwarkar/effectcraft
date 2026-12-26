//! A small dictionary of recurring poses in one deadline movie. Only
//! uncompressed MOV can also reuse packets. Every tick still goes to the mux.
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use effectcraft_raster::yuv::{Frame420, Yuv420};
use effectcraft_render::memory::MemoryHolder;

use crate::cert::ExactBatch;
use crate::encode::{Input, Packet, Pixels};
use crate::pipeline::Held;
use crate::{Channels, Cx, JobRenderer, OutputFormat};

const LIMIT: usize = 8;
const WINDOW: usize = 64 - LIMIT;

pub(crate) struct Cycle {
    slots: Vec<usize>,
    pictures: Vec<OnceLock<Arc<Pixels>>>,
    raw: Vec<OnceLock<Arc<Packet>>>,
    size: (u32, u32),
    hits: AtomicU64,
    _charge: Arc<dyn MemoryHolder>,
}

impl Cycle {
    pub(super) fn new(cx: &Cx<'_>, ready: impl Fn() -> bool) -> Option<Self> {
        let job = cx.job;
        if !matches!(job.output.format, OutputFormat::Uncompressed | OutputFormat::H264)
            || !job.options.strict_footage
            || job.options.staged_timeline
            || job.options.kept.is_some()
            || cx.frame_times.is_some()
            || cx.deferred()
            || cx.choice()?.renderer != JobRenderer::Cpu
            || !cx.sound()
        {
            return None;
        }
        let comp = cx.comp()?;
        let count = usize::try_from(job.settings.frame_count(comp)).ok()?;
        if !(8..=1024).contains(&count) {
            return None;
        }
        let mut slots = Vec::with_capacity(count);
        let mut representatives = Vec::new();
        // Class IDs are local and ordered by first occurrence. Prefix each
        // window with every existing class, in order, to make its IDs stable.
        for base in (0..count).step_by(WINDOW) {
            if !ready() {
                return None;
            }
            let prefix = representatives.len();
            let mut frames = representatives.clone();
            frames.extend((base as u64)..(count.min(base + WINDOW) as u64));
            let batch = ExactBatch::for_cycle(cx, &frames, LIMIT, &ready)?;
            if batch.draw.len() > LIMIT || !batch.draw.starts_with(&representatives) {
                return None;
            }
            slots.extend_from_slice(batch.slots.get(prefix..)?);
            representatives = batch.draw;
        }
        // Long consecutive holds are already cheap. Only pay to retain
        // pictures when the ordinary path would repeatedly draw them again.
        let runs = 1 + slots.windows(2).filter(|p| p[0] != p[1]).count();
        let unique = representatives.len();
        if !ready() || slots.len() != count || unique < 2 || runs < unique * 3 {
            return None;
        }
        let (w, h) = crate::output_size(comp, job.settings, job.output);
        let pixels = (w as usize).checked_mul(h as usize)?;
        let raw = job.output.format == OutputFormat::Uncompressed;
        let payload = if raw {
            pixels.checked_mul(4)?
        } else {
            let chroma = (w as usize).div_ceil(2).checked_mul((h as usize).div_ceil(2))?;
            pixels.checked_add(chroma.checked_mul(2)?)?
        };
        let slot = payload.checked_add(size_of::<Pixels>() + size_of::<OnceLock<Arc<Pixels>>>() + 128)?;
        let bytes = slot.checked_mul(unique)?.checked_add(slots.capacity() * size_of::<usize>() + size_of::<Self>() + 128)?;
        let admit = |cost: usize| {
            if cost > 32 << 20 || cx.free_memory().is_some_and(|free| cost as u64 > free / 8) {
                return None;
            }
            crate::reuse::Reservation::admit(cost, job.options.cache_budget)
        };
        // The even-padded RGB row takes at most the RGBA input stride.
        // Keep picture reuse available when both allocations won't fit.
        let packets = payload.checked_add(size_of::<Packet>() + size_of::<OnceLock<Arc<Packet>>>() + 128)?.checked_mul(unique)?;
        let (charge, packet_count) = if raw && let Some(charge) = bytes.checked_add(packets).and_then(admit) {
            (charge, unique)
        } else {
            (admit(bytes)?, 0)
        };
        let pictures = (0..unique).map(|_| OnceLock::new()).collect();
        let raw = (0..packet_count).map(|_| OnceLock::new()).collect();
        Some(Self { slots, pictures, raw, size: (w, h), hits: AtomicU64::new(0), _charge: charge })
    }

    pub(super) fn hits(&self) -> u64 {
        self.hits.load(Ordering::Relaxed)
    }

    /// A fallback draw or another pass must not borrow a stored raw packet,
    /// even when the requested presentation times are identical.
    pub(crate) fn raw_slots(&self, start: u64, frames: &[Arc<Pixels>]) -> Option<Vec<&OnceLock<Arc<Packet>>>> {
        let start = usize::try_from(start).ok()?;
        let slots = self.slots.get(start..start.checked_add(frames.len())?)?;
        slots
            .iter()
            .zip(frames)
            .map(|(&i, frame)| {
                let cell = self.raw.get(i)?;
                Arc::ptr_eq(self.pictures.get(i)?.get()?, frame).then_some(cell)
            })
            .collect()
    }

    fn fits(&self, picture: &Pixels, input: Input) -> bool {
        let (w, h) = self.size;
        match (picture, input) {
            (Pixels::Rgba(bytes), Input::Rgba8) => bytes.len() == w as usize * h as usize * 4 && bytes.capacity() == bytes.len(),
            (Pixels::Yuv420(mode, Frame420::Bits8(p)), Input::Yuv420(to)) => {
                *mode == to && p.fits(w, h) && [&p.y, &p.u, &p.v].iter().all(|v| v.capacity() == v.len())
            }
            _ => false,
        }
    }

    pub(crate) async fn batch(&self, cx: &Cx<'_>, ks: &[u64], size: (Channels, u32, u32), input: Input) -> Option<Vec<Arc<Pixels>>> {
        let ready = || cx.sound() && !cx.job.options.stop.is_some_and(|s| s.load(Ordering::Acquire));
        let matches = match (cx.job.output.format, input) {
            (OutputFormat::Uncompressed, Input::Rgba8) => true,
            (OutputFormat::H264, Input::Yuv420(to)) => to == Yuv420::default(),
            _ => false,
        };
        if !matches || size != (Channels::Rgb, self.size.0, self.size.1) || !ready() {
            return None;
        }
        let slot = |k| self.slots.get(usize::try_from(k).ok()?).copied();
        let mut missing = Vec::new();
        let mut seen = [false; LIMIT];
        for &k in ks {
            let i = slot(k)?;
            if self.pictures.get(i)?.get().is_none() && !seen[i] {
                seen[i] = true;
                missing.push(k);
            }
        }
        let reused = ks.len() - missing.len();
        if !missing.is_empty() {
            // A sparse list has no preceding damage reference. Use the real
            // packer, with a private tail, and never hold a lock across await.
            let drawn = cx.movie_frames(cx.comp()?, missing.clone(), &Held::new(), size, input).await;
            if drawn.len() != missing.len() || !ready() || drawn.iter().any(|p| !self.fits(p, input)) {
                return None;
            }
            for (k, picture) in missing.into_iter().zip(drawn) {
                let _ = self.pictures.get(slot(k)?)?.set(picture);
            }
        }
        let out = ks.iter().map(|&k| self.pictures.get(slot(k)?)?.get().cloned()).collect::<Option<Vec<_>>>()?;
        self.hits.fetch_add(reused as u64, Ordering::Relaxed);
        Some(out)
    }
}
