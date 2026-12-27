//! Optional integrated loudness for native WAV/AIFF delivery. ITU-R BS.1770-5
//! Annex 1, tables 1 and 2 (48 kHz only) and equations 4–7. The ceiling is
//! on PCM samples. There is no oversampled true-peak measurement here.

use std::collections::VecDeque;
use std::hash::{DefaultHasher, Hasher};
use std::sync::atomic::Ordering;

use super::PcmBlock;
use crate::pipeline::Stage;
use crate::resources::{Grant, try_acquire};
use crate::{Cx, ExportError, Result, State};

pub(super) const TARGET: &str = "EFFECTCRAFT_PCM_LUFS";
const RATE: usize = 48_000;
const HOP: usize = RATE / 10;

#[derive(Default)]
struct Channel {
    shelf: [f64; 2],
    highpass: [f64; 2],
    peak: f64,
}

impl Channel {
    fn weight(&mut self, x: f64) -> f64 {
        let y = 1.53512485958697 * x + self.shelf[0];
        self.shelf[0] = -2.69169618940638 * x + 1.69065929318241 * y + self.shelf[1];
        self.shelf[1] = 1.19839281085285 * x - 0.73248077421585 * y;
        let z = y + self.highpass[0];
        self.highpass[0] = -2.0 * y + 1.99004745483398 * z + self.highpass[1];
        self.highpass[1] = y - 0.99007225036621 * z;
        z
    }

    // One second per call except the final partial block. Filter through
    // gaps so that the preceding transient can still enter the next gate.
    fn measure(&mut self, source: Option<&[f32]>, frames: usize, stride: usize, offset: usize) -> Result<[f64; 10]> {
        let mut energy = [0.0; 10];
        if source.is_none() && self.shelf == [0.0; 2] && self.highpass == [0.0; 2] {
            return Ok(energy);
        }
        for i in 0..frames {
            let x = source.map_or(0.0, |v| f64::from(v[i * stride + offset]));
            if !x.is_finite() {
                return Err(ExportError::Encode("Non-finite PCM in loudness analysis".into()));
            }
            self.peak = self.peak.max(x.abs());
            let y = self.weight(x);
            energy[i / HOP] += y * y;
        }
        Ok(energy)
    }
}

#[derive(Default)]
struct Meter {
    left: Channel,
    right: Channel,
    last: [f64; 4],
    hops: usize,
    gates: Vec<f64>,
}

impl Meter {
    fn push(&mut self, block: &PcmBlock, stereo: bool, parallel: bool) -> Result<()> {
        let source = block.samples.as_deref();
        let frames = block.frames;
        let (left, right) = if stereo {
            let (l, r) = (&mut self.left, &mut self.right);
            let mut left = || l.measure(source, frames, 2, 0);
            let mut right = || r.measure(source, frames, 2, 1);
            let (a, b) = if parallel { rayon::join(left, right) } else { (left(), right()) };
            (a?, b?)
        } else {
            (self.left.measure(source, frames, 1, 0)?, [0.0; 10])
        };
        // Drop the final incomplete 100 ms interval only after peak metering.
        for i in 0..frames / HOP {
            self.last[self.hops % 4] = left[i] + right[i];
            self.hops += 1;
            if self.hops >= 4 {
                self.gates.push(self.last.iter().sum::<f64>() / (4 * HOP) as f64);
            }
        }
        Ok(())
    }

    fn integrated(&self) -> Option<f64> {
        let mean = |threshold: f64| {
            let mut sum = 0.0;
            let mut count = 0usize;
            for &energy in &self.gates {
                if energy > threshold {
                    sum += energy;
                    count += 1;
                }
            }
            if count == 0 { None } else { Some(sum / count as f64) }
        };
        let absolute = 10f64.powf((-70.0 + 0.691) / 10.0);
        let relative = mean(absolute)? / 10.0;
        Some(-0.691 + 10.0 * mean(absolute.max(relative))?.log10())
    }

    fn gain(&self, target: f64) -> (f64, String) {
        let level = self.integrated();
        let requested = level.map_or(1.0, |l| 10f64.powf((target - l) / 20.0));
        let peak = self.left.peak.max(self.right.peak);
        let gain = requested.min(10f64.powf(-1.0 / 20.0) / peak);
        let input = level.map_or_else(|| "no gated programme".into(), |l| format!("{l:.2} LUFS input"));
        let limit = if gain < requested { ", sample peak limited to -1 dBFS" } else { "" };
        (gain, format!("{input}, target {target:.2} LUFS, gain {:+.2} dB{limit}", 20.0 * gain.log10()))
    }
}

// A short job can retain its actual mix. Longer jobs re-mix at identical
// boundaries and refuse a changed block before publishing any file.
fn fingerprint(block: &PcmBlock) -> u64 {
    let mut hash = DefaultHasher::new();
    if let Some(samples) = &block.samples {
        for x in samples {
            hash.write_u32(x.to_bits());
        }
    }
    hash.finish()
}

pub(super) struct Normalization {
    gain: f64,
    channels: u8,
    cache: VecDeque<PcmBlock>,
    fingerprints: VecDeque<u64>,
    _memory: Option<Grant>,
}

impl Normalization {
    pub(super) fn prepare(job: &Cx, st: &mut State, start: i64, frames: u64) -> Result<Option<Self>> {
        let Some(setting) = std::env::var_os(TARGET) else { return Ok(None) };
        let target = setting
            .to_str()
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|v| (-60.0..=-1.0).contains(v))
            .ok_or_else(|| ExportError::Unsupported(format!("{TARGET} requires a target between -60 and -1 LUFS")))?;
        let channels = job.output.audio_channels;
        if job.output.audio_sample_rate != RATE as u32 || !matches!(channels, 1 | 2) || frames > RATE as u64 * 86_400 {
            return Err(ExportError::Unsupported(format!("{TARGET} requires mono or stereo 48 kHz PCM of at most 24 hours")));
        }
        let bytes = frames * u64::from(channels) * 4;
        let memory = if bytes <= 32 << 20 { try_acquire(0, bytes as usize, 0) } else { None };
        let mut cache = VecDeque::new();
        let mut fingerprints = VecDeque::new();
        let mut meter = Meter::default();
        for done in (0..frames).step_by(RATE) {
            st.advance(0)?;
            if job.options.stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
                return Err(ExportError::Cancelled);
            }
            job.timed(Stage::Audio, || -> Result<()> {
                let n = (frames - done).min(RATE as u64) as usize;
                let block = PcmBlock::read(job, start + done as i64, n, RATE as u32, channels);
                let parallel = channels == 2 && n >= HOP && job.cpu_cap().is_none_or(|n| n >= 2) && rayon::current_num_threads() > 1;
                let workers = if parallel { try_acquire(2, 0, 0) } else { None };
                meter.push(&block, channels == 2, workers.is_some())?;
                drop(workers);
                if memory.is_some() {
                    cache.push_back(block);
                } else {
                    fingerprints.push_back(fingerprint(&block));
                }
                Ok(())
            })?;
        }
        let (gain, summary) = meter.gain(target);
        let _ = job.pcm_level.set(summary);
        Ok(Some(Self { gain, channels, cache, fingerprints, _memory: memory }))
    }

    pub(super) fn next(&mut self, job: &Cx, sample: i64, frames: usize) -> Result<PcmBlock> {
        let mut block = if let Some(block) = self.cache.pop_front() {
            block
        } else {
            let block = PcmBlock::read(job, sample, frames, RATE as u32, self.channels);
            if self.fingerprints.pop_front() != Some(fingerprint(&block)) {
                return Err(ExportError::Encode("PCM changed after loudness analysis".into()));
            }
            block
        };
        if let Some(samples) = &mut block.samples {
            for x in samples {
                *x = (f64::from(*x) * self.gain) as f32;
            }
        }
        Ok(block)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(frames: usize, samples: Option<Vec<f32>>) -> PcmBlock {
        PcmBlock { frames, samples, folded: Default::default() }
    }

    #[test]
    fn parallel_stereo_filters_keep_history_through_an_elided_gap() {
        let mut samples = vec![0.0; RATE * 2];
        samples[RATE * 2 - 2] = 0.75;
        samples[RATE * 2 - 1] = -0.5;
        let impulse = block(RATE, Some(samples));
        let mut parallel = Meter::default();
        let mut serial = Meter::default();
        parallel.push(&impulse, true, true).unwrap();
        serial.push(&impulse, true, false).unwrap();
        parallel.push(&block(RATE, None), true, true).unwrap();
        serial.push(&block(RATE, Some(vec![0.0; RATE * 2])), true, false).unwrap();
        assert_eq!(serial.gates, parallel.gates);
        assert!(parallel.gates[10] > 0.0, "the first window wholly inside the gap includes the filter tail");
        assert_eq!(serial.gain(-23.0), parallel.gain(-23.0));
    }

    #[test]
    fn complete_windows_measure_a_reference_level_and_incomplete_ones_only_limit_peak() {
        // Original 1 kHz calibration sine at -20 dBFS peak, one channel.
        let sine = |n: usize| (0..n).map(|i| (std::f64::consts::TAU * i as f64 / 48.0).sin() as f32 * 0.1).collect::<Vec<_>>();
        let mut short = Meter::default();
        short.push(&block(4 * HOP - 1, Some(sine(4 * HOP - 1))), false, false).unwrap();
        assert!(short.integrated().is_none());
        let mut measured = Meter::default();
        let mut samples = sine(5 * HOP);
        samples.push(1.0);
        measured.push(&block(samples.len(), Some(samples)), false, false).unwrap();
        assert_eq!(measured.gates.len(), 2);
        assert!((measured.integrated().unwrap() + 23.0).abs() < 0.1);
        assert!(measured.gain(-14.0).0 < 1.0, "the final sample prevents a boost");
    }

    #[test]
    fn silence_and_quiet_background_do_not_dilute_a_gated_programme() {
        let mut meter = Meter::default();
        meter.push(&block(RATE, None), false, false).unwrap();
        assert!(meter.integrated().is_none());
        assert_eq!(meter.gain(-23.0).0, 1.0);
        meter.gates.push(0.1);
        let loud = meter.integrated();
        meter.gates.extend([1e-10, 1e-5]);
        assert_eq!(meter.integrated(), loud);
        assert!(meter.push(&block(1, Some(vec![f32::NAN])), false, false).is_err());
    }
}
