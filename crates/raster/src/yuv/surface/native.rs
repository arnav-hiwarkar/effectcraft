//! Full cells only. Enter the detected target-feature scope once per row pair.
use crate::Px;
#[cfg(target_arch = "aarch64")]
pub(super) use pulp::aarch64::Neon as Cpu;
#[cfg(target_arch = "x86_64")]
pub(super) use pulp::x86::V3 as Cpu;
use pulp::{Simd, cast};

type F = <Cpu as Simd>::f32s;
const LANES: usize = Cpu::F32_LANES;
pub(super) const WIDTH: usize = 2 * LANES;

#[inline(always)]
fn row<const N: usize>(
    cpu: Cpu,
    pixels: &[Px; WIDTH],
    dst: &mut [[u8; N]; WIDTH],
    origin: [u32; 2],
    rgb: &impl Fn(Px, u32, u32) -> [f32; 3],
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

#[inline(always)]
fn identical(a: &[Px; WIDTH], b: &[Px; WIDTH]) -> bool {
    // Compare all bits, including signed zeros and NaN payloads.
    let words = |row: &[Px; WIDTH]| -> [u32; WIDTH * 4] { cast(*row) };
    a[0][0].to_bits() == b[0][0].to_bits() && words(a) == words(b)
}

type Previous<'a, const N: usize> = (&'a [Px; WIDTH], &'a [Px; WIDTH], &'a [[u8; N]; WIDTH], &'a [[u8; N]; WIDTH], &'a [[u8; N]; WIDTH]);

pub(super) fn run<const N: usize>(
    cpu: Cpu,
    [top, bottom]: [&[Px]; 2],
    [yt, yb]: [&mut [[u8; N]]; 2],
    uv: &mut [[u8; N]],
    dither_y: Option<u32>,
    rgb: &impl Fn(Px, u32, u32) -> [f32; 3],
    code: &impl Fn(f32) -> [u8; N],
) {
    cpu.vectorize(
        #[inline(always)]
        || {
            let src = top.as_chunks::<WIDTH>().0.iter().zip(bottom.as_chunks::<WIDTH>().0);
            let dst = yt.as_chunks_mut::<WIDTH>().0.iter_mut().zip(yb.as_chunks_mut::<WIDTH>().0);
            let y = dither_y.unwrap_or(0);
            let mut previous: Option<Previous<'_, N>> = None;
            for (block, (((a, b), (ya, yb)), out)) in src.zip(dst).zip(uv.as_chunks_mut::<WIDTH>().0).enumerate() {
                let x = (block * WIDTH) as u32;
                // Equal neighbouring blocks have identical codes only when
                // RGB rounding is independent of the pixel coordinates.
                if let Some((pa, pb, py, qy, puv)) = previous
                    && identical(a, pa)
                    && identical(b, pb)
                {
                    *ya = *py;
                    *yb = *qy;
                    *out = *puv;
                    continue;
                }
                let pixels = (a, b);
                let a = row(cpu, a, ya, [x, y], rgb, code);
                let b = row(cpu, b, yb, [x, y + 1], rgb, code);
                let mut u = [[0; N]; LANES];
                let mut v = u;
                super::super::chroma(&a[0], &b[0], &mut u, code);
                super::super::chroma(&a[1], &b[1], &mut v, code);
                for ((pair, u), v) in out.as_chunks_mut::<2>().0.iter_mut().zip(u).zip(v) {
                    *pair = [u, v];
                }
                if dither_y.is_none() {
                    previous = Some((pixels.0, pixels.1, &*ya, &*yb, &*out));
                }
            }
        },
    )
}
