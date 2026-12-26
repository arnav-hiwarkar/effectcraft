//! Cold-job recurrence census only. Signatures never reach a renderer, cache or muxer.

use std::collections::HashMap;
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use effectcraft_project::render_queue::{Channels, CodecProfile, FieldRender, OutputFormat, RateControlMode};
use effectcraft_project::{Comp, LayerSource, Value};
use effectcraft_render::EvalCtx;
use web_time::Instant;

use crate::{Cx, JobRenderer};

pub(crate) struct Probe {
    /// Index of the first occurrence, or an unknown slot (never compact the timeline).
    first: Vec<Option<usize>>,
    unknown_frames: usize,
    walk_us: u128,
    pub(crate) hits: Arc<[AtomicBool]>,
}

impl Probe {
    pub(crate) fn start(job: &Cx, comp: &Comp, total: u64, keyint: u32) -> Option<Self> {
        if cfg!(target_arch = "wasm32") || !std::env::var("EFFECTCRAFT_LOOP_GOP").is_ok_and(|v| v == "1") {
            return None;
        }
        let start = Instant::now();
        let k = u64::from(keyint);
        if k == 0 || total > 4096 {
            let _ = writeln!(std::io::stderr(), "loop_gop status=outside_window frames={total} k={k}");
            return None;
        }
        if job.output.format != OutputFormat::Hevc
            || job.output.codec.rate_control != RateControlMode::Quality
            || job.output.codec.profile != CodecProfile::Main
            || job.output.channels != Channels::Rgb
            || job.settings.field_render != FieldRender::Off
            || job.choice().is_none_or(|c| c.renderer != JobRenderer::Cpu)
            || !job.sound()
            || comp.layers.len() > 8
            || !job.gop_hold_source(comp)
            || comp.layers.iter().any(|l| !matches!(l.source, LayerSource::Solid { .. }) || l.effects().is_some_and(|fx| !fx.children.is_empty()))
        {
            let _ = writeln!(std::io::stderr(), "loop_gop status=unsupported frames={total} k={k}");
            return None;
        }
        // Static state and property order are fixed for the job. Only transform properties
        // may animate. Bound each frame to one held key, eight flags and 16 numeric values.
        let mut animated = Vec::new();
        for layer in &comp.layers {
            if layer.props.any_prop(&mut |p| {
                if p.is_animated() {
                    animated.push((layer, p));
                }
                animated.len() > 16
            }) {
                let _ = writeln!(std::io::stderr(), "loop_gop status=property_limit frames={total} k={k}");
                return None;
            }
        }
        let mut seen = HashMap::new();
        let mut first = Vec::new();
        let mut unknown_frames = 0;
        for group in 0..total / k {
            let mut signature = Vec::new();
            let before = unknown_frames;
            for i in group * k..(group + 1) * k {
                if job.options.stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
                    return None;
                }
                let Some(key) = job.held_key(comp, i) else {
                    unknown_frames += 1;
                    continue;
                };
                signature.push(key);
                let t = job.settings.frame_time(comp, i);
                let ctx = EvalCtx::new(&job.project, job.job.comp, comp, t);
                signature.extend(comp.layers.iter().map(|l| u64::from(l.is_active_at(t))));
                for &(layer, prop) in &animated {
                    let value = ctx.value(layer, prop);
                    let components: &[f64] = match &value {
                        Value::Scalar(x) => std::slice::from_ref(x),
                        Value::Vec2(x) => x,
                        Value::Vec3(x) => x,
                        _ => {
                            unknown_frames += 1;
                            break;
                        }
                    };
                    if !components.iter().all(|x| x.is_finite()) {
                        unknown_frames += 1;
                        break;
                    }
                    signature.push(components.len() as u64);
                    signature.extend(components.iter().map(|x| x.to_bits()));
                }
            }
            // HashMap compares every word, including interior frames, on a hash collision.
            let id = (before == unknown_frames).then(|| *seen.entry(signature).or_insert(first.len()));
            first.push(id);
        }
        drop(seen);
        let hits = (0..first.len()).map(|_| AtomicBool::new(false)).collect();
        Some(Self { first, unknown_frames, walk_us: start.elapsed().as_micros(), hits })
    }

    pub(crate) fn report(&self, job: &Cx, workers: usize, total: u64, keyint: u32) {
        if !job.sound() || job.options.stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
            let _ = writeln!(std::io::stderr(), "loop_gop status=invalid");
            return;
        }
        // No kept runs or restarts. Group j belongs to worker j % workers throughout.
        let mut actual = vec![0_usize; workers];
        let mut previous = vec![0_usize; workers];
        let (mut unknown, mut distinct, mut adjacent, mut outside_both, mut unserved) = (0, 0, 0, 0, 0);
        for (j, &id) in self.first.iter().enumerate() {
            let lane = j % workers;
            let hit = self.hits[j].load(Ordering::Relaxed);
            actual[lane] += usize::from(hit);
            let Some(seed) = id else {
                unknown += 1;
                continue;
            };
            if seed == j {
                distinct += 1;
                continue;
            }
            let prior = self.first[j - 1];
            let worker = j.checked_sub(workers).map(|i| self.first[i]);
            adjacent += usize::from(prior == id);
            previous[lane] += usize::from(worker == Some(id));
            // An unknown predecessor cannot establish a mismatch. A lane without a
            // predecessor cannot hit. Count true cache misses separately from predictions.
            if prior.is_some() && prior != id {
                unserved += usize::from(!hit);
                outside_both += usize::from(worker.is_none_or(|p| p.is_some() && p != id));
            }
        }
        let full = self.first.len();
        let tail = total % u64::from(keyint);
        let repeats = full - distinct - unknown;
        let _ = writeln!(
            std::io::stderr(),
            "loop_gop status=observed k={keyint} workers={workers} full={full} tail_frames={tail} unknown_frames={} unknown_groups={unknown} \
             distinct={distinct} repeats={repeats} adjacent={adjacent} previous_by_worker={previous:?} actual_hits_by_worker={actual:?} \
             outside_both={outside_both} nonadjacent_without_hit={unserved} walk_us={}",
            self.unknown_frames, self.walk_us
        );
    }
}
