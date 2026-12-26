//! Independent stereo Schroeder networks. Work in contiguous runs of
//! one delay line at a time, preserving sample and comb summation order.

use super::{Params, reverb_params};

const COMBS: [usize; 8] = [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617];
const ALLPASS: [usize; 4] = [556, 441, 341, 225];
const SPREAD: usize = 23;
const BLOCK: usize = 8192;

struct Channel {
    combs: [(Vec<f64>, f64); 8],
    diffusers: [Vec<f64>; 4],
    sum: Vec<f64>,
}

impl Channel {
    fn new(scale: f64, spread: usize, frames: usize) -> Self {
        // A line longer than the input cannot wrap during this call.
        let line = |n: usize| vec![0.0; (((n + spread) as f64 * scale) as usize).clamp(1, frames)];
        Self { combs: COMBS.map(|n| (line(n), 0.0)), diffusers: ALLPASS.map(line), sum: vec![0.0; frames.min(BLOCK)] }
    }

    fn run(&mut self, start: usize, mono: &[f64], fb: f64, damp: f64, apg: f64) {
        let sum = &mut self.sum[..mono.len()];
        sum.fill(0.0);
        for (line, filter) in &mut self.combs {
            runs(line, start, mono.len(), |slots, at| {
                for ((slot, out), &x) in slots.iter_mut().zip(&mut sum[at..]).zip(&mono[at..]) {
                    let y = *slot;
                    *filter = y * (1.0 - damp) + *filter * damp;
                    *slot = x + *filter * fb;
                    *out += y;
                }
            });
        }
        for line in &mut self.diffusers {
            runs(line, start, mono.len(), |slots, at| {
                for (slot, out) in slots.iter_mut().zip(&mut sum[at..]) {
                    let y = -*out + *slot;
                    *slot = *out + *slot * apg;
                    *out = y;
                }
            });
        }
    }
}

/// Split only at ring wraps. All lines start cleared at the same instant.
fn runs(line: &mut [f64], start: usize, frames: usize, mut visit: impl FnMut(&mut [f64], usize)) {
    let mut pos = start % line.len();
    let mut at = 0;
    while at < frames {
        let take = (line.len() - pos).min(frames - at);
        visit(&mut line[pos..pos + take], at);
        at += take;
        pos = 0;
    }
}

pub(super) fn process(params: &Params, buf: &mut [f32], sr: f64) {
    let (fb, damp, apg, pre) = reverb_params(params);
    // A non-finite coefficient can excite a line even on zero input.
    if !fb.is_finite() || !damp.is_finite() || !apg.is_finite() {
        return scalar(params, buf, sr);
    }
    let dry = (params.f("dryOut") / 100.0) as f32;
    let wet = (params.f("wetOut") / 100.0) as f32;
    let mix = |sample: f32, signal: f64| sample * dry + signal as f32 * wet * 3.0;
    let scale = sr / 44100.0;
    let first_echo = ((COMBS[0] as f64 * scale) as usize).max(1);
    let stereo = buf.as_chunks_mut::<2>().0;
    let active = stereo.len().saturating_sub((pre * sr).round() as usize);

    // One mono f64 per active frame replaces the full stereo f32 copy.
    // Neither pre-delay nor initial zero excitation changes a cleared line.
    let excitation = |p: &[f32; 2]| (f64::from(p[0]) + f64::from(p[1])) * 0.5 * 0.03;
    let start = stereo[..active].iter().position(|p| excitation(p) != 0.0).unwrap_or(active);
    let input = if active - start > first_echo { &stereo[start..active] } else { &[] };
    let mono: Vec<f64> = input.iter().map(excitation).collect();
    let (prefix, tail) = stereo.split_at_mut(stereo.len() - mono.len());
    for pair in prefix {
        *pair = pair.map(|v| mix(v, 0.0));
    }
    if mono.is_empty() {
        return;
    }

    let mut left = Channel::new(scale, 0, mono.len());
    let mut right = Channel::new(scale, SPREAD, mono.len());
    for (block, (input, output)) in mono.chunks(BLOCK).zip(tail.chunks_mut(BLOCK)).enumerate() {
        let start = block * BLOCK;
        if input.len() == BLOCK && rayon::current_num_threads() > 1 {
            rayon::join(|| left.run(start, input, fb, damp, apg), || right.run(start, input, fb, damp, apg));
        } else {
            left.run(start, input, fb, damp, apg);
            right.run(start, input, fb, damp, apg);
        }
        for ((pair, &l), &r) in output.iter_mut().zip(&left.sum).zip(&right.sum) {
            *pair = [mix(pair[0], l), mix(pair[1], r)];
        }
    }
}

// Original sample-major recurrence for exceptional inputs and differential tests.
fn scalar(params: &Params, buf: &mut [f32], sr: f64) {
    let (fb, damp, apg, pre) = reverb_params(params);
    let dry = (params.f("dryOut") / 100.0) as f32;
    let wet = (params.f("wetOut") / 100.0) as f32;
    let k = sr / 44100.0;
    let pre_n = (pre * sr).round() as usize;
    let n = buf.len() / 2;
    let src = buf.to_vec();
    for ch in 0..2 {
        let spread = if ch == 1 { SPREAD } else { 0 };
        let mut combs: Vec<(Vec<f64>, usize, f64)> = COMBS.iter().map(|&l| (vec![0.0; (((l + spread) as f64 * k) as usize).max(1)], 0, 0.0)).collect();
        let mut aps: Vec<(Vec<f64>, usize)> = ALLPASS.iter().map(|&l| (vec![0.0; (((l + spread) as f64 * k) as usize).max(1)], 0)).collect();
        for i in 0..n {
            let x = if i >= pre_n { (src[(i - pre_n) * 2] as f64 + src[(i - pre_n) * 2 + 1] as f64) * 0.5 * 0.03 } else { 0.0 };
            let mut out = 0.0;
            for (line, pos, filt) in combs.iter_mut() {
                let y = line[*pos];
                *filt = y * (1.0 - damp) + *filt * damp;
                line[*pos] = x + *filt * fb;
                *pos = (*pos + 1) % line.len();
                out += y;
            }
            for (line, pos) in aps.iter_mut() {
                let b = line[*pos];
                let y = -out + b;
                line[*pos] = out + b * apg;
                *pos = (*pos + 1) % line.len();
                out = y;
            }
            buf[i * 2 + ch] = src[i * 2 + ch] * dry + out as f32 * wet * 3.0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::num;

    fn settings(delay_ms: f64, decay: f64) -> Params {
        let spec = crate::find("ec.audio.reverb").unwrap();
        let mut p = Params { values: spec.params.iter().map(|v| (v.id.to_string(), v.default.clone())).collect() };
        for (id, value) in [("reverbTime", delay_ms), ("decay", decay), ("wetOut", 82.0), ("dryOut", 35.0)] {
            p.values.insert(id.into(), num(value));
        }
        p
    }

    fn compare(p: &Params, input: &[f32], rate: u32) {
        let mut expected = input.to_vec();
        scalar(p, &mut expected, f64::from(rate));
        let mut actual = input.to_vec();
        super::super::process("ec.audio.reverb", p, &mut actual, rate, 0.0);
        for (i, (&a, &b)) in actual.iter().zip(&expected).enumerate() {
            assert_eq!(a.to_bits(), b.to_bits(), "channel sample {i}, rate {rate}, length {}", input.len());
        }
    }

    #[test]
    fn wet_channels_match_sample_order_across_wraps_and_partial_blocks() {
        let sample = |i: usize| match i {
            0..=112 => [-0.0, 0.0],
            113 => [0.75, -0.1875],
            _ => [((i * 73 % 239) as f32 - 119.0) / 113.0, ((i * 7 % 103) as f32 - 39.0) / 71.0],
        };
        let input: Vec<f32> = (0..3 * BLOCK + 341).flat_map(sample).collect();
        for (rate, pre, decay) in [(8000, 0.0, 0.0), (44100, 2.125, 25.0), (48000, 100.0, 100.0), (47999, 17.25, 83.0)] {
            let p = settings(pre, decay);
            compare(&p, &input, rate);
        }
    }

    #[test]
    fn first_return_and_silent_excitation_keep_the_dry_mix() {
        let mut p = settings(0.0, 100.0);
        p.values.insert("dryOut".into(), num(0.0));
        let mut impulse = vec![0.0; 2 * (COMBS[0] + SPREAD + 2)];
        impulse[0] = 1.0;
        for n in [COMBS[0] - 1, COMBS[0], COMBS[0] + 1, COMBS[0] + SPREAD + 1] {
            compare(&p, &impulse[..n * 2], 44100);
        }
        let mut ringing = impulse.clone();
        process(&p, &mut ringing, 44100.0);
        assert!(ringing.iter().any(|v| *v != 0.0));
        compare(&settings(5000.0, 99.0), &impulse, 48000);
        let cancelled: Vec<f32> = (0..4099).flat_map(|i| [i as f32, -(i as f32)]).collect();
        compare(&settings(0.0, 35.0), &cancelled, 8000);
    }
}
