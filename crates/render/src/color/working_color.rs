//! Opt-in conversion of profiled, premultiplied RGB images to linear working frames.
//! No output transfer, display tone map or encoder selection happens here.

use crate::disk_cache::FrameF16;
pub use craft_color::HdrMetadata;
use effectcraft_color::{ColorSpace, Conversion};
use effectcraft_effects::Lut;
use effectcraft_raster::Image;
use half::f16;
use rayon::prelude::*;

#[derive(Debug, PartialEq, Eq)]
pub enum ColorError {
    UnexpectedHdrMetadata,
    InvalidMasteringRange,
    InvalidContentLight,
    InvalidCube,
    InvalidDimensions,
    InvalidPixel,
}

/// Stream metadata uses zero for unknown peaks. Compare only known values.
/// Content peaks may exceed the mastering display's peak.
fn validate_hdr(source: ColorSpace, data: HdrMetadata) -> Result<(), ColorError> {
    if !source.is_hdr() && data != HdrMetadata::default() {
        return Err(ColorError::UnexpectedHdrMetadata);
    }
    let valid = |n: f32| (0.0..=10_000.0).contains(&n);
    let min = data.mastering_min_nits.unwrap_or_default();
    let max = data.mastering_max_nits.unwrap_or_default();
    if !valid(min) || !valid(max) || (max > 0.0 && min >= max) {
        return Err(ColorError::InvalidMasteringRange);
    }
    let peak = data.max_cll.unwrap_or_default();
    let average = data.max_fall.unwrap_or_default();
    if !valid(peak) || !valid(average) || (peak > 0.0 && average > peak) {
        return Err(ColorError::InvalidContentLight);
    }
    Ok(())
}

/// Reusable per source profile, working gamut and linear LUT. Rebuild when any
/// of these or the source HDR metadata changes.
pub struct WorkingPlan<'a> {
    conversion: Option<Conversion>,
    cube: Option<&'a Lut>,
}

impl<'a> WorkingPlan<'a> {
    /// Input uses the source profile's native curve. The working profile specifies
    /// primaries only. The optional cube operates on straight linear working RGB.
    /// Sampling clamps to the cube domain, so use a domain covering the desired highlights.
    pub fn new(source: ColorSpace, working: ColorSpace, metadata: HdrMetadata, cube: Option<&'a Lut>) -> Result<Self, ColorError> {
        validate_hdr(source, metadata)?;
        if let Some(lut) = cube {
            // Lut's fields are public. Check once before the sampler indexes the lattice.
            if !(2..=256).contains(&lut.n3)
                || lut.d3.len() != lut.n3.pow(3)
                || lut.n1 == 1
                || lut.n1 > 65_536
                || lut.d1.len() != lut.n1
                || (0..3).any(|i| {
                    let span = lut.dmax[i] - lut.dmin[i];
                    !span.is_finite() || span < 1e-9
                })
                || lut.d1.iter().chain(&lut.d3).flatten().any(|v| !v.is_finite())
            {
                return Err(ColorError::InvalidCube);
            }
        }
        Ok(Self { conversion: Conversion::new(source, false, working, true), cube })
    }

    /// Pack directly into the renderer's premultiplied half-bit layout. A bad pixel
    /// fails the entire frame, so no partial buffer can enter the cache.
    pub fn convert(&self, image: &Image) -> Result<FrameF16, ColorError> {
        let (width, height) = (image.width, image.height);
        if image.data.is_empty() || (width as usize).checked_mul(height as usize) != Some(image.data.len()) {
            return Err(ColorError::InvalidDimensions);
        }
        let mut rgba = vec![0; image.data.len() * 4];
        rgba.par_chunks_exact_mut(4).zip(&image.data).try_for_each(|(dst, &[r, g, b, a])| {
            if !(0.0..=1.0).contains(&a) || ![r, g, b].into_iter().all(f32::is_finite) {
                return Err(ColorError::InvalidPixel);
            }
            if a == 0.0 {
                return if [r, g, b] == [0.0; 3] { Ok(()) } else { Err(ColorError::InvalidPixel) };
            }
            let mut rgb = [r / a, g / a, b / a];
            if let Some(c) = &self.conversion {
                rgb = c.apply(rgb);
            }
            if !rgb.into_iter().all(f32::is_finite) {
                return Err(ColorError::InvalidPixel);
            }
            if let Some(lut) = self.cube {
                rgb = lut.apply(rgb);
            }
            let px = [rgb[0] * a, rgb[1] * a, rgb[2] * a, a].map(f16::from_f32);
            if !px.into_iter().all(f16::is_finite) || px[3] == f16::ZERO {
                return Err(ColorError::InvalidPixel);
            }
            dst.copy_from_slice(&px.map(f16::to_bits));
            Ok(())
        })?;
        Ok(FrameF16 { width, height, rgba })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ColorSpace::*;

    #[test]
    fn hdr_highlights_stay_linear_and_premultiplied() -> Result<(), ColorError> {
        for source in [Rec2100Pq, Rec2100Hlg] {
            let metadata = HdrMetadata { mastering_min_nits: Some(0.005), mastering_max_nits: Some(1000.0), max_cll: Some(1500.0), max_fall: Some(400.0) };
            let plan = WorkingPlan::new(source, Rec2020, metadata, None)?;
            let image = Image::filled(1, 1, [source.encode(4.0) * 0.5, source.encode(1.0) * 0.5, 0.0, 0.5]);
            let frame = plan.convert(&image)?;
            assert_eq!(frame.rgba, [2.0, 0.5, 0.0, 0.5].map(|v| f16::from_f32(v).to_bits()));
        }
        Ok(())
    }

    #[test]
    fn gamut_conversion_keeps_out_of_range_values() -> Result<(), ColorError> {
        let plan = WorkingPlan::new(DisplayP3, Srgb, HdrMetadata::default(), None)?;
        let frame = plan.convert(&Image::filled(1, 1, [1.0, 0.0, 0.0, 1.0]))?;
        assert!(f16::from_bits(frame.rgba[0]) > f16::ONE);
        assert!(f16::from_bits(frame.rgba[1]) < f16::ZERO);
        Ok(())
    }

    #[test]
    fn tetrahedral_cube_uses_straight_linear_rgb_in_all_six_regions() -> Result<(), ColorError> {
        // Pairwise products on binary corners interpolate to pairwise minima
        // under tetrahedral sampling. Trilinear would give products instead.
        let mut cube = Lut {
            n1: 0,
            d1: vec![],
            n3: 2,
            dmin: [0.0; 3],
            dmax: [1.0; 3],
            d3: (0..8)
                .map(|i| {
                    let [r, g, b] = [1, 2, 4].map(|bit| (i & bit != 0) as u8 as f32);
                    [r * g, g * b, b * r]
                })
                .collect(),
        };
        let plan = WorkingPlan::new(Srgb, Srgb, HdrMetadata::default(), Some(&cube))?;
        let [x, y, z] = [0.25_f32, 0.5, 0.75];
        for [r, g, b] in [[x, y, z], [x, z, y], [y, x, z], [y, z, x], [z, x, y], [z, y, x], [x, x, z], [1.0; 3]] {
            let [er, eg, eb] = [r, g, b].map(|v| Srgb.encode(v) * 0.5);
            let frame = plan.convert(&Image::filled(1, 1, [er, eg, eb, 0.5]))?;
            assert_eq!(frame.rgba, [r.min(g), g.min(b), b.min(r), 1.0].map(|v| f16::from_f32(v * 0.5).to_bits()));
        }
        cube.d3.pop();
        assert!(matches!(WorkingPlan::new(Srgb, Srgb, HdrMetadata::default(), Some(&cube)), Err(ColorError::InvalidCube)));
        Ok(())
    }

    #[test]
    fn inconsistent_source_metadata_fails_preflight() {
        let check = |source, data| WorkingPlan::new(source, Rec2020, data, None).err();
        let unknown = HdrMetadata { max_cll: Some(0.0), max_fall: Some(200.0), ..Default::default() };
        assert_eq!(check(Rec709, unknown), Some(ColorError::UnexpectedHdrMetadata));
        assert_eq!(check(Rec2100Pq, unknown), None);
        for [min, max] in [[f32::NAN, 1000.0], [0.0, f32::INFINITY], [-1.0, 100.0], [5.0, 5.0], [0.0, 10001.0]] {
            let data = HdrMetadata { mastering_min_nits: Some(min), mastering_max_nits: Some(max), ..Default::default() };
            assert_eq!(check(Rec2100Pq, data), Some(ColorError::InvalidMasteringRange));
        }
        for [peak, average] in [[500.0, 501.0], [500.0, f32::NAN], [10001.0, 100.0]] {
            let data = HdrMetadata { max_cll: Some(peak), max_fall: Some(average), ..Default::default() };
            assert_eq!(check(Rec2100Hlg, data), Some(ColorError::InvalidContentLight));
        }
    }

    #[test]
    fn rejects_truncated_or_unrepresentable_frames() -> Result<(), ColorError> {
        let plan = WorkingPlan::new(AcesCg, AcesCg, HdrMetadata::default(), None)?;
        let mut image = Image::new(2, 1);
        assert_eq!(plan.convert(&image)?.rgba, [0; 8]);
        for bad in [[1.0, 0.0, 0.0, 0.0], [f32::NAN, 0.0, 0.0, 0.0], [70000.0, 0.0, 0.0, 1.0], [0.0, 0.0, 0.0, 1.1]] {
            image.data[1] = bad;
            assert_eq!(plan.convert(&image), Err(ColorError::InvalidPixel));
        }
        image.data.pop();
        assert_eq!(plan.convert(&image), Err(ColorError::InvalidDimensions));
        Ok(())
    }
}
