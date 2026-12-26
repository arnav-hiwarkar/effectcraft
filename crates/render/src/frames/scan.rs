//! DPX and Cineon film scans. A single mix owns its transfer table, so
//! parallel jobs and changed settings never share curve state.

use super::{Arc, Footage, Image, map_image};
use effectcraft_project::CineonSettings;
use effectcraft_raster::Px;
use rayon::prelude::*;
use std::sync::OnceLock;

const CODES: usize = 1 << 16;
const STEP: f32 = 1.0 / 65535.0;

pub(crate) struct Scan {
    settings: CineonSettings,
    table: OnceLock<Vec<f32>>,
}

impl Scan {
    pub(crate) fn new(f: &Footage) -> Option<Self> {
        f.cineon_applies().then(|| Self { settings: f.cineon, table: OnceLock::new() })
    }

    // The media decoder widens codes to u16, then multiplies by STEP.
    // Never round arbitrary provider samples onto this grid.
    fn code(v: f32) -> Option<usize> {
        let i = (v * 65535.0 + 0.5) as u16;
        ((f32::from(i) * STEP).to_bits() == v.to_bits()).then_some(usize::from(i))
    }

    fn codes([r, g, b, a]: Px) -> Option<[usize; 3]> {
        if a != 1.0 {
            return None;
        }
        Some([Self::code(r)?, Self::code(g)?, Self::code(b)?])
    }

    fn table_for(&self, img: &Image) -> Option<&[f32]> {
        if let Some(table) = self.table.get() {
            return Some(table);
        }
        // This probe decides only whether to spend 256 KiB on the table.
        // Every pixel still has to qualify, including the last one.
        let n = img.data.len();
        if n < CODES * 4 || img.data.iter().step_by(n / 32).take(32).filter(|&&p| Self::codes(p).is_some()).count() < 24 {
            return None;
        }
        Some(self.table.get_or_init(|| {
            (0..CODES).into_par_iter().with_min_len(2048).map(|i| self.settings.convert(i as f32 * STEP)).collect()
        }))
    }

    fn pixel(&self, p: Px, table: Option<&[f32]>) -> Px {
        if let Some(values) = table
            && let Some([r, g, b]) = Self::codes(p)
        {
            return [values[r], values[g], values[b], 1.0];
        }
        let a = p[3];
        let c = if a > 1e-6 { [p[0] / a, p[1] / a, p[2] / a] } else { [0.0; 3] }.map(|v| self.settings.convert(v));
        [c[0] * a, c[1] * a, c[2] * a, a]
    }

    pub(crate) fn frame(&self, img: Arc<Image>) -> Arc<Image> {
        let table = self.table_for(&img);
        Arc::new(map_image(img, |p| self.pixel(p, table)))
    }

    /// Convert each source before weighting, without a second full image.
    pub(crate) fn accumulate(&self, sum: &mut Image, img: &Image, weight: f32) {
        let table = self.table_for(img);
        sum.data.par_iter_mut().zip(&img.data).with_min_len(4096).for_each(|(dst, &p)| {
            for (c, v) in dst.iter_mut().zip(self.pixel(p, table)) {
                *c += v * weight;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(p: Px, cs: CineonSettings) -> Px {
        let a = p[3];
        let straight = if a > 1e-6 { [p[0] / a, p[1] / a, p[2] / a] } else { [0.0; 3] };
        let [r, g, b] = straight.map(|v| cs.convert(v) * a);
        [r, g, b, a]
    }

    fn footage() -> Footage {
        Footage { path: "synthetic.dpx".into(), cineon: CineonSettings { log_conversion: true, ..Default::default() }, ..Default::default() }
    }

    #[test]
    fn exact_codes_and_late_exceptions_match_direct_conversion_without_touching_the_decode_cache() {
        let f = footage();
        let scan = Scan::new(&f).unwrap();
        let mut input = Image::new(513, 513);
        for (i, p) in input.data.iter_mut().enumerate() {
            let x = f32::from(i as u16) * STEP;
            *p = [x, x, x, 1.0];
        }
        let near = (31750.0 * STEP).next_up();
        assert!(Scan::code(near).is_none());
        let tail = [
            [near, -0.0, 1.5, 1.0],
            [0.2, 0.3, 0.1, 0.5],
            [1.0, 0.7, 0.3, 1e-7],
            [f32::NAN, f32::INFINITY, -0.4, 1.0],
            [0.5, 0.5, 0.5, 0.0],
        ];
        let start = input.data.len() - tail.len();
        input.data[start..].copy_from_slice(&tail);
        let shared = Arc::new(input);
        let result = scan.frame(shared.clone());
        assert!(scan.table.get().is_some(), "exercise the table and scalar exceptions together");
        assert_ne!(result.data.as_ptr(), shared.data.as_ptr());
        for (i, (&src, got)) in shared.data.iter().zip(&result.data).enumerate() {
            if i < start {
                assert_eq!(src, [f32::from(i as u16) * STEP, f32::from(i as u16) * STEP, f32::from(i as u16) * STEP, 1.0]);
            }
            assert_eq!(got.map(f32::to_bits), reference(src, f.cineon).map(f32::to_bits), "pixel {i}");
        }
        let mut sum = Image::filled(513, 513, [0.17; 4]);
        for weight in [0.125, 0.37] {
            scan.accumulate(&mut sum, &shared, weight);
        }
        for (p, got) in result.data.iter().zip(sum.data) {
            assert_eq!(got.map(f32::to_bits), p.map(|v| (0.17 + v * 0.125 + v * 0.37).to_bits()));
        }
    }

    #[test]
    fn private_pixels_move_and_settings_do_not_leak_across_reads() {
        let mut f = footage();
        let p = [0.3, 0.4, 0.5, 1.0];
        let read = |f: &Footage| {
            let input = Arc::new(Image::filled(3, 1, p));
            let before = input.data.as_ptr();
            let result = super::super::cineon_frame(input, f);
            assert_eq!(result.data.as_ptr(), before);
            assert_eq!(result.data[0], reference(p, f.cineon));
            result.data[0]
        };
        let first = read(&f);
        f.cineon.gamma = 0.83;
        assert_ne!(read(&f), first);
    }
}
