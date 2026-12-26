//! Native full blocks. The CPU token proves support for every instruction
//! used here. Only enter the target-feature boundary once per row run.
use super::{BLOCK, chroma};
use pulp::{Simd, cast};

#[cfg(target_arch = "aarch64")]
pub(super) use pulp::aarch64::Neon as Cpu;
#[cfg(target_arch = "x86_64")]
pub(super) use pulp::x86::V3 as Cpu;

type Floats = <Cpu as Simd>::f32s;
type Words = <Cpu as Simd>::u32s;
const LANES: usize = size_of::<Floats>() / size_of::<f32>();
const VECTORS: usize = BLOCK / LANES;

#[inline(always)]
fn channel(cpu: Cpu, rgba: Words, shift: u32) -> Floats {
    let bytes = cpu.and_u32s(cpu.wrapping_dyn_shr_u32s(rgba, cpu.splat_u32s(shift)), cpu.splat_u32s(255));
    // At 2^15 each mantissa step is 1/256. Extract t = byte/256 exactly.
    // t + t/255 matches division for every byte. A single multiplication
    // by a rounded reciprocal can change the final code on half steps.
    const BASE: f32 = 32768.0;
    let bits = cpu.or_u32s(bytes, cpu.splat_u32s(BASE.to_bits()));
    let t = cpu.sub_f32s(cpu.transmute_f32s_u32s(bits), cpu.splat_f32s(BASE));
    cpu.mul_add_f32s(t, cpu.splat_f32s(1.0 / 255.0), t)
}

#[inline(always)]
fn matrix<T>(cpu: Cpu, rgba: &[[u8; 4]; BLOCK], y: &mut [T; BLOCK], code: &impl Fn(f32) -> T) -> [[f32; BLOCK]; 2] {
    let words: [Words; VECTORS] = cast(rgba.map(u32::from_le_bytes));
    let mut cb = [cpu.splat_f32s(0.0); VECTORS];
    let mut cr = cb;
    for (i, (pixels, dst)) in words.into_iter().zip(y.as_chunks_mut::<LANES>().0).enumerate() {
        let r = channel(cpu, pixels, 0);
        let g = channel(cpu, pixels, 8);
        let b = channel(cpu, pixels, 16);
        // Keep separate products and raster-order sums, even on FMA CPUs.
        let mul = |v, k| cpu.mul_f32s(v, cpu.splat_f32s(k));
        let l = cpu.add_f32s(cpu.add_f32s(mul(r, 0.2126), mul(g, 0.7152)), mul(b, 0.0722));
        let codes: [f32; LANES] = cast(cpu.add_f32s(cpu.splat_f32s(16.0), mul(l, 219.0)));
        *dst = codes.map(code);
        cb[i] = cpu.div_f32s(cpu.sub_f32s(b, l), cpu.splat_f32s(1.8556));
        cr[i] = cpu.div_f32s(cpu.sub_f32s(r, l), cpu.splat_f32s(1.5748));
    }
    [cast(cb), cast(cr)]
}

#[inline(always)]
pub(super) fn run<T>(cpu: Cpu, [top, bottom]: [&[[u8; 4]]; 2], [yt, yb]: [&mut [T]; 2], [u, v]: [&mut [T]; 2], code: &impl Fn(f32) -> T) {
    let src = top.as_chunks::<BLOCK>().0.iter().zip(bottom.as_chunks::<BLOCK>().0);
    let y = yt.as_chunks_mut::<BLOCK>().0.iter_mut().zip(yb.as_chunks_mut::<BLOCK>().0);
    let uv = u.as_chunks_mut::<{ BLOCK / 2 }>().0.iter_mut().zip(v.as_chunks_mut::<{ BLOCK / 2 }>().0);
    for (((a, b), (ya, yb)), (u, v)) in src.zip(y).zip(uv) {
        let a = matrix(cpu, a, ya, code);
        let b = matrix(cpu, b, yb, code);
        chroma(&a[0], &b[0], u, code);
        chroma(&a[1], &b[1], v, code);
    }
}

#[test]
fn split_reciprocal_matches_division_for_every_input_byte() {
    let Some(cpu) = Cpu::try_new() else { return };
    for x in 0..=255u8 {
        let pixels = cpu.splat_u32s(u32::from_le_bytes([0, x, 255, 127]));
        let actual: [f32; LANES] = cast(channel(cpu, pixels, 8));
        assert_eq!(actual[0].to_bits(), (f32::from(x) / 255.0).to_bits(), "byte {x}");
    }
}
