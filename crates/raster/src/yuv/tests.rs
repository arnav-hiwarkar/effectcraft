use super::{Codes420, Frame420, Planes, Yuv420, rgba_to_yuv420, rgba_to_yuv420_bits, rgba_to_yuv420_mean, rgba_to_yuv420_pair, unit};

#[test]
fn split_reciprocal_matches_division_for_every_input_byte() {
    for x in 0..=255u8 {
        assert_eq!(unit(x).to_bits(), (f32::from(x) / 255.0).to_bits(), "byte {x}");
    }
}

// Independent reference. Divide each channel directly, sum differences in
// raster order, count only real pixels, and round after scaling to depth.
fn scalar(rgba: &[u8], w: usize, h: usize, scale: f32) -> Planes<u16> {
    let code = |x: f32| (x * scale).round() as u16;
    let mut p = Planes { y: vec![0; w * h], ..Planes::default() };
    for y in (0..h).step_by(2) {
        for x in (0..w).step_by(2) {
            let (mut cb, mut cr, mut n) = (0.0, 0.0, 0.0);
            for row in y..h.min(y + 2) {
                for col in x..w.min(x + 2) {
                    let i = row * w + col;
                    let [r, g, b] = [0, 1, 2].map(|c| f32::from(rgba[4 * i + c]) / 255.0);
                    let l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                    p.y[i] = code(16.0 + 219.0 * l);
                    cb += (b - l) / 1.8556;
                    cr += (r - l) / 1.5748;
                    n += 1.0;
                }
            }
            p.u.push(code(128.0 + 224.0 * cb / n));
            p.v.push(code(128.0 + 224.0 * cr / n));
        }
    }
    p
}

// VP9 uses the mean of four colours, including replicated edge samples. Keep
// this independent of the writer shared by the full, fitted and sparse paths.
fn scalar_mean(rgba: &[u8], w: usize, h: usize) -> Planes<u8> {
    let rgb = |x: usize, y: usize| {
        let i = 4 * (y.min(h - 1) * w + x.min(w - 1));
        [0, 1, 2].map(|c| f32::from(rgba[i + c]) / 255.0)
    };
    let luma = |[r, g, b]: [f32; 3]| 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let mut out = Planes::default();
    for y in 0..h {
        for x in 0..w {
            out.y.push((16.0 + 219.0 * luma(rgb(x, y))).round() as u8);
            if x.is_multiple_of(2) && y.is_multiple_of(2) {
                let mut m = [0.0; 3];
                for j in y..y + 2 {
                    for i in x..x + 2 {
                        let c = rgb(i, j);
                        for k in 0..3 {
                            m[k] += c[k] * 0.25;
                        }
                    }
                }
                let l = luma(m);
                out.u.push((128.0 + 224.0 * ((m[2] - l) / 1.8556)).round() as u8);
                out.v.push((128.0 + 224.0 * ((m[0] - l) / 1.5748)).round() as u8);
            }
        }
    }
    out
}

fn assert_fitted(img: &crate::Image, bg: [f32; 3], w: u32, h: u32) {
    let (iw, ih) = (img.width, img.height);
    for dither in [false, true] {
        let source = if dither { img.to_rgba8_over_dithered(bg) } else { img.to_rgba8_over(bg) };
        let mut fitted = vec![0; (w * h * 4) as usize];
        for y in 0..h.min(ih) {
            let n = (4 * w.min(iw)) as usize;
            fitted[(4 * y * w) as usize..][..n].copy_from_slice(&source[(4 * y * iw) as usize..][..n]);
        }
        let mean = Yuv420 { codes: Codes420::EightMean, dither };
        let expected = Frame420::Bits8(scalar_mean(&fitted, w as usize, h as usize));
        assert_eq!(mean.convert(&fitted, w as usize, h as usize), expected);
        assert_eq!(mean.over_movie_fitted(img, bg, w, h), Some(expected), "VP9 {iw}×{ih} to {w}×{h} {mean:?}");
        for codes in [Codes420::Eight, Codes420::Ten] {
            let mode = Yuv420 { codes, dither };
            let frame = mode.over_pairs_fitted(img, bg, w, h).expect("supported fitted frame");
            let widen = |plane: Vec<u8>| plane.into_iter().map(u16::from).collect::<Vec<_>>();
            let actual = match (codes, frame) {
                (Codes420::Eight, Frame420::Bits8(p)) => Planes { y: widen(p.y), u: widen(p.u), v: widen(p.v) },
                (Codes420::Ten, Frame420::Bits10(p)) => p,
                _ => panic!("wrong fitted output depth"),
            };
            let expected = scalar(&fitted, w as usize, h as usize, if codes == Codes420::Ten { 4.0 } else { 1.0 });
            assert_eq!(actual, expected, "{iw}×{ih} to {w}×{h} {mode:?}");
        }
    }
}

#[test]
fn constant_runs_preserve_both_rows_interior_alpha_edits_and_fractional_dither() {
    let mut img = crate::Image::new(320, 5);
    let bg = [1.0, 0.0, 0.0];
    let colours = [
        [166.0 / 255.0, 168.0 / 255.0, 0.0, 1.0],
        [0.0, 0.0, 1.0, 1.0],
        [0.0; 4],
        [0.5, 0.5, 0.5, 1.0],
        [0.0, 1.0, 0.0, 1.0],
    ];
    for (row, colour) in img.data.chunks_exact_mut(320).zip(colours) {
        row.fill(colour);
    }
    // Both endpoints still match. The edit affects only alpha on the lower
    // row. The grey band needs the hash even though every input pixel agrees.
    img.data[320 + 128 + 85][3] = 0.5;
    for (w, h) in [(320, 5), (319, 4), (384, 6)] {
        assert_fitted(&img, bg, w, h);
    }
}

#[test]
fn flat_uhd_rows_need_less_than_a_tenth_of_the_quantizations_of_edited_rows() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let mut img = crate::Image::filled(3840, 3, [0.0, 0.0, 1.0, 1.0]);
    let count = |img: &crate::Image| {
        let calls = AtomicUsize::new(0);
        let planes = super::over_pairs(img, [0.0; 3], true, (3840, 3), |x| {
            calls.fetch_add(1, Ordering::Relaxed);
            crate::whole(x + 0.5) as u8
        });
        let mode = Yuv420 { codes: Codes420::Eight, dither: true };
        assert_eq!(Frame420::Bits8(planes), mode.over(img, [0.0; 3]));
        calls.into_inner()
    };
    let flat = count(&img);
    for run in img.data.chunks_exact_mut(128) {
        run[83][0] = 1.0;
    }
    assert!(10 * flat < count(&img));
}

#[test]
fn repeating_float_bands_keep_both_rows_late_edits_and_the_single_last_row() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let pool = rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap();
    let (w, h) = (259usize, 97usize);
    let mut img = crate::Image::new(w as u32, h as u32);
    let bg = [0.7, 0.21, 0.02];
    for (y, row) in img.data.chunks_exact_mut(w).enumerate() {
        for (x, p) in row.iter_mut().enumerate() {
            *p = [x as f32 / 600.0, 0.13, (y % 2) as f32 * 0.6, 0.75];
        }
    }
    let count = |img: &crate::Image| {
        let calls = AtomicUsize::new(0);
        let result = pool.install(|| {
            super::over_pairs(img, bg, false, (w, h), |x| {
                calls.fetch_add(1, Ordering::Relaxed);
                crate::whole(x + 0.5) as u8
            })
        });
        assert_eq!(Frame420::Bits8(result), Yuv420::default().over(img, bg));
        calls.into_inner()
    };
    let repeated = count(&img);
    // A bottom-row alpha edit with matching endpoints, a boundary between
    // bands and a clipped final row. Check VP9, ten-bit and dither too.
    for (x, y) in [(w - 2, 9), (7, 32), (0, 95)] {
        img.data[y * w + x][3] = 0.5;
    }
    pool.install(|| assert_fitted(&img, bg, w as u32, h as u32));
    for (i, pair) in img.data.chunks_mut(2 * w).enumerate() {
        pair[0][0] = i as f32 / 100.0;
    }
    assert!(10 * repeated < count(&img));
}

#[test]
fn fitted_float_runs_match_scalar_with_black_padding_and_partial_cells() {
    let bg = [0.8, 0.23, 0.41];
    // The last real pixel can share a cell with black, or end the coded
    // picture. Exercise both cases after a full run and after a clipped row.
    for (iw, ih, w, h) in [(1, 1, 2u32, 2u32), (129, 3, 129, 3), (129, 3, 130, 4), (131, 5, 129, 2), (127, 3, 259, 5), (259, 3, 257, 1)] {
        let mut img = crate::Image::new(iw, ih);
        for (i, p) in img.data.iter_mut().enumerate() {
            let a = (i % 11) as f32 / 10.0;
            let r = (i % 173) as f32 / 172.0;
            *p = [r * a, (1.0 - r) * a, 1.2 * a, a];
        }
        if iw > 128 {
            img.data[127][3] = f32::NAN;
            img.data[128] = [0.0, 0.0, 1.0, 1.0];
        }
        assert_fitted(&img, bg, w, h);
    }
}

#[test]
fn fitted_runs_decline_incompatible_inputs_before_reading_or_allocating() {
    let mut img = crate::Image::new(3, 3);
    let bg = [0.0; 3];
    let mode = Yuv420::default();
    assert!(Yuv420::from(Codes420::EightMean).over_pairs_fitted(&img, bg, 4, 4).is_none());
    assert!(mode.over_pairs_fitted(&img, bg, 0, 1).is_none());
    assert!(mode.over_pairs_fitted(&img, bg, u32::MAX, u32::MAX).is_none());
    img.data.truncate(8);
    assert!(mode.over_pairs_fitted(&img, bg, 2, 2).is_none());
}

fn picture(w: usize, h: usize) -> Vec<u8> {
    let mut seed = 123456789u32;
    let mut rgba = Vec::with_capacity(4 * w * h);
    for y in 0..h {
        for x in 0..w {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let [r, g, b, a] = seed.to_le_bytes();
            let rgb = match (x / 2, y / 2) {
                (0, 0) => [166, 168, 0],
                (1, 0) => [127, 60, 56],
                (2, 0) => [77, 76, 0],
                // Generated counterexample: summing two horizontal Cb pairs
                // before combining rows flips the ten-bit rounding decision.
                (3, 0) => [[32, 248, 249], [30, 54, 76], [121, 20, 112], [70, 132, 29]][2 * y + x % 2],
                _ => [r, g, b],
            };
            rgba.extend_from_slice(&rgb);
            rgba.push(a);
        }
    }
    rgba
}

#[test]
fn planar_codes_match_scalar_on_ties_noise_and_incomplete_cells() {
    for (w, h) in [(1, 1), (1, 5), (15, 2), (16, 2), (17, 3), (30, 4), (34, 5), (128, 6), (1919, 7), (3840, 32)] {
        let rgba = picture(w, h);
        let mut bytes = Planes::default();
        rgba_to_yuv420(&rgba, w, h, &mut bytes.y, &mut bytes.u, &mut bytes.v);
        for bits in [8, 10] {
            let reference = scalar(&rgba, w, h, if bits == 8 { 1.0 } else { 4.0 });
            let mut p = Planes::default();
            rgba_to_yuv420_bits(&rgba, w, h, bits, &mut p.y, &mut p.u, &mut p.v);
            for (plane, got, want, byte) in [("Y", p.y, reference.y, &bytes.y), ("U", p.u, reference.u, &bytes.u), ("V", p.v, reference.v, &bytes.v)] {
                assert_eq!(got.len(), want.len());
                if bits == 8 {
                    assert_eq!(byte.len(), want.len());
                }
                for (i, expected) in want.into_iter().enumerate() {
                    assert_eq!(got[i], expected, "{w}x{h} {bits}-bit {plane}[{i}]");
                    if bits == 8 {
                        assert_eq!(u16::from(byte[i]), expected, "{w}x{h} byte {plane}[{i}]");
                    }
                }
            }
        }
    }
}

#[test]
fn converted_patch_preserves_neighbours_at_every_block_remainder() {
    for w in (2..=66).step_by(2) {
        let mut src = vec![0];
        src.extend(picture(w, 2));
        let expected = scalar(&src[1..], w, 2, 1.0);
        let stride = w + 9;
        let mut y = vec![0; 2 * stride];
        let (mut u, mut v) = (vec![0; stride / 2], vec![0; stride / 2]);
        rgba_to_yuv420_pair(&src[1..], &mut y[3..], stride, &mut u[1..], &mut v[1..]);
        for (actual, start, codes) in
            [(&y[..stride], 3, &expected.y[..w]), (&y[stride..], 3, &expected.y[w..]), (&u[..], 1, &expected.u[..]), (&v[..], 1, &expected.v[..])]
        {
            let mut want = vec![0; actual.len()];
            for (dst, &code) in want[start..].iter_mut().zip(codes) {
                *dst = code as u8;
            }
            assert_eq!(actual, want, "width {w}");
        }
    }
}

fn check_surface<const N: usize>(rgba: &[u8], w: usize, scale: f32, store: impl Fn(u16) -> [u8; N]) {
    let (top, bottom) = rgba.as_chunks::<4>().0.split_at(w);
    let mut y = vec![[0; N]; 2 * w + 2];
    let mut uv = vec![[0; N]; w + 2];
    let (yt, yb) = y[1..1 + 2 * w].split_at_mut(w);
    let code = |v| store(crate::whole(scale * v + 0.5) as u16);
    super::surface::rgba8_pair([top, bottom], [yt, yb], &mut uv[1..1 + w], code).unwrap();
    let reference = scalar(rgba, w, 2, scale);
    let expected_y: Vec<_> = reference.y.into_iter().map(&store).collect();
    let expected_uv: Vec<_> = reference.u.into_iter().zip(reference.v).flat_map(|(u, v)| [store(u), store(v)]).collect();
    assert_eq!(&y[1..1 + 2 * w], expected_y, "luma width {w}, scale {scale}");
    assert_eq!(&uv[1..1 + w], expected_uv, "chroma width {w}, scale {scale}");
}

#[test]
fn byte_surfaces_match_independent_codes_across_native_suffixes() {
    // Also put the four adversarial cells just after the first 16 columns.
    // Shift the source by one byte and the outputs by a whole sample.
    for w in (8..=50).step_by(2) {
        let mut src = vec![0];
        src.extend(picture(w, 2));
        let rgba = &mut src[1..];
        if w >= 24 {
            for row in rgba.chunks_exact_mut(w * 4) {
                row.copy_within(..32, 64);
            }
        }
        check_surface(rgba, w, 1.0, |v| [v as u8]);
        check_surface(rgba, w, 4.0, |v| (v << 6).to_le_bytes());

        let stride = w + 5;
        let mut y = vec![0; 2 * stride];
        let (mut u, mut v) = (vec![0; w / 2], vec![0; w / 2]);
        super::yuv420_row_pair_strided(rgba, &mut y[3..], stride, &mut u, &mut v, |x| crate::whole(4.0 * x + 0.5) as u16);
        let expected = scalar(rgba, w, 2, 4.0);
        let mut padded = vec![0; 2 * stride];
        for (row, values) in padded.chunks_exact_mut(stride).zip(expected.y.chunks_exact(w)) {
            row[3..3 + w].copy_from_slice(values);
        }
        assert_eq!((y, u, v), (padded, expected.u, expected.v), "width {w}");
    }
}

#[test]
fn mean_chroma_bands_match_individually_converted_pairs_and_odd_tail() {
    for w in [1, 17, 128] {
        let pair = picture(w, 2);
        let mut changed = pair.clone();
        // Only the final blue sample changes. A prefix comparison would
        // miss both this transition and the return to the original band.
        changed[8 * w - 2] ^= 255;
        let mut rgba = pair.repeat(31);
        rgba.extend(changed.repeat(27));
        rgba.extend(pair.repeat(37));
        rgba.extend_from_slice(&pair[..4 * w]);
        let mut expected = Planes::default();
        for rows in rgba.chunks(8 * w) {
            let part = rgba_to_yuv420_mean(rows, w, rows.len() / (4 * w));
            expected.y.extend(part.y);
            expected.u.extend(part.u);
            expected.v.extend(part.v);
        }
        assert_eq!(rgba_to_yuv420_mean(&rgba, w, rgba.len() / (4 * w)), expected);
    }
}

#[test]
fn repeated_planar_pairs_keep_both_rows_and_late_changes_at_both_depths() {
    let (w, h) = (258, 70);
    let mut rgba = picture(w, 2).repeat(h / 2);
    // A changed bottom-right pixel, a different top-left pixel at the
    // band boundary, a restored pair and an edit in the short last band.
    for (x, y) in [(w - 1, 9), (0, 32), (127, 67)] {
        rgba[4 * (y * w + x)] ^= 255;
    }
    for scale in [1.0, 4.0] {
        let expected = scalar(&rgba, w, h, scale);
        let mut actual = Planes { y: vec![0; w * h], u: vec![0; w * h / 4], v: vec![0; w * h / 4] };
        // Exercise reuse even when many workers would split this small picture.
        let code = |x: f32| crate::whole(scale * x + 0.5) as u16;
        super::convert_band(&rgba, w, [&mut actual.y, &mut actual.u, &mut actual.v], &code);
        assert_eq!(actual, expected);
    }
    let mut bytes = Planes::default();
    rgba_to_yuv420(&rgba, w, h, &mut bytes.y, &mut bytes.u, &mut bytes.v);
    let expected = scalar(&rgba, w, h, 1.0);
    for (got, plane) in [(bytes.y, expected.y), (bytes.u, expected.u), (bytes.v, expected.v)] {
        assert!(got.into_iter().map(u16::from).eq(plane));
    }
}
