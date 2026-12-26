//! CPU effects independent of pixel position, neighbourhood and the effect host.

use effectcraft_raster::Px;
use rayon::prelude::*;

use crate::color::Pipe;
use crate::layers::Colours;
use crate::{Buf, FxStep, Image};

/// Output alpha depends on input alpha alone. Each output colour channel depends
/// only on its own input and alpha. This survives premultiplication, clamping
/// to rounded alpha, and composition of any number of these operations.
fn independent(step: &FxStep) -> bool {
    match step.spec.id {
        "ec.channel.invert" => matches!(step.ctx.params.e("channel"), 0..=3 | effectcraft_effects::INVERT_ALPHA),
        "ec.stylize.ccthreshold" => matches!(step.ctx.params.e("channel"), 1 | 3),
        "ec.channel.arithmetic"
        | "ec.channel.removecolormatting"
        | "ec.color.brightnesscontrast"
        | "ec.color.cccoloroffset"
        | "ec.color.curves"
        | "ec.color.exposure"
        | "ec.color.gammapedestalgain"
        | "ec.color.levels"
        | "ec.color.levelsic"
        | "ec.color.psarbitrarymap"
        | "ec.stylize.ccthresholdrgb"
        | "ec.stylize.posterize"
        | "ec.stylize.strobe"
        | "ec.utility.cineon"
        | "ec.utility.hdrcompander" => true,
        id => id.starts_with("ec.control."),
    }
}

/// Evaluate the actual effects, including every intermediate rounding. The
/// dimensions and origin are immaterial for these effects.
fn evaluate(pipe: Pipe, steps: &[FxStep], data: Vec<Px>) -> Vec<Px> {
    let img = Image { width: data.len() as u32, height: 1, data };
    let input = Buf { img, offset: [0.0; 2], scale: 1.0 };
    steps
        .iter()
        .fold(input, |part, step| {
            let mut part = effectcraft_effects::apply(step.spec, &step.ctx, part);
            pipe.quantize(&mut part.img);
            part
        })
        .img
        .data
}

/// All opaque input codes in one ramp. A grey pixel carries three independent
/// queries, even if an effect changes alpha midway through the stack.
struct Channels {
    levels: f32,
    ramp: Vec<Px>,
    clear: Px,
}

impl Channels {
    fn new(pipe: Pipe, steps: &[FxStep], pixels: usize) -> Option<Self> {
        let levels = pipe.levels?;
        if pixels < 16 * (levels as usize + 1) || !steps.iter().all(independent) {
            return None;
        }
        let mut data: Vec<_> = (0..=levels as usize)
            .map(|n| {
                let v = n as f32 * (1.0 / levels);
                [v, v, v, 1.0]
            })
            .collect();
        data.push([0.0; 4]);
        let mut ramp = evaluate(pipe, steps, data);
        let clear = ramp.pop()?;
        Some(Self { levels, ramp, clear })
    }

    #[inline]
    fn get(&self, p: Px) -> Option<Px> {
        if p[3] != 1.0 {
            return (p.map(f32::to_bits) == [0; 4]).then_some(self.clear);
        }
        // An effect can follow a mask or resample. Never round its input
        // early, even by one ulp. The bit check rejects NaN and infinities too.
        let codes = [p[0], p[1], p[2]].map(|v| (v * self.levels + 0.5) as u16);
        if !(0..3).all(|i| (codes[i] as f32 * (1.0 / self.levels)).to_bits() == p[i].to_bits() && codes[i] as f32 <= self.levels) {
            return None;
        }
        let [r, g, b] = codes.map(usize::from);
        Some([self.ramp[r][0], self.ramp[g][1], self.ramp[b][2], self.ramp[r][3]])
    }
}

/// As on the canvas, work on each distinct colour once if there is enough repetition.
fn by_colour(pipe: Pipe, steps: &[FxStep], pixels: &mut [Px]) {
    let n = pixels.len();
    if n == 0 {
        return;
    }
    match Colours::of(pixels, n, 0..n) {
        Some(mut colours) => {
            colours.each = evaluate(pipe, steps, colours.each);
            colours.spread(pixels, n, 0..n);
        }
        None => pixels.copy_from_slice(&evaluate(pipe, steps, pixels.to_vec())),
    }
}

pub(crate) fn apply(pipe: Pipe, steps: &[FxStep], mut buf: Buf) -> Buf {
    let pixels = &mut buf.img.data;
    let table = Channels::new(pipe, steps, pixels.len());
    pixels.par_chunks_mut(32 * 1024).for_each(|chunk| {
        let Some(t) = &table else {
            return by_colour(pipe, steps, chunk);
        };
        // Keep sparse antialiased edges off the hot path. If misses are
        // common, switch the rest of the chunk back to the ordinary run.
        if chunk.iter().take(32).all(|p| t.get(*p).is_none()) {
            return by_colour(pipe, steps, chunk);
        }
        let mut at = Vec::new();
        let mut other = Vec::new();
        let mut done = 0;
        for (i, p) in chunk.iter_mut().enumerate() {
            if let Some(q) = t.get(*p) {
                *p = q;
            } else {
                at.push(i);
                other.push(*p);
                if other.len() >= 256 && other.len() * 4 > i {
                    done = i + 1;
                    break;
                }
            }
        }
        if !other.is_empty() {
            by_colour(pipe, steps, &mut other);
            for (i, q) in at.into_iter().zip(other) {
                chunk[i] = q;
            }
        }
        if done != 0 {
            by_colour(pipe, steps, &mut chunk[done..]);
        }
    });
    buf
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_effects::{EffectCtx, Params, find};
    use effectcraft_keyframe::Value;
    use effectcraft_project::{BitDepth, Project};

    #[test]
    fn channel_tables_preserve_coloured_inputs_including_invert_modes() {
        let mut project = Project::default();
        project.settings.bit_depth = BitDepth::Bpc8;
        let pipe = Pipe::of(&project.settings);
        let data: Vec<_> = (0..=255u8).map(|n| effectcraft_raster::expand_u8([n, n.wrapping_mul(31), !n, 255])).collect();
        for spec in effectcraft_effects::registry().iter().filter(|s| crate::cache::pointwise_effect(s.id)) {
            let mut params = Params { values: spec.params.iter().map(|p| (p.id.to_string(), p.default.clone())).collect() };
            let channels = match spec.id {
                "ec.channel.invert" => effectcraft_effects::INVERT_ALPHA,
                "ec.stylize.ccthreshold" => 3,
                _ => 0,
            };
            for channel in 0..=channels {
                if channels > 0 {
                    params.values.insert("channel".into(), Value::Enum(channel));
                }
                let ctx = EffectCtx { params: &params, time: 0.0, layer_size: [1.0; 2], seed: 0, adjustment: false, env: Default::default() };
                let steps = [FxStep { spec, ctx }];
                if let Some(table) = Channels::new(pipe, &steps, 8192) {
                    let want = evaluate(pipe, &steps, data.clone());
                    assert!(data.iter().zip(want).all(|(p, q)| table.get(*p) == Some(q)), "{} channel {channel}", spec.id);
                }
            }
        }
    }

    #[test]
    fn channel_stack_matches_individual_effects_with_alpha_and_off_grid_inputs() {
        let settings = [
            ("ec.color.exposure", "master/exposure", Value::Scalar(-0.37)),
            ("ec.color.levels", "redGamma", Value::Scalar(1.42)),
            ("ec.color.curves", "alpha", Value::Str("0,0.2 1,0.8".into())),
            ("ec.color.levelsic", "green/greenGamma", Value::Scalar(0.77)),
            ("ec.color.brightnesscontrast", "contrast", Value::Scalar(34.0)),
        ];
        let params: Vec<_> = settings
            .iter()
            .map(|(id, key, value)| {
                let spec = find(id).unwrap();
                let mut params = Params { values: spec.params.iter().map(|p| (p.id.to_string(), p.default.clone())).collect() };
                params.values.insert(key.to_string(), value.clone());
                (spec, params)
            })
            .collect();
        let steps: Vec<_> = params
            .iter()
            .cycle()
            .take(20)
            .map(|(spec, params)| FxStep {
                spec,
                ctx: EffectCtx { params, time: 0.0, layer_size: [1.0; 2], seed: 0, adjustment: false, env: Default::default() },
            })
            .collect();
        for depth in [BitDepth::Bpc8, BitDepth::Bpc16] {
            let mut project = Project::default();
            project.settings.bit_depth = depth;
            let pipe = Pipe::of(&project.settings);
            let table = Channels::new(pipe, &steps, 1 << 20).unwrap();
            let n = table.levels as usize;
            let code = |i: usize| (i % (n + 1)) as f32 * (1.0 / table.levels);
            let mut data: Vec<_> = (0..=n).map(|i| [code(i), code(i * 19), code(i * 47), 1.0]).collect();
            data.push([0.0; 4]);
            let want = evaluate(pipe, &steps, data.clone());
            assert!(data.iter().zip(want).all(|(p, q)| table.get(*p) == Some(q)));
            assert!(table.get([f32::INFINITY, f32::NAN, -1.0, 1.0]).is_none());
            assert!(table.get([code(7).next_up(), 0.0, 0.0, 1.0]).is_none());
            if depth == BitDepth::Bpc8 {
                for (width, height) in [(0, 0), (1, 1), (137, 53)] {
                    let mut img = Image::new(width, height);
                    for (i, p) in img.data.iter_mut().enumerate() {
                        *p = match i % 101 {
                            1 => [f32::NAN, f32::INFINITY, -1.0, 1.0],
                            2 => [0.2, 0.1, 0.35, 0.49],
                            3 => [code(7).next_up(), 0.0, 0.0, 1.0],
                            _ => data[i % data.len()],
                        };
                    }
                    let want = evaluate(pipe, &steps, img.data.clone());
                    let got = apply(pipe, &steps, Buf { img, offset: [-3.0, 7.0], scale: 0.5 });
                    assert!(got.img.data == want);
                }
            }
        }
    }
}
