// Old and new conversion loops side by side: equality first, then ns per pixel on one thread.
use std::{hint::black_box, time::Instant};
type Px = [f32; 4];
const WHOLE: f32 = 8_388_608.0;
#[inline(always)]
fn whole(v: f32) -> u32 { let near = v + WHOLE; (near.to_bits() - WHOLE.to_bits()).wrapping_sub(u32::from(near - WHOLE > v)) }
#[inline]
fn noise(x: u32, y: u32, seed: u32) -> f32 {
    let mut h = x.wrapping_mul(0x8da6_b343) ^ y.wrapping_mul(0xd816_3841) ^ seed.wrapping_mul(0xcb1a_b31f);
    h ^= h >> 13; h = h.wrapping_mul(0x5bd1_e995); h ^= h >> 15; (h & 0x00ff_ffff) as f32 / 16_777_216.0
}
#[inline(always)]
fn up(x: u32, y: u32) -> f32 { noise(x, y, 0x5bd1_e995) * (1.0 - 2e-4) + 1e-4 }
#[inline]
fn dither_u8(v: f32, x: u32, y: u32) -> u8 { let s = v.clamp(0.0, 1.0) * 255.0; (s + up(x, y)).floor() as u8 }
#[inline(never)]
fn dither_old(px: &[Px], out: &mut [u8], y: u32, bg: [f32; 3]) {
    for (x, (o, p)) in out.as_chunks_mut::<4>().0.iter_mut().zip(px).enumerate() {
        let k = 1.0 - p[3].clamp(0.0, 1.0);
        for c in 0..3 { o[c] = dither_u8(p[c] + bg[c] * k, x as u32, y); }
        o[3] = 255;
    }
}
#[inline(never)]
fn dither_new<const N: usize>(px: &[Px], out: &mut [u8], y: u32, bg: [f32; 3]) {
    for ((x, px), out) in (0u32..).step_by(N).zip(px.as_chunks::<N>().0).zip(out.as_chunks_mut::<4>().0.as_chunks_mut::<N>().0) {
        let mut t = [0.0; N];
        for (i, t) in t.iter_mut().enumerate() { *t = up(x + i as u32, y); }
        let mut codes = [[0; 4]; N];
        for ((codes, p), t) in codes.iter_mut().zip(px).zip(t) {
            let k = 1.0 - p[3].clamp(0.0, 1.0);
            let (v, t) = ([p[0] + bg[0] * k, p[1] + bg[1] * k, p[2] + bg[2] * k, 1.0], [t, t, t, 0.5]);
            for c in 0..4 { codes[c] = whole(v[c].max(0.0).min(1.0) * 255.0 + t[c]); }
        }
        for (o, c) in out.as_flattened_mut().iter_mut().zip(codes.as_flattened()) { *o = *c as u8; }
    }
}
fn half_up(v: f32) -> f32 { let v = v + 0.5; let n = (v + WHOLE) - WHOLE; n - if n > v { 1.0 } else { 0.0 } }
#[inline(always)]
fn quant(p: Px) -> [u8; 4] {
    let na = half_up(p[3].max(0.0).min(1.0) * 255.0); let a = na * (1.0 / 255.0); let mut n = [0.0, 0.0, 0.0, na];
    for c in 0..3 { n[c] = half_up(p[c].max(0.0).min(a) * 255.0); }
    n.map(|v| v as u8)
}
struct K { ys: f32, yo: f32, rv: f32, gv: f32, gu: f32, bu: f32 }
impl K {
    #[inline(always)]
    fn rgb(&self, l: f32, u: f32, v: f32) -> [f32; 3] {
        let y = (l - self.yo) * self.ys;
        [(y + self.rv * v).clamp(0.0, 1.0), (y - self.gv * v - self.gu * u).clamp(0.0, 1.0), (y + self.bu * u).clamp(0.0, 1.0)]
    }
}
#[inline(never)]
fn rgb_old<O>(l: &[u8], uf: &Vec<f32>, vf: &Vec<f32>, k: &K, out: &mut [O], store: impl Fn(Px) -> O) {
    let rgb = |x: usize| k.rgb(l[x] as f32, uf[x], vf[x]);
    for (x, o) in out.iter_mut().enumerate() { let c = rgb(x); *o = store([c[0], c[1], c[2], 1.0]); }
}
#[inline(never)]
fn rgb_new<const N: usize, const FLOAT: bool>(l: &[u8], u: &[f32], v: &[f32], k: &K, out: &mut [[u8; 4]], outf: &mut [Px]) {
    let n = l.len() / N;
    for b in 0..n {
        let (l, u, v) = (&l.as_chunks::<N>().0[b], &u.as_chunks::<N>().0[b], &v.as_chunks::<N>().0[b]);
        let mut c = [[0.0; N]; 3];
        for i in 0..N { [c[0][i], c[1][i], c[2][i]] = k.rgb(l[i] as f32, u[i], v[i]); }
        if FLOAT {
            for (i, o) in outf.as_chunks_mut::<N>().0[b].iter_mut().enumerate() { *o = [c[0][i], c[1][i], c[2][i], 1.0]; }
        } else {
            let level = |v: f32| whole(v * 255.0 + 0.5);
            let mut px = [0; N];
            for i in 0..N { px[i] = level(c[0][i]) | level(c[1][i]) << 8 | level(c[2][i]) << 16 | 255 << 24; }
            for (o, p) in out.as_chunks_mut::<N>().0[b].iter_mut().zip(px) { *o = p.to_le_bytes(); }
        }
    }
}
fn time(name: &str, n: usize, mut f: impl FnMut()) {
    let mut best = f64::MAX;
    for _ in 0..7 { let t = Instant::now(); for _ in 0..400 { f(); } best = best.min(t.elapsed().as_secs_f64()); }
    println!("{name:28} {:.3} ns/px", best * 1e9 / 400.0 / n as f64);
}
fn main() {
    const W: usize = 1920;
    let bg = [0.1, 0.2, 0.3];
    let px: Vec<Px> = (0..W as u32).map(|i| { let a = if i % 5 == 0 { noise(i, 9, 9) } else { 1.0 }; [noise(i, 1, 1) * a, noise(i, 2, 1) * a, noise(i, 3, 1) * a, a] }).collect();
    let (mut a, mut b) = (vec![0u8; W * 4], vec![0u8; W * 4]);
    // Every threshold of an 8K frame, with values around it.
    for y in 0..4320 {
        let p: Vec<Px> = (0..W as u32).map(|x| { let t = up(x, y); let c = (x * 7 + y) % 255; let e = [0.0, 1e-5, -1e-5, 3e-5][(x % 4) as usize]; [(c as f32 + 1.0 - t + e) / 255.0, noise(x, y, 3), f32::NAN, 1.0] }).collect();
        dither_old(&p, &mut a, y, bg); dither_new::<8>(&p, &mut b, y, bg); assert_eq!(a, b);
    }
    println!("dither equal");
    time("dither old", W, || dither_old(black_box(&px), &mut a, 7, bg));
    time("dither new 4", W, || dither_new::<4>(black_box(&px), &mut b, 7, bg));
    time("dither new 8", W, || dither_new::<8>(black_box(&px), &mut b, 7, bg));
    time("dither new 16", W, || dither_new::<16>(black_box(&px), &mut b, 7, bg));
    let k = K { ys: 1.0 / 219.0, yo: 16.0, rv: 1.5748, gv: 0.468_124_3, gu: 0.187_324_27, bu: 1.8556 };
    let (mut o, mut n, mut of, mut nf) = (vec![[0u8; 4]; 256], vec![[0u8; 4]; 256], vec![[0f32; 4]; 256], vec![[0f32; 4]; 256]);
    let l: Vec<u8> = (0..=255).collect();
    for u in 0..=255 { for v in 0..=255 {
        let c = |v: i32| vec![(v as f32 - 128.0) / 224.0; 256];
        let (u, v) = (c(u), c(v));
        rgb_old(&l, &u, &v, &k, &mut o, quant); rgb_new::<16, false>(&l, &u, &v, &k, &mut n, &mut []); assert_eq!(o, n);
        rgb_old(&l, &u, &v, &k, &mut of, |p| p); rgb_new::<16, true>(&l, &u, &v, &k, &mut [], &mut nf);
        assert!(of.as_flattened().iter().zip(nf.as_flattened()).all(|(a, b)| a.to_bits() == b.to_bits()));
    } }
    println!("rgb equal for all 2^24 codes");
    let l: Vec<u8> = (0..W).map(|i| (i * 7919 % 256) as u8).collect();
    let ch = |s| (0..W as u32).map(|i| noise(i, s, 5) - 0.5).collect::<Vec<f32>>();
    let (u, v, mut o, mut of) = (ch(1), ch(2), vec![[0u8; 4]; W], vec![[0f32; 4]; W]);
    time("yuv to rgba8 old", W, || rgb_old(black_box(&l), &u, &v, &k, &mut o, quant));
    time("yuv to rgba8 new 8", W, || rgb_new::<8, false>(black_box(&l), &u, &v, &k, &mut o, &mut []));
    time("yuv to rgba8 new 16", W, || rgb_new::<16, false>(black_box(&l), &u, &v, &k, &mut o, &mut []));
    time("yuv to rgba8 new 32", W, || rgb_new::<32, false>(black_box(&l), &u, &v, &k, &mut o, &mut []));
    time("yuv to f32 old", W, || rgb_old(black_box(&l), &u, &v, &k, &mut of, |p| p));
    time("yuv to f32 new 16", W, || rgb_new::<16, true>(black_box(&l), &u, &v, &k, &mut [], &mut of));
}
