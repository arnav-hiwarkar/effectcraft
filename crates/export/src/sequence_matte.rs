//! Reuse a compressed matte even when every RGB frame moves. Only a fresh
//! render can seed it. Skipped files and disk cache hits never reach this
//! code. Concurrent encoders can proceed without waiting for the seed.

use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use effectcraft_render::memory::MemoryHolder;
use rayon::prelude::*;

use crate::{Channels, Cx, ExportError, Image, OutputFormat, Result, StillOutput, reuse::Reservation, write_samples};

enum Coverage {
    Gray(Vec<u8>),
    Float(Vec<u32>),
}

pub(crate) fn coverage8(p: &[f32; 4]) -> u8 {
    (p[3].clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

pub(crate) struct Matte {
    size: (u32, u32),
    pixels: usize,
    gray8: Option<StillOutput>,
    claimed: AtomicBool,
    seed: OnceLock<(Coverage, Vec<u8>)>,
    _reservation: Arc<dyn MemoryHolder>,
}

impl Matte {
    pub(super) fn new(cx: &Cx, output: StillOutput, total: u64) -> Option<Self> {
        if cfg!(target_arch = "wasm32")
            || total < 2
            || output.channels != Channels::Alpha
            || !matches!(
                output.format,
                OutputFormat::PngSequence | OutputFormat::PngLibdeflateSequence | OutputFormat::JxlSequence | OutputFormat::QoiSequence | OutputFormat::ExrSequence
            )
            || cx.sink.is_some()
            || cx.options.staged_timeline
            || !crate::switch::Exact::MatteReuse.on()
        {
            return None;
        }
        let gray8 = (output.format != OutputFormat::ExrSequence && cx.output.output_bits() == 8).then_some(output);
        Self::admit(output.size, gray8, cx.options.cache_budget, cx.free_memory())
    }

    fn admit(size: (u32, u32), gray8: Option<StillOutput>, budget: Option<usize>, free: Option<u64>) -> Option<Self> {
        // The comparison plane costs one byte for gray8 or four for deep
        // output. Reserve another four per pixel for the compressed file.
        let pixels = (size.0 as usize).checked_mul(size.1 as usize)?;
        let limit = pixels.checked_mul(if gray8.is_some() { 5 } else { 8 })?;
        if limit > 64 << 20 || free.is_some_and(|bytes| limit as u64 > bytes / 2) {
            return None;
        }
        let reservation = Reservation::admit(limit, budget)?;
        Some(Self { size, pixels, gray8, claimed: AtomicBool::new(false), seed: OnceLock::new(), _reservation: reservation })
    }

    // Only the claimant publishes. OnceLock synchronizes readers. A file
    // larger than the reservation remains an ordinary one-shot encode.
    fn publish(&self, coverage: Coverage, data: Vec<u8>) -> Cow<'_, [u8]> {
        if data.capacity() > self.pixels * 4 {
            return Cow::Owned(data);
        }
        let (_, file) = self.seed.get_or_init(|| (coverage, data));
        Cow::Borrowed(file)
    }

    /// A partial CPU draw is already packed by `Pack::Alpha` as `[v, v, v, 255]`.
    /// Its fourth component is always opaque, even over transparent holes.
    pub fn packed(&self, px: &[u8], hits: &AtomicU64) -> Result<Cow<'_, [u8]>> {
        let output = self.gray8.ok_or_else(|| ExportError::Encode("packed matte requires 8-bit samples".into()))?;
        if px.len() != self.pixels * 4 {
            return Err(ExportError::Encode("incorrect packed matte size".into()));
        }
        self.gray(px.as_chunks::<4>().0, |p| p[0], output, hits)
    }

    // Full renders and partial CPU draws can alternate when Auto settles.
    // Compare in the delivered sample domain, including the final odd pixel.
    fn gray<T: Sync>(&self, pixels: &[T], sample: impl Fn(&T) -> u8 + Sync, output: StillOutput, hits: &AtomicU64) -> Result<Cow<'_, [u8]>> {
        let rows = || pixels.par_iter().with_min_len(16 * 1024);
        if let Some((Coverage::Gray(alpha), file)) = self.seed.get()
            && rows().zip(alpha).all(|(pixel, &value)| sample(pixel) == value)
        {
            hits.fetch_add(1, Ordering::Relaxed);
            return Ok(Cow::Borrowed(file));
        }
        let alpha: Vec<u8> = rows().map(&sample).collect();
        // Only a miss needs QOI's three identical RGB components. The
        // comparison always uses the single delivered coverage value.
        let mut file = std::io::Cursor::new(Vec::new());
        if output.format == OutputFormat::QoiSequence {
            let rgb: Vec<[u8; 3]> = alpha.par_iter().with_min_len(16 * 1024).map(|&v| [v; 3]).collect();
            write_samples(&mut file, rgb.as_flattened(), image::ExtendedColorType::Rgb8, output)?;
        } else {
            write_samples(&mut file, &alpha, image::ExtendedColorType::L8, output)?;
        }
        let data = file.into_inner();
        if alpha.capacity() <= self.pixels && self.seed.get().is_none() && !self.claimed.swap(true, Ordering::Relaxed) {
            return Ok(self.publish(Coverage::Gray(alpha), data));
        }
        Ok(Cow::Owned(data))
    }

    /// Full float bits preserve signed zero and sub-8-bit changes for deep
    /// stills. The output module and colour settings are fixed for this job.
    pub fn encode(&self, img: Image, hits: &AtomicU64, encode: impl FnOnce(Image) -> Result<Vec<u8>>) -> Result<Cow<'_, [u8]>> {
        if (img.width, img.height) != self.size || img.data.len() != self.pixels {
            return encode(img).map(Cow::Owned);
        }
        if let Some(output) = self.gray8 {
            return self.gray(&img.data, coverage8, output, hits);
        }
        if let Some((Coverage::Float(alpha), file)) = self.seed.get() {
            if img.data.par_iter().with_min_len(16 * 1024).zip(alpha).all(|(pixel, bits)| pixel[3].to_bits() == *bits) {
                hits.fetch_add(1, Ordering::Relaxed);
                return Ok(Cow::Borrowed(file));
            }
        } else if !self.claimed.swap(true, Ordering::Relaxed) {
            let mut alpha = Vec::new();
            if alpha.try_reserve_exact(self.pixels).is_ok() && alpha.capacity() <= self.pixels {
                alpha.extend(img.data.iter().map(|p| p[3].to_bits()));
                return Ok(self.publish(Coverage::Float(alpha), encode(img)?));
            }
        }
        encode(img).map(Cow::Owned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matte_output(format: OutputFormat, size: (u32, u32)) -> StillOutput {
        StillOutput { format, size, channels: Channels::Alpha, quality: 100, png: Default::default(), parallel: true }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn matte_hits_preserve_the_selected_lossless_writer() -> Result<()> {
        let size = (257, 133);
        let mut img = Image::new(size.0, size.1);
        img.data.fill([0.0, 0.0, 0.0, 0.5]);
        let original = img.packed(effectcraft_raster::Pack::Alpha);
        for format in [OutputFormat::PngLibdeflateSequence, OutputFormat::JxlSequence, OutputFormat::QoiSequence] {
            let output = matte_output(format, size);
            let cache = Matte::admit(size, Some(output), None, None).unwrap();
            let hits = AtomicU64::new(0);
            let regular = |px: &[u8]| -> Result<Vec<u8>> {
                let mut file = std::io::Cursor::new(Vec::new());
                crate::write_pixels(&mut file, px, output)?;
                Ok(file.into_inner())
            };
            let expected = regular(&original)?;
            assert_eq!(&*cache.packed(&original, &hits)?, expected.as_slice());
            let mut next = img.clone();
            next.data.fill([0.4, 0.1, 0.2, 0.5]);
            assert_eq!(&*cache.encode(next.clone(), &hits, |_| panic!("unexpected deep encode"))?, expected.as_slice());
            next.data.last_mut().unwrap()[3] = 1.0;
            let changed = regular(&next.packed(effectcraft_raster::Pack::Alpha))?;
            assert_ne!(changed, expected);
            assert_eq!(&*cache.encode(next, &hits, |_| panic!("unexpected deep encode"))?, changed.as_slice());
            assert_eq!(hits.load(Ordering::Relaxed), 1);
        }
        Ok(())
    }

    #[test]
    fn png8_shares_final_gray_samples_across_full_and_partial_draws() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let size = (257, 133);
        let mut img = Image::new(size.0, size.1);
        for (i, p) in img.data.iter_mut().enumerate() {
            *p = [2.0, 0.5, 1.0, (i % 1024) as f32 / 1023.0];
        }
        img.data[0][3] = f32::NAN;
        img.data[1][3] = -1.0;
        img.data[2][3] = 2.0;
        let packed = img.packed(effectcraft_raster::Pack::Alpha);
        let expected: Vec<u8> = packed.as_chunks::<4>().0.iter().map(|p| p[0]).collect();
        // A different float with the same final gray code.
        img.data[0][3] = 0.001;
        for first_packed in [true, false] {
            let cache = Matte::admit(size, Some(matte_output(OutputFormat::PngSequence, size)), None, None).unwrap();
            let hits = AtomicU64::new(0);
            let full = || cache.encode(img.clone(), &hits, |_| panic!("unexpected fallback"));
            let part = || cache.packed(&packed, &hits);
            let first = if first_packed { part()? } else { full()? };
            let second = if first_packed { full()? } else { part()? };
            assert_eq!(image::load_from_memory(&first)?.into_luma8().as_raw(), &expected);
            assert_eq!(first, second);
            let mut changed = packed.clone();
            let replacement = 255 - expected.last().copied().unwrap();
            changed.last_chunk_mut::<4>().unwrap()[..3].fill(replacement);
            let different = cache.packed(&changed, &hits)?;
            assert_ne!(first, different);
            assert_eq!(image::load_from_memory(&different)?.into_luma8().as_raw().last(), Some(&replacement));
            assert_eq!(hits.load(Ordering::Relaxed), 1);
            assert!(cache.packed(&packed[1..], &hits).is_err());
        }
        Ok(())
    }

    #[test]
    fn equal_alpha_ignores_rgb_but_checks_the_last_float_and_geometry() -> Result<()> {
        let size = (257, 133);
        let cache = Matte::admit(size, None, None, None).unwrap();
        let hits = AtomicU64::new(0);
        let mut img = Image::new(size.0, size.1);
        for (i, p) in img.data.iter_mut().enumerate() {
            p[3] = (i % 1024) as f32 / 1023.0;
        }
        let original = img.clone();
        let encode = |img: Image| Ok(img.data.last().unwrap()[3].to_ne_bytes().to_vec());
        let reference = cache.encode(img.clone(), &hits, encode)?;
        img.data[0][0] = 2.0;
        assert_eq!(cache.encode(img.clone(), &hits, |_| panic!("encoded an identical matte"))?, reference);
        let last = &mut img.data.last_mut().unwrap()[3];
        *last = last.next_up();
        assert_ne!(cache.encode(img, &hits, encode)?, reference);
        let mut swapped = original;
        std::mem::swap(&mut swapped.width, &mut swapped.height);
        assert!(matches!(cache.encode(swapped, &hits, encode)?, Cow::Owned(_)));
        assert_eq!(hits.load(Ordering::Relaxed), 1);
        Ok(())
    }

    #[test]
    fn budget_refusal_failed_seed_and_oversized_files_never_replay() -> Result<()> {
        let size = (5, 3);
        assert!(Matte::admit(size, None, Some(1), None).is_none());
        assert!(Matte::admit(size, None, None, Some(1)).is_none());
        let hits = AtomicU64::new(0);
        let frame = || Image::new(size.0, size.1);
        for fail in [true, false] {
            let cache = Matte::admit(size, None, None, None).unwrap();
            let seed = cache.encode(frame(), &hits, |_| if fail { Err(crate::ExportError::Cancelled) } else { Ok(vec![1; 500]) });
            assert_eq!(seed.is_err(), fail);
            assert_eq!(cache.encode(frame(), &hits, |_| Ok(vec![2]))?.as_ref(), &[2]);
        }
        assert_eq!(hits.load(Ordering::Relaxed), 0);
        Ok(())
    }
}
