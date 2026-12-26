//! Reuse a compressed matte even when every RGB frame moves. Only frame zero
//! can publish. Workers that get there first encode normally, without waiting
//! for another Rayon task. Every picture is still rendered and checked.

use std::borrow::Cow;
use std::sync::{Arc, OnceLock};

use effectcraft_render::memory::MemoryHolder;
use rayon::prelude::*;

use crate::{Channels, Cx, Image, OutputFormat, Result, reuse::Reservation};

pub(crate) struct Matte {
    size: (u32, u32),
    limit: usize,
    seed: OnceLock<(Vec<u32>, Vec<u8>)>,
    _reservation: Arc<dyn MemoryHolder>,
}

impl Matte {
    pub fn new(cx: &Cx, size: (u32, u32), total: u64) -> Option<Self> {
        if cfg!(target_arch = "wasm32")
            || total < 2
            || cx.output.channels != Channels::Alpha
            || !matches!(cx.output.format, OutputFormat::PngSequence | OutputFormat::ExrSequence)
            || cx.sink.is_some()
            || cx.options.kept.is_some()
            || cx.options.staged_timeline
            || std::env::var_os("EFFECTCRAFT_SEQUENCE_MATTE_REUSE").is_none_or(|v| v != "1")
        {
            return None;
        }
        Self::admit(size, cx.options.cache_budget, cx.free_memory())
    }

    fn admit(size: (u32, u32), budget: Option<usize>, free: Option<u64>) -> Option<Self> {
        // Reserve at most one u32 per pixel for each of the witness and
        // compressed file. Larger files remain ordinary one-shot encodes.
        let limit = (size.0 as usize).checked_mul(size.1 as usize)?.checked_mul(8)?;
        if limit > 64 << 20 || free.is_some_and(|bytes| limit as u64 > bytes / 2) {
            return None;
        }
        let reservation = Reservation::admit(limit, budget)?;
        Some(Self { size, limit, seed: OnceLock::new(), _reservation: reservation })
    }

    /// The output module, dimensions, chromaticities and PNG effort are fixed
    /// for the job. Full float bits are sufficient for every depth, including
    /// signed zero and sub-8-bit changes. A false miss costs one encode.
    pub fn encode<'a>(
        &'a self,
        k: u64,
        img: Image,
        hits: &std::sync::atomic::AtomicU64,
        encode: impl FnOnce(Image) -> Result<Vec<u8>>,
    ) -> Result<Cow<'a, [u8]>> {
        if (img.width, img.height) != self.size || img.data.len() != self.limit / 8 {
            return encode(img).map(Cow::Owned);
        }
        if let Some((alpha, file)) = self.seed.get() {
            if img.data.par_iter().with_min_len(16 * 1024).zip(alpha).all(|(pixel, bits)| pixel[3].to_bits() == *bits) {
                hits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return Ok(Cow::Borrowed(file));
            }
        } else if k == 0 {
            let mut alpha = Vec::new();
            if alpha.try_reserve_exact(img.data.len()).is_ok() && alpha.capacity() <= self.limit / 8 {
                alpha.extend(img.data.iter().map(|p| p[3].to_bits()));
                let data = encode(img)?;
                if data.capacity() <= self.limit / 2 {
                    // Only k == 0 may initialize this cell, after successful encoding.
                    let (_, file) = self.seed.get_or_init(|| (alpha, data));
                    return Ok(Cow::Borrowed(file));
                }
                return Ok(Cow::Owned(data));
            }
        }
        encode(img).map(Cow::Owned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn equal_alpha_ignores_rgb_but_checks_the_last_float_and_geometry() -> Result<()> {
        let size = (257, 133);
        let cache = Matte::admit(size, None, None).unwrap();
        let hits = AtomicU64::new(0);
        let mut img = Image::new(size.0, size.1);
        for (i, p) in img.data.iter_mut().enumerate() {
            p[3] = (i % 1024) as f32 / 1023.0;
        }
        let original = img.clone();
        let encode = |img: Image| Ok(img.data.last().unwrap()[3].to_ne_bytes().to_vec());
        let reference = cache.encode(0, img.clone(), &hits, encode)?;
        img.data[0][0] = 2.0;
        assert_eq!(cache.encode(1, img.clone(), &hits, |_| panic!("encoded an identical matte"))?, reference);
        let last = &mut img.data.last_mut().unwrap()[3];
        *last = last.next_up();
        assert_ne!(cache.encode(2, img, &hits, encode)?, reference);
        let mut swapped = original;
        std::mem::swap(&mut swapped.width, &mut swapped.height);
        assert!(matches!(cache.encode(3, swapped, &hits, encode)?, Cow::Owned(_)));
        assert_eq!(hits.load(Ordering::Relaxed), 1);
        Ok(())
    }

    #[test]
    fn budget_refusal_failed_seed_and_oversized_files_never_replay() -> Result<()> {
        let size = (5, 3);
        assert!(Matte::admit(size, Some(1), None).is_none());
        assert!(Matte::admit(size, None, Some(1)).is_none());
        let hits = AtomicU64::new(0);
        let frame = || Image::new(size.0, size.1);
        for fail in [true, false] {
            let cache = Matte::admit(size, None, None).unwrap();
            let seed = cache.encode(0, frame(), &hits, |_| if fail { Err(crate::ExportError::Cancelled) } else { Ok(vec![1; 500]) });
            assert_eq!(seed.is_err(), fail);
            assert_eq!(cache.encode(1, frame(), &hits, |_| Ok(vec![2]))?.as_ref(), &[2]);
        }
        assert_eq!(hits.load(Ordering::Relaxed), 0);
        Ok(())
    }
}
