use super::{Converter, Error, Frame, Signal};
use crate::Image;
use crate::yuv::surface::{Colour, Format, Plane, Surface, WriteError};
use half::f16;

fn surface<'a>(format: Format, colour: Colour, y: &'a mut [u8], uv: &'a mut [u8]) -> Surface<'a> {
    Surface { format, colour, width: 18, height: 4, y: Plane { bytes: y, stride: 40 }, uv: Plane { bytes: uv, stride: 44 } }
}

fn pixels() -> Vec<[f16; 4]> {
    (0..72).map(|i| [f16::from_f32(i as f32 / 70.), f16::from_f32((i * 13 % 31) as f32 / 31.), f16::from_f32((i as f32 - 2.) / 6.), f16::ONE]).collect()
}

#[test]
fn sdr_matches_staged_writer_including_dither_and_padding() {
    let pixels = pixels();
    let signal = Signal::Rec709;
    let converter = Converter::new(signal);
    let img = Image { width: 18, height: 4, data: pixels.iter().map(|p| p.map(|v| signal.space().encode(v.to_f32()))).collect() };
    for format in [Format::P010Le, Format::Nv12 { dither: false }, Format::Nv12 { dither: true }] {
        let (mut y, mut uv) = ([99; 160], [99; 88]);
        let (mut expected_y, mut expected_uv) = (y, uv);
        surface(format, signal.colour(), &mut expected_y, &mut expected_uv).write_over(&img, [0.; 3]).unwrap();
        let frame = Frame { pixels: &pixels, width: 18, height: 4, signal };
        converter.write(frame, &mut surface(format, signal.colour(), &mut y, &mut uv)).unwrap();
        assert_eq!((y, uv), (expected_y, expected_uv));
    }
}

#[test]
fn hdr_matches_direct_transfer_and_2020_ncl_for_every_cell() {
    let mut pixels = pixels();
    pixels[0] = [f16::NEG_ZERO, f16::ZERO, f16::ZERO, f16::ONE];
    for (signal, transfer) in [(Signal::Rec2100Pq, 16), (Signal::Rec2100Hlg, 18)] {
        let colour = Colour { primaries: 9, transfer, matrix: 9, full_range: false };
        let (mut y, mut uv) = ([99; 156], [99; 80]);
        let frame = Frame { pixels: &pixels, width: 18, height: 4, signal };
        let receipt = Converter::new(signal).write(frame, &mut surface(Format::P010Le, colour, &mut y, &mut uv)).unwrap();
        assert_eq!(
            (receipt.colour, receipt.format, receipt.width, receipt.height, receipt.y_stride, receipt.uv_stride),
            (colour, Format::P010Le, 18, 4, 40, 44)
        );
        let word = |v: f32| ((v.round() as u16) << 6).to_le_bytes();
        for cy in 0..2 {
            for cx in 0..9 {
                let (mut u, mut v) = (0., 0.);
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let (x, row) = (2 * cx + dx, 2 * cy + dy);
                    let p = pixels[18 * row + x];
                    let [r, g, b] = [0, 1, 2].map(|i| signal.space().encode(p[i].to_f32()).clamp(0., 1.));
                    let l = 0.2627 * r + 0.678 * g + 0.0593 * b;
                    let offset = 40 * row + 2 * x;
                    assert_eq!(y[offset..offset + 2], word(64. + 876. * l));
                    u += (b - l) / 1.8814;
                    v += (r - l) / 1.4746;
                }
                let offset = 44 * cy + 4 * cx;
                assert_eq!(uv[offset..offset + 2], word(512. + 224. * u));
                assert_eq!(uv[offset + 2..offset + 4], word(512. + 224. * v));
            }
        }
        assert_eq!(uv[36..44], [99; 8]);
    }
}

#[test]
fn refusal_is_atomic_even_for_bad_last_pixel_or_short_uv() {
    let mut pixels = pixels();
    let signal = Signal::Rec2100Pq;
    let converter = Converter::new(signal);
    let (mut y, mut uv) = ([99; 160], [99; 88]);
    let mut dst = surface(Format::P010Le, signal.colour(), &mut y, &mut uv);
    let write = |p: &[[f16; 4]], dst: &mut Surface<'_>| converter.write(Frame { pixels: p, width: 18, height: 4, signal }, dst);
    pixels[71][3] = f16::ZERO;
    assert_eq!(write(&pixels, &mut dst), Err(Error::NonFiniteOrNonOpaque));
    pixels[71][3] = f16::ONE;
    pixels[71][2] = f16::NAN;
    assert_eq!(write(&pixels, &mut dst), Err(Error::NonFiniteOrNonOpaque));
    pixels[71][2] = f16::ONE;
    dst.colour.transfer = 18;
    assert_eq!(write(&pixels, &mut dst), Err(Error::Surface(WriteError::UnsupportedColour)));
    dst.colour = signal.colour();
    dst.format = Format::Nv12 { dither: false };
    assert_eq!(write(&pixels, &mut dst), Err(Error::Surface(WriteError::UnsupportedColour)));
    dst.format = Format::P010Le;
    dst.uv.stride = 54;
    assert_eq!(write(&pixels, &mut dst), Err(Error::Surface(WriteError::InvalidChromaPlane)));
    assert_eq!((y, uv), ([99; 160], [99; 88]));
}
