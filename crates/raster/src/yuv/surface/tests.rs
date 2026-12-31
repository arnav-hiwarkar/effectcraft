mod strip;

use super::{Colour, Format, Plane, Surface, WriteError};
use crate::Image;
use crate::yuv::{Codes420, Frame420, Planes, UNIT8, Yuv420, rgba_to_yuv420_bits};

const POISON: u8 = 0xa5;

fn active(bytes: &[u8], stride: usize, width: usize, rows: usize) -> Vec<u8> {
    let (picture, extra) = bytes.split_at(stride * rows);
    assert!(extra.iter().all(|&b| b == POISON));
    let mut samples = Vec::new();
    for row in picture.chunks_exact(stride) {
        assert!(row[width..].iter().all(|&b| b == POISON));
        samples.extend_from_slice(&row[..width]);
    }
    samples
}

fn padded(img: &Image, bg: [f32; 3], format: Format) -> Result<(Vec<u8>, Vec<u8>), WriteError> {
    padded_over(img, bg, format, false)
}

fn padded_over(img: &Image, bg: [f32; 3], format: Format, rgb8: bool) -> Result<(Vec<u8>, Vec<u8>), WriteError> {
    let n = if format == Format::P010Le { 2 } else { 1 };
    let (w, h) = (img.width as usize, img.height as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let (ys, uvs) = ((w + 3) * n, (2 * cw + 7) * n);
    let mut y = vec![POISON; ys * (h + 1)];
    let mut uv = vec![POISON; uvs * (ch + 1)];
    let mut dst = Surface {
        format,
        colour: Colour::BT709_LIMITED,
        width: img.width,
        height: img.height,
        y: Plane { bytes: &mut y, stride: ys },
        uv: Plane { bytes: &mut uv, stride: uvs },
    };
    if rgb8 {
        dst.write_over_rgb8(img, bg)?;
    } else {
        dst.write_over(img, bg)?;
    }
    Ok((active(&y, ys, w * n, h), active(&uv, uvs, 2 * cw * n, ch)))
}

#[test]
fn nv12_matches_planar_over_at_edges_and_dither_coordinates() -> Result<(), WriteError> {
    let bg = [0.19, 0.7, 0.37];
    for (w, h) in [(1, 1), (9, 3), (130, 4), (1, 7)] {
        let mut img = Image::new(w, h);
        for (i, p) in img.data.iter_mut().enumerate() {
            *p = match i % 7 {
                0 => [UNIT8[166], UNIT8[168], 0.0, 1.0],
                1 => [1.0, 0.0, 0.0, 1.0],
                2 => [0.0, 0.0, 1.0, 1.0],
                3 => [0.0; 4],
                4 => [0.01, 0.11, 0.137, 0.235],
                5 => [0.2, 0.4, 0.5, f32::NAN],
                _ => [-0.4, f32::NAN, 2.0, 1.1],
            };
        }
        check_nv12(&img, bg)?;
    }
    Ok(())
}

#[test]
fn repeated_blocks_respect_bottom_row_edits_and_position_dependent_dither() -> Result<(), WriteError> {
    let mut img = Image::filled(97, 2, [0.5, 0.5, 0.5, 1.0]);
    // Only the last pixel of the second row of one complete block changes.
    img.data[97 + 47] = [0.0, 0.0, 1.0, 1.0];
    check_nv12(&img, [0.0; 3])
}

fn check_nv12(img: &Image, bg: [f32; 3]) -> Result<(), WriteError> {
    for dither in [false, true] {
        let (y, uv) = padded(img, bg, Format::Nv12 { dither })?;
        let (u, v) = uv.as_chunks::<2>().0.iter().map(|&[u, v]| (u, v)).unzip();
        let reference = Yuv420 { codes: Codes420::Eight, dither }.over(img, bg);
        assert_eq!(Frame420::Bits8(Planes { y, u, v }), reference);
    }
    Ok(())
}

fn unpack(bytes: &[u8]) -> Vec<u16> {
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| {
            let word = u16::from_le_bytes(pair);
            assert_eq!(word & 63, 0);
            word >> 6
        })
        .collect()
}

#[test]
fn pitched_p010_matches_individual_cells_across_native_blocks_and_tails() -> Result<(), WriteError> {
    let bg = [0.19, 0.7, 0.37];
    let (w, h) = (35usize, 5usize);
    let mut img = Image::new(w as u32, h as u32);
    for (i, pixel) in img.data.iter_mut().enumerate() {
        let noise = |seed| crate::hash_noise((i % w) as u32, (i / w) as u32, seed);
        let a = noise(3);
        *pixel = match i % 19 {
            0 => [0.125, 0.3, 0.0, f32::NAN],
            1 => [f32::NAN, -0.4, 1.2, 0.5],
            _ => [a * noise(0), a * noise(1), a * noise(2), a],
        };
    }
    // Grouping these Cb additions by row changes the ten-bit result.
    for (i, [r, g, b]) in [0, 1, w, w + 1].into_iter().zip([[32, 248, 249], [30, 54, 76], [121, 20, 112], [70, 132, 29]]) {
        img.data[i] = [UNIT8[r], UNIT8[g], UNIT8[b], 1.0];
    }
    for rgb8 in [false, true] {
        let pack = |img: &Image| padded_over(img, bg, Format::P010Le, rgb8);
        let (luma, uv) = pack(&img)?;
        for y in (0..h).step_by(2) {
            for x in (0..w).step_by(2) {
                let (cols, rows) = ((w - x).min(2), (h - y).min(2));
                let mut cell = Image::new(cols as u32, rows as u32);
                for (j, pixel) in cell.data.iter_mut().enumerate() {
                    *pixel = img.data[(y + j / cols) * w + x + j % cols];
                }
                let (cy, cuv) = pack(&cell)?;
                for (dy, row) in cy.chunks_exact(2 * cols).enumerate() {
                    let start = ((y + dy) * w + x) * 2;
                    assert_eq!(&luma[start..start + row.len()], row);
                }
                let start = (y / 2 * w.div_ceil(2) + x / 2) * 4;
                assert_eq!(&uv[start..start + 4], cuv);
            }
        }
    }
    Ok(())
}

#[test]
fn unpaired_p010_row_averages_only_the_two_real_pixels() -> Result<(), WriteError> {
    // Generated tie case. Duplicating this row changes the ten-bit Cb code.
    let pixels = [[248, 233, 163], [118, 34, 10]].map(|[r, g, b]| [UNIT8[r], UNIT8[g], UNIT8[b], 1.0]);
    let bg = [0.0; 3];
    let mut cell = Image::new(2, 1);
    cell.data.copy_from_slice(&pixels);
    let mut duplicate = Image::new(2, 2);
    duplicate.data[..2].copy_from_slice(&pixels);
    duplicate.data[2..].copy_from_slice(&pixels);
    let (cell_y, cell_uv) = padded(&cell, bg, Format::P010Le)?;
    assert_ne!(unpack(&cell_uv)[0], unpack(&padded(&duplicate, bg, Format::P010Le)?.1)[0]);

    // End each full block with the tie, followed by a distinct odd corner.
    // Compare against the scalar cell even when the last row starts at y=2.
    const W: usize = 33;
    for h in [1, 3] {
        let mut img = Image::filled(W as u32, h, [0.5, 0.5, 0.5, 1.0]);
        let last = (h as usize - 1) * W;
        for x in [6, 14, 22, 30] {
            img.data[last + x..last + x + 2].copy_from_slice(&pixels);
        }
        img.data[last + 32] = [0.0, 0.0, 1.0, 1.0];
        for rgb8 in [false, true] {
            let (y, uv) = padded_over(&img, bg, Format::P010Le, rgb8)?;
            let last_uv = (h as usize / 2) * W.div_ceil(2) * 4;
            for x in [6, 14, 22, 30] {
                let i = (last + x) * 2;
                let j = last_uv + x * 2;
                assert_eq!(&y[i..i + 4], cell_y);
                assert_eq!(&uv[j..j + 4], cell_uv);
            }
            let corner = Image::filled(1, 1, img.data[last + 32]);
            let (cy, cuv) = padded(&corner, bg, Format::P010Le)?;
            assert_eq!(&y[y.len() - 2..], cy);
            assert_eq!(&uv[uv.len() - 4..], cuv);
        }
        check_nv12(&img, bg)?;
    }
    Ok(())
}

#[test]
fn p010_repeated_gradient_keeps_a_sub_byte_edit_on_the_second_row() -> Result<(), WriteError> {
    const W: usize = 1025;
    let mut image = Image::new(W as u32, 3);
    for row in image.data.as_chunks_mut::<W>().0.iter_mut() {
        for (x, p) in row.iter_mut().enumerate() {
            let v = x as f32 / (W - 1) as f32;
            *p = [v, v, v, 1.0];
        }
        row[15] = [0.5, 0.5, 0.5, 1.0];
    }
    // Last lane of a complete block. Both values round to the same RGB8.
    image.data[W + 15] = [0.501, 0.501, 0.501, 1.0];
    let (y, uv) = padded(&image, [0.0; 3], Format::P010Le)?;
    let y = unpack(&y);
    let (first, rest) = y.split_at(W);
    let (second, tail) = rest.split_at(W);
    assert_eq!(first, tail);
    assert!(second[15] > first[15]);
    assert_eq!(&first[..15], &second[..15]);
    assert_eq!(&first[16..], &second[16..]);
    assert!(first[16..].windows(2).filter(|p| p[1] > p[0]).count() > 255);
    assert!(unpack(&uv).iter().all(|&code| code == 512));
    check_nv12(&image, [0.0; 3])
}

#[test]
fn p010_matches_ten_bit_planes_on_the_byte_grid() -> Result<(), WriteError> {
    let mut img = Image::new(9, 3);
    let mut rgba = Vec::new();
    for (i, p) in img.data.iter_mut().enumerate() {
        let [r, g, b] = [[166u8, 168, 0], [0, 0, 255], [255, 0, 0], [0, 255, 0]][i % 4];
        *p = [UNIT8[r as usize], UNIT8[g as usize], UNIT8[b as usize], 1.0];
        rgba.extend_from_slice(&[r, g, b, 255]);
    }
    let (y, uv) = padded(&img, [0.0; 3], Format::P010Le)?;
    let (mut luma, mut u, mut v) = (vec![], vec![], vec![]);
    rgba_to_yuv420_bits(&rgba, 9, 3, 10, &mut luma, &mut u, &mut v);
    assert_eq!(unpack(&y), luma);
    assert_eq!(unpack(&uv), u.into_iter().zip(v).flat_map(|(u, v)| [u, v]).collect::<Vec<_>>());
    Ok(())
}

#[test]
fn p010_composites_before_quantizing_and_keeps_sub_byte_steps() -> Result<(), WriteError> {
    let mut img = Image::new(2, 2);
    // The first two greys both round to 128 on the byte path.
    img.data[0] = [0.0002, 0.0002, 0.0002, 0.5];
    img.data[1] = [0.0036, 0.0036, 0.0036, 0.5];
    img.data[2] = [0.0, 0.0, 0.0, f32::NAN];
    img.data[3] = [f32::NAN, -1.0, 0.0, 1.0];
    let (y, uv) = padded(&img, [1.0; 3], Format::P010Le)?;
    let grey = |v: f32| (64.0 + 876.0 * v).round() as u16;
    assert_eq!(unpack(&y), [grey(0.5002), grey(0.5036), grey(1.0), grey(0.0)]);
    assert_eq!(unpack(&uv), [512, 512]);

    // A single translucent red pixel over blue also exercises deep chroma.
    let a = 0.5002_f32;
    let img = Image::filled(1, 1, [a, 0.0, 0.0, a]);
    let (y, uv) = padded(&img, [0.0, 0.0, 1.0], Format::P010Le)?;
    let l = 0.2126 * a + 0.0722 * (1.0 - a);
    let chroma = |delta: f32| (512.0 + 896.0 * delta).round() as u16;
    assert_eq!(unpack(&y), [grey(l)]);
    assert_eq!(unpack(&uv), [chroma((1.0 - a - l) / 1.8556), chroma((a - l) / 1.5748)]);
    Ok(())
}

#[test]
fn refuse_before_touching_either_plane_and_allow_unpadded_last_rows() -> Result<(), WriteError> {
    let mut img = Image::new(3, 3);
    let bg = [0.0, 0.0, 1.0];
    let mut dst = Surface {
        format: Format::P010Le,
        colour: Colour::BT709_LIMITED,
        width: 3,
        height: 3,
        y: Plane { bytes: &mut [POISON; 22], stride: 8 },
        uv: Plane { bytes: &mut [POISON; 18], stride: 10 },
    };
    for colour in [
        Colour { full_range: true, ..Colour::BT709_LIMITED },
        Colour { matrix: 6, ..Colour::BT709_LIMITED },
        Colour { transfer: 16, ..Colour::BT709_LIMITED },
        Colour { primaries: 9, ..Colour::BT709_LIMITED },
    ] {
        dst.colour = colour;
        assert_eq!(dst.write_over(&img, bg), Err(WriteError::UnsupportedColour));
    }
    dst.colour = Colour::BT709_LIMITED;
    for stride in [0, 4, 7, 10, isize::MAX as usize - 1, usize::MAX] {
        dst.y.stride = stride;
        assert_eq!(dst.write_over(&img, bg), Err(WriteError::InvalidLumaPlane));
    }
    dst.y.stride = 8;
    for stride in [6, 9, 12, usize::MAX] {
        dst.uv.stride = stride;
        assert_eq!(dst.write_over(&img, bg), Err(WriteError::InvalidChromaPlane));
    }
    dst.uv.stride = 10;
    dst.width = 2;
    assert_eq!(dst.write_over(&img, bg), Err(WriteError::InvalidDimensions));
    dst.width = 3;
    img.data.clear();
    assert_eq!(dst.write_over(&img, bg), Err(WriteError::InvalidSourceLength));
    assert!(dst.y.bytes.iter().chain(dst.uv.bytes.iter()).all(|&b| b == POISON));
    dst.write_over(&Image::new(3, 3), bg)?;
    assert_eq!(unpack(&dst.uv.bytes[14..]), [960, 471]);
    Ok(())
}
