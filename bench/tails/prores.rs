
// Retain the c3d363e3ae exhaustive oracle, adapted to the checked-in slice API.
#[cfg(test)]
mod prior_tails {
    use super::*;

    /// Levels of every coefficient of every block at `q`, and the bits they take: the coding as
    /// RDD 36 writes it down, without leaving out a coefficient.
    fn coded_plainly(blocks: &[[f32; 64]], q: u8) -> Vec<u8> {
        let inv = 1.0 / (4.0 * qscale(q) as f32);
        let mut s = Writer::new();
        encode_dc(&mut s, blocks, inv);
        let (mut run, mut run_ctx, mut lev_ctx) = (0, RUN_CTX_INIT, LEVEL_CTX_INIT);
        for &nat in &SCAN_PROGRESSIVE[1..] {
            for b in blocks {
                let v = b[nat as usize] * inv;
                let a = (v.abs() + AC_ROUND) as u32;
                if a == 0 {
                    run += 1;
                    continue;
                }
                s.put_cw(RUN_CB[run_ctx.min(15) as usize], run);
                s.put_cw(LEVEL_CB[lev_ctx.min(9) as usize], a - 1);
                s.put((v < 0.0) as u32, 1);
                (run_ctx, lev_ctx, run) = (run, a, 0);
            }
        }
        s.finish()
    }

    /// Whatever part of the slices the search looks at, the frame is the one an encoder makes
    /// that measures all of every slice at each quantiser.
    #[test]
    fn the_search_leaves_out_nothing_that_matters() {
        let (w, h, mbs) = (256usize, 48usize, 8);
        let mut seed = 11u32;
        let mut noise = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        let mut searched = Vec::new();
        for detail in [1, 60, 900] {
            let mut f = Frame::new(w as u32, h as u32, ChromaFormat::Yuv422, 10, false).unwrap();
            for (i, s) in f.y.iter_mut().enumerate() {
                // one colour on the left, noise on the right, an edge between
                *s = if i % w < 100 { 500 } else { (60 + noise() % detail) as u16 };
            }
            for (i, (b, r)) in f.cb.iter_mut().zip(&mut f.cr).enumerate() {
                *b = if i % (w / 2) < 70 { 512 } else { (400 + noise() % detail.min(300)) as u16 };
                *r = 300 + (i / 64) as u16;
            }
            let jobs: Vec<(usize, usize)> = (0..h / 16).flat_map(|y| (0..w / 16 / mbs).map(move |x| (x * mbs, y))).collect();
            for bits_per_mb in [20, 60, 150, 400, 2000] {
                let src = Source { frame: &f, w, h, cw: w / 2, chroma444: false, scale: 4.0, alpha: false, bits_per_mb };
                let slices: Vec<SliceData> = jobs.iter().map(|&(x, y)| prepare_slice(&src, x, y, mbs)).collect();
                let n = slices.len();
                let all: Vec<[Vec<[f32; 64]>; 3]> = jobs
                    .iter()
                    .map(|&(x, y)| {
                        let block = |p: &[u16], stride, x, y| load_block(p, stride, h, x, y, 4.0);
                        let chroma = |p| (0..mbs * 2).map(|i| block(p, w / 2, x * 8 + i / 2 * 8, y * 16 + i % 2 * 8)).collect();
                        let luma = (0..mbs * 4).map(|i| block(&f.y, w, x * 16 + i / 4 * 16 + i % 2 * 8, y * 16 + i / 2 % 2 * 8)).collect();
                        [luma, chroma(&f.cb), chroma(&f.cr)]
                    })
                    .collect();
                let coded = |i: usize, q| -> [Vec<u8>; 3] { std::array::from_fn(|c| coded_plainly(&all[i][c], q)) };
                let size = |i: usize, q| coded(i, q).iter().map(Vec::len).sum::<usize>() as u64 * 8;
                let budget = (u64::from(bits_per_mb) * (w * h / 256) as u64).saturating_sub(8 * (36 + n * 8) as u64);
                let total = |q| (0..n).map(|i| size(i, q)).sum::<u64>();
                let q = (Q_MIN..=Q_MAX).find(|&q| total(q) <= budget).unwrap_or(Q_MAX);
                let mut left = budget.saturating_sub(total(q));
                let finer = q > Q_MIN && left > 0;
                let expected: Vec<Vec<u8>> = (0..n)
                    .map(|i| {
                        let more = if finer { size(i, q - 1).saturating_sub(size(i, q)) } else { u64::MAX };
                        let q = if more <= left { q - 1 } else { q };
                        left -= if more <= left { more } else { 0 };
                        let [y, cb, cr] = coded(i, q);
                        let mut out = vec![6 << 3, q];
                        out.extend_from_slice(&(y.len() as u16).to_be_bytes());
                        out.extend_from_slice(&(cb.len() as u16).to_be_bytes());
                        out.extend(y);
                        out.extend(cb);
                        out.extend(cr);
                        out
                    })
                    .collect();
                searched.push(q);
                let qs = choose_quantisers(&slices, &src, w * h / 256, true);
                let actual: Vec<_> = slices.iter().zip(qs).map(|(sd, q)| write_slice(sd, q)).collect();
                assert!(actual == expected, "detail {detail}, {bits_per_mb} bits, quantiser {q}");
            }
        }
        searched.sort_unstable();
        searched.dedup();
        assert!(searched[0] == Q_MIN && searched.len() > 4, "the cases must need searches of many lengths: {searched:?}");
    }
}
