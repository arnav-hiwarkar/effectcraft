//! CPU selection shared by planar, NV12 and P010 conversion.
use super::{BLOCK, rows};
use pulp::Simd;
#[cfg(target_arch = "aarch64")]
pub(super) use pulp::aarch64::Neon as Cpu;
#[cfg(target_arch = "x86_64")]
pub(super) use pulp::x86::V3 as Cpu;

// Each native block produces one vector of chroma samples per channel.
pub(super) const WIDTH: usize = 2 * Cpu::F32_LANES;

#[inline]
pub(super) fn detect(width: usize) -> Option<Cpu> {
    if width < WIDTH { None } else { Cpu::try_new() }
}

// The byte table avoids extra extraction arithmetic on NEON. Both paths
// match direct division even at half-code boundaries.
#[inline(always)]
pub(super) fn normalize(x: u8) -> f32 {
    #[cfg(target_arch = "aarch64")]
    {
        super::UNIT8[x as usize]
    }
    #[cfg(target_arch = "x86_64")]
    {
        super::unit(x)
    }
}

#[inline]
pub(super) fn planar<T>(cpu: Cpu, src: [&[[u8; 4]]; 2], [yt, yb]: [&mut [T]; 2], [u, v]: [&mut [T]; 2], quantize: &impl Fn(f32) -> T) -> usize {
    cpu.vectorize(
        #[inline(always)]
        || {
            let end = src[0].len() / WIDTH * WIDTH;
            rows::<T, BLOCK>(src, [&mut *yt, &mut *yb], [&mut *u, &mut *v], quantize, normalize);
            // Keep a complete eight-column NEON suffix in this scope.
            // Only the incomplete block goes back to the portable pair loop.
            #[cfg(target_arch = "aarch64")]
            if !end.is_multiple_of(BLOCK) {
                let x = end - WIDTH;
                let tail = [&src[0][x..end], &src[1][x..end]];
                let y = [&mut yt[x..end], &mut yb[x..end]];
                let uv = [&mut u[x / 2..end / 2], &mut v[x / 2..end / 2]];
                rows::<T, WIDTH>(tail, y, uv, quantize, normalize);
            }
            end
        },
    )
}
