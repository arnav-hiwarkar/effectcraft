//! Compare the two already-rendered warm-ups in encoder code space.
//! A one-code rounding difference is permitted on each component. Compare
//! mapped storage in place, including when only one trial returned planes.

use super::{Frame420, Pixels, SurfaceFormat};
use crate::encode::ByteSurface;
use effectcraft_raster::yuv::Codes420;

fn surface(p: &Pixels) -> Option<(SurfaceFormat, &[u8])> {
    match p {
        Pixels::Mapped(s) => Some((s.format, s.bytes())),
        Pixels::Surface(f, bytes) => Some((*f, bytes)),
        Pixels::ByteSurface(ByteSurface::Nv12, bytes) => Some((SurfaceFormat::Nv12 { dither: false }, bytes)),
        Pixels::ByteSurface(ByteSurface::P010Le, bytes) => Some((SurfaceFormat::P010Le, bytes)),
        _ => None,
    }
}

fn close8(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(&x, &y)| x.abs_diff(y) <= 1)
}

fn close10(a: &[u16], b: &[u16]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(&x, &y)| x.abs_diff(y) <= 1)
}

fn mixed(planes: &Pixels, packed: &Pixels) -> bool {
    let Pixels::Yuv420(to, frame) = planes else { return false };
    let Some((format, bytes)) = surface(packed) else { return false };
    match (to.codes, frame, format) {
        (Codes420::Eight, Frame420::Bits8(p), SurfaceFormat::Nv12 { .. }) => {
            let Some((y, uv)) = bytes.split_at_checked(p.y.len()) else { return false };
            let (pairs, tail) = uv.as_chunks::<2>();
            tail.is_empty()
                && pairs.len() == p.u.len()
                && p.u.len() == p.v.len()
                && close8(&p.y, y)
                && pairs.iter().zip(&p.u).zip(&p.v).all(|((&[a, b], &u), &v)| a.abs_diff(u) <= 1 && b.abs_diff(v) <= 1)
        }
        (Codes420::Ten, Frame420::Bits10(p), SurfaceFormat::P010Le) => {
            let (words, tail) = bytes.as_chunks::<2>();
            let Some((y, uv)) = words.split_at_checked(p.y.len()) else { return false };
            let (pairs, rest) = uv.as_chunks::<2>();
            let near = |word, code| (u16::from_le_bytes(word) >> 6).abs_diff(code) <= 1;
            tail.is_empty()
                && rest.is_empty()
                && pairs.len() == p.u.len()
                && p.u.len() == p.v.len()
                && y.iter().zip(&p.y).all(|(&word, &code)| near(word, code))
                && pairs.iter().zip(&p.u).zip(&p.v).all(|((&[a, b], &u), &v)| near(a, u) && near(b, v))
        }
        _ => false,
    }
}

/// Call after the normal output dimensions, range and P010 alignment checks.
pub(super) fn matches(gpu: &Pixels, cpu: &Pixels) -> bool {
    match (gpu, cpu) {
        (Pixels::Yuv420(a, x), Pixels::Yuv420(b, y)) if a == b => match (x, y) {
            (Frame420::Bits8(p), Frame420::Bits8(q)) => close8(&p.y, &q.y) && close8(&p.u, &q.u) && close8(&p.v, &q.v),
            (Frame420::Bits10(p), Frame420::Bits10(q)) => close10(&p.y, &q.y) && close10(&p.u, &q.u) && close10(&p.v, &q.v),
            _ => false,
        },
        (Pixels::Yuv420(..), _) => mixed(gpu, cpu),
        (_, Pixels::Yuv420(..)) => mixed(cpu, gpu),
        _ => match (surface(gpu), surface(cpu)) {
            (Some((a, x)), Some((b, y))) if a == b && x.len() == y.len() => match a {
                SurfaceFormat::Nv12 { .. } => close8(x, y),
                SurfaceFormat::P010Le => {
                    let (words, tail) = x.as_chunks::<2>();
                    tail.is_empty() && words.iter().zip(y.as_chunks::<2>().0).all(|(&u, &v)| u16::from_le_bytes(u).abs_diff(u16::from_le_bytes(v)) <= 64)
                }
            },
            _ => false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_raster::yuv::Planes;

    #[test]
    fn mapped_nv12_uses_the_same_chroma_order_as_byte_and_planar_retries() {
        let format = SurfaceFormat::Nv12 { dither: false };
        let mapped = Pixels::Mapped(effectcraft_render::SurfaceLease { format, size: (2, 2), storage: Box::new(vec![16_u8, 57, 82, 225, 87, 167]) });
        let planar = Pixels::Yuv420(Codes420::Eight.into(), Frame420::Bits8(Planes { y: vec![17, 56, 82, 224], u: vec![86], v: vec![168] }));
        assert!(matches(&mapped, &planar));
        assert!(matches(&mapped, &Pixels::ByteSurface(ByteSurface::Nv12, vec![17, 56, 82, 224, 86, 168])));
        let swapped = Pixels::Surface(format, vec![16, 57, 82, 225, 167, 87]);
        assert!(!matches(&mapped, &swapped));
        assert!(!matches(&swapped, &planar));
        assert!(!matches(&planar, &Pixels::Surface(format, vec![16, 57, 82, 225, 87])));
    }

    #[test]
    fn p010_tolerance_is_one_ten_bit_code_even_across_a_byte_boundary() {
        let packed = |v: u16| Pixels::Surface(SurfaceFormat::P010Le, [64, 255, 512, 940, 200, v].into_iter().flat_map(|n| (n << 6).to_le_bytes()).collect());
        let planar = Pixels::Yuv420(Codes420::Ten.into(), Frame420::Bits10(Planes { y: vec![64, 255, 512, 940], u: vec![200], v: vec![511] }));
        for reference in [planar, packed(511)] {
            assert!(matches(&packed(512), &reference));
            assert!(!matches(&packed(513), &reference));
        }
    }
}
