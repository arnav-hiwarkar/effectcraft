//! Complete horizontal blocks. Enter the detected target-feature scope once
//! per row pair or unpaired final row.
use crate::Px;
pub(super) use crate::yuv::dispatch::{Cpu, WIDTH};
use pulp::{Simd, cast};

type F = <Cpu as Simd>::f32s;
const LANES: usize = Cpu::F32_LANES;

#[inline(always)]
fn row<P: Copy, const N: usize>(
    cpu: Cpu,
    pixels: &[P; WIDTH],
    dst: &mut [[u8; N]; WIDTH],
    origin: [u32; 2],
    rgb: &impl Fn(P, u32, u32) -> [f32; 3],
    code: &impl Fn(f32) -> [u8; N],
) -> [[f32; WIDTH]; 2] {
    let mut cb = [cpu.splat_f32s(0.0); 2];
    let mut cr = cb;
    for (i, (src, y)) in pixels.as_chunks::<LANES>().0.iter().zip(dst.as_chunks_mut::<LANES>().0).enumerate() {
        let mut channels = [[0.0; LANES]; 3];
        for j in 0..LANES {
            let x = origin[0] + (i * LANES + j) as u32;
            [channels[0][j], channels[1][j], channels[2][j]] = rgb(src[j], x, origin[1]);
        }
        let [r, g, b]: [F; 3] = cast(channels);
        // Do not contract products into sums. Half codes depend on the rounding order.
        let mul = |v, k| cpu.mul_f32s(v, cpu.splat_f32s(k));
        let l = cpu.add_f32s(cpu.add_f32s(mul(r, 0.2126), mul(g, 0.7152)), mul(b, 0.0722));
        let codes: [f32; LANES] = cast(cpu.add_f32s(cpu.splat_f32s(16.0), mul(l, 219.0)));
        *y = codes.map(code);
        cb[i] = cpu.div_f32s(cpu.sub_f32s(b, l), cpu.splat_f32s(1.8556));
        cr[i] = cpu.div_f32s(cpu.sub_f32s(r, l), cpu.splat_f32s(1.5748));
    }
    [cast(cb), cast(cr)]
}

/// A bottom edge has only two pixels per chroma sample. Repeating the row
/// would add two extra rounded terms and can flip a half-code decision.
pub(super) fn last_row<const N: usize>(
    cpu: Cpu,
    src: &[Px],
    y: &mut [[u8; N]],
    uv: &mut [[u8; N]],
    row_y: u32,
    rgb: &impl Fn(Px, u32, u32) -> [f32; 3],
    code: &impl Fn(f32) -> [u8; N],
) {
    cpu.vectorize(
        #[inline(always)]
        || {
            let dst = y.as_chunks_mut::<WIDTH>().0.iter_mut().zip(uv.as_chunks_mut::<WIDTH>().0);
            for (block, (pixels, (luma, out))) in src.as_chunks::<WIDTH>().0.iter().zip(dst).enumerate() {
                let [cb, cr] = row(cpu, pixels, luma, [(block * WIDTH) as u32, row_y], rgb, code);
                for (i, pair) in out.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                    let x = 2 * i;
                    let sample = |c: &[f32; WIDTH]| code(128.0 + 224.0 * (c[x] + c[x + 1]) / 2.0);
                    *pair = [sample(&cb), sample(&cr)];
                }
            }
        },
    )
}

pub(super) trait BlockPixel: Copy {
    fn identical(a: &[Self; WIDTH], b: &[Self; WIDTH]) -> bool;
}

impl BlockPixel for Px {
    #[inline(always)]
    fn identical(a: &[Self; WIDTH], b: &[Self; WIDTH]) -> bool {
        // Compare all bits, including signed zeros and NaN payloads.
        let words = |row: &[Px; WIDTH]| -> [u32; WIDTH * 4] { cast(*row) };
        a[0][0].to_bits() == b[0][0].to_bits() && words(a) == words(b)
    }
}

impl BlockPixel for [u8; 4] {
    #[inline(always)]
    fn identical(a: &[Self; WIDTH], b: &[Self; WIDTH]) -> bool {
        // Reject ordinary footage before comparing two complete vectors.
        a[0] == b[0] && a == b
    }
}

struct Previous<'a, P, const N: usize> {
    pixels: [&'a [P; WIDTH]; 2],
    luma: [&'a [[u8; N]; WIDTH]; 2],
    uv: &'a [[u8; N]; WIDTH],
}

pub(super) fn run<P: BlockPixel, const N: usize>(
    cpu: Cpu,
    [top, bottom]: [&[P]; 2],
    [yt, yb]: [&mut [[u8; N]]; 2],
    uv: &mut [[u8; N]],
    dither_y: Option<u32>,
    rgb: &impl Fn(P, u32, u32) -> [f32; 3],
    code: &impl Fn(f32) -> [u8; N],
) {
    cpu.vectorize(
        #[inline(always)]
        || {
            let src = top.as_chunks::<WIDTH>().0.iter().zip(bottom.as_chunks::<WIDTH>().0);
            let dst = yt.as_chunks_mut::<WIDTH>().0.iter_mut().zip(yb.as_chunks_mut::<WIDTH>().0);
            let y = dither_y.unwrap_or(0);
            let mut previous: Option<Previous<'_, P, N>> = None;
            for (block, (((a, b), (ya, yb)), out)) in src.zip(dst).zip(uv.as_chunks_mut::<WIDTH>().0).enumerate() {
                let x = (block * WIDTH) as u32;
                // Equal neighbouring blocks have identical codes only when
                // RGB rounding is independent of the pixel coordinates.
                if let Some(prev) = &previous
                    && P::identical(a, prev.pixels[0])
                    && P::identical(b, prev.pixels[1])
                {
                    *ya = *prev.luma[0];
                    *yb = *prev.luma[1];
                    *out = *prev.uv;
                    continue;
                }
                let pixels = [a, b];
                // Identical scanlines share the matrix, even for a horizontal
                // gradient. Keep both sets of differences in the original
                // chroma sum order and never reuse coordinate-dependent RGB.
                let same = dither_y.is_none() && P::identical(a, b);
                let a = row(cpu, a, ya, [x, y], rgb, code);
                let b = if same {
                    *yb = *ya;
                    a
                } else {
                    row(cpu, b, yb, [x, y + 1], rgb, code)
                };
                let mut u = [[0; N]; LANES];
                let mut v = u;
                super::super::chroma(&a[0], &b[0], &mut u, code);
                super::super::chroma(&a[1], &b[1], &mut v, code);
                for ((pair, u), v) in out.as_chunks_mut::<2>().0.iter_mut().zip(u).zip(v) {
                    *pair = [u, v];
                }
                if dither_y.is_none() {
                    previous = Some(Previous { pixels, luma: [ya, yb], uv: out });
                }
            }
        },
    )
}
