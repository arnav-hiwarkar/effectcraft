//! Audio effects through the mixdown (the path preview playback and export share).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use effectcraft_keyframe::{Keyframe, Value};
use effectcraft_project::build::{self, Ids};
use effectcraft_project::{Comp, Footage, FootageKind, ItemId, ItemKind, LayerSource, Project, Solid};
use effectcraft_time::{FrameRate, Tick};

use crate::audio::{MAX_READ, comp_has_audio, footage_peaks, mix_comp, peak_summary};
use crate::{FootageSource, Image};

const SR: u32 = 8000;

/// Synthetic footage audio as a function of source time (seconds) → (L, R).
struct Signal(fn(f64) -> (f32, f32));
impl FootageSource for Signal {
    fn frame(&self, _: ItemId, _: &Footage, _: Tick) -> Option<Arc<Image>> {
        None
    }
    fn audio(&self, _: ItemId, _: &Footage, start: Tick, frames: usize, rate: u32) -> Option<Vec<f32>> {
        let t0 = start.seconds();
        Some(
            (0..frames)
                .flat_map(|i| {
                    let t = t0 + i as f64 / rate as f64;
                    let (l, r) = if (0.0..2.0).contains(&t) { (self.0)(t) } else { (0.0, 0.0) };
                    [l, r]
                })
                .collect(),
        )
    }
}

fn audio_footage() -> Footage {
    Footage {
        path: "x.wav".into(),
        kind: FootageKind::Audio,
        width: 0,
        height: 0,
        pixel_aspect: 1.0,
        frame_rate: FrameRate::new(25, 1),
        native_rate: None,
        duration: Tick::from_seconds_f64(2.0),
        has_video: false,
        has_audio: true,
        alpha: Default::default(),
        premul_color: [0.0; 3],
        loop_count: 1,
        codec: String::new(),
        missing: false,
        sequence: vec![],
        color_profile: None,
        ..Default::default()
    }
}

/// A 2 s comp with one audio layer (in 0, out 1 s) carrying effect `id` with `vals`.
fn comp_with(id: Option<&str>, vals: &[(&str, Value)], solid: bool) -> (Project, ItemId) {
    let mut p = Project::default();
    let comp = Comp::new(64, 64, FrameRate::new(25, 1), Tick::from_seconds_f64(2.0));
    let src = if solid {
        let sid = p.add_item("S", effectcraft_color::Label::Red, None, ItemKind::Solid(Solid { color: [1.0; 3], width: 64, height: 64, pixel_aspect: 1.0 }));
        LayerSource::Solid { item: sid }
    } else {
        LayerSource::Footage { item: p.add_item("x.wav", effectcraft_color::Label::SeaFoam, None, ItemKind::Footage(audio_footage())) }
    };
    let mut l = build::layer(&mut p, &comp, "a", src, (64, 64), None);
    l.out_point = Tick::from_seconds_f64(1.0);
    if let Some(id) = id {
        let spec = effectcraft_effects::find(id).unwrap();
        let mut next = p.next_id;
        let mut g = effectcraft_effects::instantiate(spec, &mut Ids(&mut next), spec.name, [64.0, 64.0]);
        p.next_id = next;
        for (k, v) in vals {
            g.prop_mut(k).unwrap_or_else(|| panic!("{k}")).value = v.clone();
        }
        l.props.sub_mut("effects").unwrap().children.push(g.into());
    }
    let mut comp = comp;
    comp.layers = vec![l].into();
    let cid = p.add_item("C", effectcraft_color::Label::Sandstone, None, ItemKind::Comp(comp.into()));
    (p, cid)
}

fn mix(p: &Project, src: &dyn FootageSource, cid: ItemId, from: f64, frames: usize) -> Vec<f32> {
    mix_comp(p, src, None, cid, Tick::from_seconds_f64(from), frames, SR)
}

fn ramp(t: f64) -> (f32, f32) {
    (t as f32, -(t as f32))
}

fn rms(m: &[f32]) -> f32 {
    (m.iter().map(|v| v * v).sum::<f32>() / m.len() as f32).sqrt()
}

/// `comp_with`, its layer reversed at `stretch` (< 0) the way After Effects lays it out: in 0,
/// out `out` s, starting at the out point.
fn reversed(id: Option<&str>, vals: &[(&str, Value)], solid: bool, stretch: f64, out: f64) -> (Project, ItemId) {
    let (mut p, cid) = comp_with(id, vals, solid);
    let l = &mut p.comp_mut(cid).unwrap().layers[0];
    l.stretch = stretch;
    (l.in_point, l.out_point, l.start_time) = (Tick::ZERO, Tick::from_seconds_f64(out), Tick::from_seconds_f64(out));
    (p, cid)
}

/// A time-reversed layer plays its audio backwards instead of being silent (#3239): at -100 %
/// sample for sample what Backwards plays on the forward layer, in any block size.
#[test]
fn a_reversed_layer_plays_its_audio_backwards() {
    let n = SR as usize;
    let (p, cid) = reversed(None, &[], false, -100.0, 1.0);
    let m = mix(&p, &Signal(ramp), cid, 0.0, n);
    // Comp sample k plays source sample n − 1 − k.
    for k in [0usize, 1, 2000, 4000, 7000] {
        let want = (n - 1 - k) as f32 / SR as f32;
        assert!((m[k * 2] - want).abs() < 1e-6 && (m[k * 2 + 1] + want).abs() < 1e-6, "k={k}: {} {}, want {want}", m[k * 2], m[k * 2 + 1]);
    }
    let (bp, bcid) = comp_with(Some("ec.audio.backwards"), &[], false);
    assert_eq!(m, mix(&bp, &Signal(ramp), bcid, 0.0, n), "not the mirror Backwards plays");
    let mut blocks = vec![];
    for k in 0..n / 320 {
        blocks.extend(mix(&p, &Signal(ramp), cid, (k * 320) as f64 / SR as f64, 320));
    }
    let worst = m.iter().zip(&blocks).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
    assert!(worst < 1e-6, "block size changes the result by {worst}");
}

/// The speed of a reversed layer follows its stretch as a forward one's does: -50 % plays the
/// source twice as fast, -200 % at half speed, both backwards.
#[test]
fn a_reversed_layer_plays_at_its_stretch() {
    // -50 % over 0.5 s: comp sample k plays source sample 2 (n − 1 − k), n = 4000.
    let (p, cid) = reversed(None, &[], false, -50.0, 0.5);
    let m = mix(&p, &Signal(ramp), cid, 0.0, 4000);
    for k in [0usize, 1000, 3000] {
        let want = 2.0 * (3999 - k) as f32 / SR as f32;
        assert!((m[k * 2] - want).abs() < 1e-6, "-50 %, k={k}: {}, want {want}", m[k * 2]);
    }
    // -200 % over 2 s: comp sample k plays source sample (n − 1 − k) / 2, n = 16000, blended.
    let (p, cid) = reversed(None, &[], false, -200.0, 2.0);
    let m = mix(&p, &Signal(ramp), cid, 0.0, 16_000);
    for k in [0usize, 1, 5001, 12_000] {
        let want = (15_999 - k) as f32 / 2.0 / SR as f32;
        assert!((m[k * 2] - want).abs() < 1e-5, "-200 %, k={k}: {}, want {want}", m[k * 2]);
    }
}

/// Backwards on a reversed layer plays it forwards: the two reversals cancel.
#[test]
fn backwards_on_a_reversed_layer_plays_forwards() {
    let (p, cid) = reversed(Some("ec.audio.backwards"), &[], false, -100.0, 1.0);
    let (fp, fcid) = comp_with(None, &[], false);
    for (from, frames) in [(0.0, SR as usize), (0.25, 2000)] {
        let m = mix(&p, &Signal(ramp), cid, from, frames);
        assert!(m.iter().any(|v| v.abs() > 0.1), "silent from {from} s");
        assert_eq!(m, mix(&fp, &Signal(ramp), fcid, from, frames), "from {from} s");
    }
}

/// Effects on a reversed layer run on a clock that moves forwards with the samples at comp speed,
/// so a Tone joins up across blocks (preview's frame blocks and export's one-second blocks
/// agree), at -50 % too. On the layer-time clock, block k at -100 % would start 0.08 k s off:
/// 35.2 k cycles at 440 Hz, a phase jump.
#[test]
fn tone_on_a_reversed_layer_joins_up_across_blocks() {
    let mut vals: Vec<(&str, Value)> = vec![("frequency1", Value::Scalar(440.0))];
    for k in ["frequency2", "frequency3", "frequency4", "frequency5"] {
        vals.push((k, Value::Scalar(0.0)));
    }
    for stretch in [-100.0, -50.0] {
        let (p, cid) = reversed(Some("ec.audio.tone"), &vals, true, stretch, 1.0);
        let long = mix(&p, &Signal(ramp), cid, 0.2, 1600);
        assert!(rms(&long) > 0.05, "{stretch} %: silent: {}", rms(&long));
        let mut blocks = vec![];
        for k in 0..5 {
            blocks.extend(mix(&p, &Signal(ramp), cid, 0.2 + k as f64 * 0.04, 320));
        }
        let worst = long.iter().zip(&blocks).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(worst < 1e-3, "{stretch} %: block size changes the tone by {worst}");
    }
}

/// Footage audio on its sample grid, as the media pool decodes it: a read from any time starts
/// at the sample at or before it. Sample n is `f(n / rate)` over [0, 2) s.
struct Grid(fn(f64) -> (f32, f32));
impl FootageSource for Grid {
    fn frame(&self, _: ItemId, _: &Footage, _: Tick) -> Option<Arc<Image>> {
        None
    }
    fn audio(&self, _: ItemId, _: &Footage, start: Tick, frames: usize, rate: u32) -> Option<Vec<f32>> {
        let s0 = start.to_units_floor(i64::from(rate));
        Some(
            (0..frames as i64)
                .flat_map(|i| {
                    let t = (s0 + i) as f64 / rate as f64;
                    let (l, r) = if (0.0..2.0).contains(&t) { (self.0)(t) } else { (0.0, 0.0) };
                    [l, r]
                })
                .collect(),
        )
    }
}

/// A stretched layer, forwards or reversed, gives the same samples mixed in one block as in
/// blocks of any size (preview's video-frame blocks, export's seconds): each block resamples
/// from the exact source position, not from the source sample a block happens to start on.
#[test]
fn stretched_layers_join_up_across_blocks() {
    // (stretch, out point, start): the reversed layers start at their out point, the -50 % one
    // off the sample grid (a third of a sample late), so its source positions are fractional.
    let third = Tick(Tick::from_seconds_f64(1.0 / SR as f64).0 / 3);
    for (stretch, out, start) in [
        (200.0, 2.0, Tick::ZERO),
        (-70.0, 0.7, Tick::from_seconds_f64(0.7)),
        (-50.0, 0.5, Tick(Tick::from_seconds_f64(0.5).0 + third.0)),
        (-200.0, 2.0, Tick::from_seconds_f64(2.0)),
    ] {
        let (mut p, cid) = comp_with(None, &[], false);
        let l = &mut p.comp_mut(cid).unwrap().layers[0];
        l.stretch = stretch;
        (l.in_point, l.out_point, l.start_time) = (Tick::ZERO, Tick::from_seconds_f64(out), start);
        let n = 3210;
        let long = mix(&p, &Grid(ramp), cid, 0.1, n);
        assert!(long.iter().any(|v| v.abs() > 0.05), "{stretch} %: silent");
        for block in [321, 107] {
            let mut blocks = vec![];
            for k in 0..n / block {
                blocks.extend(mix(&p, &Grid(ramp), cid, 0.1 + (k * block) as f64 / SR as f64, block));
            }
            let worst = long.iter().zip(&blocks).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
            assert!(worst < 1e-6, "{stretch} %, blocks of {block}: off by {worst}");
        }
    }
}

/// At 200 % the last sample of a block blends with the source sample after it, as inside the
/// block, instead of holding the one before.
#[test]
fn a_stretched_block_ends_on_a_blended_sample() {
    let (mut p, cid) = comp_with(None, &[], false);
    let l = &mut p.comp_mut(cid).unwrap().layers[0];
    l.stretch = 200.0;
    (l.in_point, l.out_point, l.start_time) = (Tick::ZERO, Tick::from_seconds_f64(2.0), Tick::ZERO);
    let m = mix(&p, &Grid(ramp), cid, 0.0, 320);
    // Comp sample 319 plays source position 159.5.
    let want = 159.5 / SR as f32;
    assert!((m[319 * 2] - want).abs() < 1e-6, "{}, want {want}", m[319 * 2]);
}

/// Records the longest audio read and answers with a short run, so an unbounded request fails
/// the assert below instead of allocating.
struct Longest(AtomicUsize);
impl FootageSource for Longest {
    fn frame(&self, _: ItemId, _: &Footage, _: Tick) -> Option<Arc<Image>> {
        None
    }
    fn audio(&self, _: ItemId, _: &Footage, _: Tick, frames: usize, _: u32) -> Option<Vec<f32>> {
        self.0.fetch_max(frames, Ordering::Relaxed);
        Some(vec![0.25; frames.min(4096) * 2])
    }
}

/// Tiny, huge, zero and non-finite stretches, and fast precomps nested in fast precomps, read
/// at most MAX_READ source frames at a time and mix to finite samples (a tiny positive stretch
/// asked for 10⁸ times the block, and its precomp buffer could abort the process).
#[test]
fn extreme_stretches_read_bounded_source() {
    let stretches = [1e-6, -1e-6, 0.5, -0.5, 1.0, -1.0, 1e12, -1e12, f64::MIN_POSITIVE, 0.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY];
    for stretch in stretches {
        let (mut p, cid) = comp_with(None, &[], false);
        p.comp_mut(cid).unwrap().layers[0].stretch = stretch;
        let src = Longest(AtomicUsize::new(0));
        let m = mix(&p, &src, cid, 0.0, 800);
        let longest = src.0.load(Ordering::Relaxed);
        assert!(longest <= MAX_READ, "stretch {stretch}: read {longest} frames at once");
        assert!(m.iter().all(|v| v.is_finite()), "stretch {stretch}");
    }
    // Exactly 1 %, give or take float noise, stays audible.
    let (mut p, cid) = comp_with(None, &[], false);
    p.comp_mut(cid).unwrap().layers[0].stretch = 1.0 - 1e-12;
    let m = mix(&p, &Longest(AtomicUsize::new(0)), cid, 0.0, 800);
    assert!(m.iter().any(|v| *v != 0.0), "1 % is silent");
    // A 1 % footage layer in a 1 % precomp: 10⁴ source samples per comp sample. The precomp layer
    // lasts 0.02 s, which plays the inner layer's 2 s once (backwards from its out point at -1 %).
    for sign in [1.0, -1.0] {
        let mut p = Project::default();
        let base = Comp::new(64, 64, FrameRate::new(25, 1), Tick::from_seconds_f64(2.0));
        let fid = p.add_item("x.wav", effectcraft_color::Label::SeaFoam, None, ItemKind::Footage(audio_footage()));
        let mut inner_l = build::layer(&mut p, &base, "a", LayerSource::Footage { item: fid }, (64, 64), None);
        inner_l.stretch = sign;
        (inner_l.in_point, inner_l.out_point, inner_l.start_time) =
            (Tick::ZERO, Tick::from_seconds_f64(2.0), if sign < 0.0 { Tick::from_seconds_f64(2.0) } else { Tick::ZERO });
        let mut inner = base.clone();
        inner.layers = vec![inner_l].into();
        let inner_id = p.add_item("Inner", effectcraft_color::Label::Sandstone, None, ItemKind::Comp(inner.into()));
        let mut pre = build::layer(&mut p, &base, "pre", LayerSource::Comp { item: inner_id }, (64, 64), None);
        pre.stretch = sign;
        let pre_out = Tick::from_seconds_f64(0.02);
        (pre.in_point, pre.out_point, pre.start_time) = (Tick::ZERO, pre_out, if sign < 0.0 { pre_out } else { Tick::ZERO });
        let mut outer = base.clone();
        outer.layers = vec![pre].into();
        let outer_id = p.add_item("Outer", effectcraft_color::Label::Sandstone, None, ItemKind::Comp(outer.into()));
        let src = Longest(AtomicUsize::new(0));
        let m = mix(&p, &src, outer_id, 0.0, 800);
        let longest = src.0.load(Ordering::Relaxed);
        assert!(longest > 0 && longest <= MAX_READ, "nested {sign}%: read {longest} frames at once");
        assert!(m.iter().all(|v| v.is_finite()));
    }
}

#[test]
fn long_delay_reads_only_reachable_echoes_and_matches_contiguous_input() {
    struct Counted {
        windows: bool,
        frames: AtomicUsize,
    }
    impl Counted {
        fn read(&self, first: i64, len: usize) -> Vec<f32> {
            self.frames.fetch_add(len, Ordering::Relaxed);
            (first..first + len as i64).flat_map(|i| [((i % 127) - 50) as f32 / 128.0, -((i % 97) as f32) / 111.0]).collect()
        }
    }
    impl FootageSource for Counted {
        fn frame(&self, _: ItemId, _: &Footage, _: Tick) -> Option<Arc<Image>> {
            None
        }
        fn audio(&self, _: ItemId, _: &Footage, t: Tick, n: usize, rate: u32) -> Option<Vec<f32>> {
            Some(self.read(t.to_units_floor(i64::from(rate)), n))
        }
        fn audio_windows(&self, _: ItemId, _: &Footage, t: Tick, rate: u32, ranges: &[std::ops::Range<usize>]) -> Option<Vec<Vec<f32>>> {
            let first = t.to_units_floor(i64::from(rate));
            self.windows.then(|| ranges.iter().map(|r| self.read(first + r.start as i64, r.len())).collect())
        }
    }
    let (mut p, cid) = comp_with(Some("ec.audio.delay"), &[], false);
    let comp = p.comp_mut(cid).unwrap();
    comp.duration = Tick::from_seconds_f64(8.0);
    comp.layers[0].out_point = comp.duration;
    comp.layers[0].start_time = Tick(-1);
    for (start, stretch, sparse) in [(6.0, 100.0, true), (0.99, 100.0, true), (6.0, 80.0, false)] {
        p.comp_mut(cid).unwrap().layers[0].stretch = stretch;
        let run = |windows| {
            let src = Counted { windows, frames: AtomicUsize::new(0) };
            (mix(&p, &src, cid, start, 256), src.frames.load(Ordering::Relaxed))
        };
        let (dense, all) = run(false);
        let (actual, read) = run(true);
        assert!(actual.iter().map(|v| v.to_bits()).eq(dense.iter().map(|v| v.to_bits())));
        assert!(read > 0);
        if sparse {
            assert!(read * 10 < all, "read {read} of {all} frames");
        } else {
            assert_eq!(read, all);
        }
    }
}

#[test]
fn delay_offsets_across_blocks() {
    fn click(t: f64) -> (f32, f32) {
        if (t * SR as f64).round() as i64 == 2000 { (1.0, 1.0) } else { (0.0, 0.0) }
    }
    let vals = [("delayTime", Value::Scalar(100.0)), ("feedback", Value::Scalar(0.0))];
    let (p, cid) = comp_with(Some("ec.audio.delay"), &vals, false);
    // The block starts after the click (0.25 s): the echo at 0.35 s still comes from pre-roll.
    let m = mix(&p, &Signal(click), cid, 0.3, 800);
    let i = 2800 - 2400;
    assert!((m[i * 2] - 0.375).abs() < 1e-5, "{}", m[i * 2]);
    assert_eq!(m.iter().filter(|v| v.abs() > 1e-6).count(), 2);
}

/// Key `prop` of layer 0 (`effect`: in its first effect, else in Audio) from `a` at 0 s to `b` at 1 s.
fn key(p: &mut Project, cid: ItemId, effect: bool, prop: &str, a: Value, b: Value) {
    let l = &mut p.comp_mut(cid).unwrap().layers[0];
    let g = if effect { l.props.sub_mut("effects").unwrap().children[0].as_group_mut().unwrap() } else { l.props.sub_mut("audio").unwrap() };
    g.get_mut(prop).unwrap().keys = vec![Keyframe::new(Tick::ZERO, a), Keyframe::new(Tick::from_seconds_f64(1.0), b)];
}

/// Left samples of a mix of constant 0.5 audio over the layer's 1 s, in blocks of `block` samples.
fn left_ramp(p: &Project, cid: ItemId, block: usize) -> Vec<f32> {
    fn half(_: f64) -> (f32, f32) {
        (0.5, 0.5)
    }
    let mut m = vec![];
    for k in 0..SR as usize / block {
        m.extend(mix(p, &Signal(half), cid, (k * block) as f64 / SR as f64, block));
    }
    m.iter().step_by(2).copied().collect()
}

/// Keyframed Audio Levels and Stereo Mixer levels ramp smoothly inside a block (export mixes one
/// second at a time), instead of holding the value at the block's first sample.
#[test]
fn animated_levels_ramp_within_a_block() {
    let (mut levels, lc) = comp_with(None, &[], false);
    key(&mut levels, lc, false, "levels", Value::Vec2([-60.0, -60.0]), Value::Vec2([0.0, 0.0]));
    let (mut mixer, mc) = comp_with(Some("ec.audio.stereomixer"), &[], false);
    key(&mut mixer, mc, true, "leftLevel", Value::Scalar(0.0), Value::Scalar(100.0));
    for (name, p, cid, mid) in [("levels", &levels, lc, 0.5 * 10f32.powf(-1.5)), ("stereo mixer", &mixer, mc, 0.25)] {
        let one = left_ramp(p, cid, SR as usize);
        assert!(one.windows(2).all(|w| w[1] >= w[0]), "{name}: not monotonic");
        assert!(one[100] < one[4000] && one[4000] < one[7900], "{name}: {} {} {}", one[100], one[4000], one[7900]);
        assert!((one[4000] / mid - 1.0).abs() < 0.05, "{name}: {} at 0.5 s, want {mid}", one[4000]);
        assert_eq!(one, left_ramp(p, cid, 320), "{name}: block size changes the result");
    }
}

#[test]
fn tone_makes_a_solid_audible_until_its_out_point() {
    let mut vals: Vec<(&str, Value)> = vec![("frequency1", Value::Scalar(500.0))];
    for k in ["frequency2", "frequency3", "frequency4", "frequency5"] {
        vals.push((k, Value::Scalar(0.0)));
    }
    let (p, cid) = comp_with(Some("ec.audio.tone"), &vals, true);
    assert!(comp_has_audio(&p, cid));
    // The out point (1 s) silences it.
    let after = mix(&p, &Signal(ramp), cid, 1.0, 100);
    assert!(after.iter().all(|v| *v == 0.0));
    let (p, cid) = comp_with(None, &[], true);
    assert!(!comp_has_audio(&p, cid));
}

/// Mixing in video-frame blocks gives the same samples as one long block (pre-roll makes
/// effects stateless across calls), so preview and export agree.
#[test]
fn blocks_match_one_long_mix() {
    fn noise(t: f64) -> (f32, f32) {
        let x = ((t * 12345.678).sin() * 43758.5453).fract() as f32;
        (x, -x)
    }
    for id in [
        "ec.audio.reverb",
        "ec.audio.basstreble",
        "ec.audio.flangechorus",
        "ec.audio.modulator",
        "ec.audio.delay",
        "ec.audio.parametriceq",
        "ec.audio.compressor",
        "ec.audio.gate",
        "ec.audio.distortion",
    ] {
        let vals: Vec<(&str, Value)> = match id {
            "ec.audio.basstreble" => vec![("bass", Value::Scalar(50.0))],
            "ec.audio.parametriceq" => vec![("band1BoostCut", Value::Scalar(9.0))],
            _ => vec![],
        };
        let (p, cid) = comp_with(Some(id), &vals, false);
        let long = mix(&p, &Signal(noise), cid, 0.2, 1600);
        let mut blocks = vec![];
        for k in 0..5 {
            blocks.extend(mix(&p, &Signal(noise), cid, 0.2 + k as f64 * 0.04, 320));
        }
        let worst = long.iter().zip(&blocks).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(worst < 2e-3, "{id}: {worst}");
    }
}

#[test]
fn peak_summary_bins() {
    let s: Vec<f32> = (0..10).flat_map(|i| [i as f32 * 0.1, -(i as f32) * 0.1]).collect();
    let p = peak_summary(&s, 4);
    assert_eq!(p.len(), 3);
    assert!(p[0][0].abs() < 1e-6 && (p[0][1] - 0.3).abs() < 1e-6);
    assert!((p[1][2] + 0.7).abs() < 1e-6 && (p[1][3] + 0.4).abs() < 1e-6);
    let f = audio_footage();
    let peaks = footage_peaks(&Signal(ramp), ItemId(1), &f, Tick::from_seconds_f64(2.0), 100);
    assert_eq!(peaks.len(), 200);
    assert!((peaks[150][1] - 1.51).abs() < 0.01, "{:?}", peaks[150]);
}

/// A black solid with an Audio Spectrum of the footage layer below it.
fn spectrum_comp() -> (Project, ItemId) {
    let mut p = Project::default();
    let comp = Comp::new(64, 64, FrameRate::new(25, 1), Tick::from_seconds_f64(2.0));
    let audio = p.add_item("x.wav", effectcraft_color::Label::SeaFoam, None, ItemKind::Footage(audio_footage()));
    let a = build::layer(&mut p, &comp, "a", LayerSource::Footage { item: audio }, (64, 64), None);
    let sid = p.add_item("S", effectcraft_color::Label::Red, None, ItemKind::Solid(Solid { color: [0.0; 3], width: 64, height: 64, pixel_aspect: 1.0 }));
    let mut s = build::layer(&mut p, &comp, "s", LayerSource::Solid { item: sid }, (64, 64), None);
    let spec = effectcraft_effects::find("ec.generate.audiospectrum").unwrap();
    let mut next = p.next_id;
    let mut g = effectcraft_effects::instantiate(spec, &mut Ids(&mut next), spec.name, [64.0, 64.0]);
    p.next_id = next;
    g.prop_mut("audioLayer").unwrap().value = Value::Layer(Some(a.id.0));
    s.props.sub_mut("effects").unwrap().children.push(g.into());
    let mut comp = comp;
    comp.layers = vec![s, a].into();
    let cid = p.add_item("C", effectcraft_color::Label::Sandstone, None, ItemKind::Comp(comp.into()));
    (p, cid)
}

fn late_tone(t: f64) -> (f32, f32) {
    let v = if t < 0.5 { 0.0 } else { (2.0 * std::f64::consts::PI * 1000.0 * t).sin() as f32 };
    (v, v)
}

/// Audio Spectrum reads its Audio Layer's samples at the frame time, so the layer cache keys it
/// by time: a cached frame after the sound starts matches an uncached render (#209).
#[test]
fn audio_spectrum_follows_time_through_the_layer_cache() {
    let (p, cid) = spectrum_comp();
    let src = Signal(late_tone);
    let render = |t: f64, cache: Option<&crate::LayerCache>| {
        let mut r = crate::Renderer::new(&p, &src, crate::RenderOpts::default());
        r.cache = cache;
        r.comp_frame(cid, Tick::from_seconds_f64(t))
    };
    let lit = |img: &Image| img.data.iter().filter(|px| px[0] + px[1] + px[2] > 0.1).count();
    let cache = crate::LayerCache::default();
    let silent = render(0.0, Some(&cache));
    let cached = render(0.8, Some(&cache));
    let fresh = render(0.8, None);
    assert!(lit(&fresh) > lit(&silent), "the tone draws more than the baseline: {} vs {}", lit(&fresh), lit(&silent));
    assert_eq!(cached.data, fresh.data, "cached {} px, uncached {} px", lit(&cached), lit(&fresh));
}

/// A spectrum drawn while its sound could not be read must not stand for the frame once it can.
#[test]
fn a_failed_audio_read_is_drawn_again() {
    struct Flaky(Signal, AtomicBool);
    impl FootageSource for Flaky {
        fn frame(&self, _: ItemId, _: &Footage, _: Tick) -> Option<Arc<Image>> {
            None
        }
        fn audio(&self, item: ItemId, f: &Footage, t: Tick, frames: usize, rate: u32) -> Option<Vec<f32>> {
            Some(self.try_audio(item, f, t, frames, rate).ok().flatten().unwrap_or_else(|| vec![0.0; frames * 2]))
        }
        fn try_audio(&self, item: ItemId, f: &Footage, t: Tick, frames: usize, rate: u32) -> Result<Option<Vec<f32>>, String> {
            if self.1.load(Ordering::Relaxed) { Err("unreadable".into()) } else { Ok(self.0.audio(item, f, t, frames, rate)) }
        }
    }
    let (p, cid) = spectrum_comp();
    let src = Flaky(Signal(late_tone), AtomicBool::new(true));
    let cache = crate::LayerCache::default();
    let render = |cache: Option<&crate::LayerCache>| {
        let partial = AtomicBool::new(false);
        let mut r = crate::Renderer::new(&p, &src, crate::RenderOpts::default());
        (r.cache, r.partial) = (cache, Some(&partial));
        let img = r.comp_frame(cid, Tick::from_seconds_f64(0.8));
        (img, partial.load(Ordering::Relaxed))
    };
    let (failed, partial) = render(Some(&cache));
    assert!(partial);
    src.1.store(false, Ordering::Relaxed);
    let (fresh, _) = render(None);
    assert_ne!(failed, fresh, "the tone must show");
    assert_eq!(render(Some(&cache)), (fresh, false));
}

/// Compare the content/cache path with the complete solid and unmodified
/// effect stack. Compare the padded Glow margins too, before placement.
#[test]
fn visualizer_content_keeps_the_full_grid_samples_and_falls_back_for_source_reads() {
    use effectcraft_project::BitDepth;

    let spectrum = "ec.generate.audiospectrum";
    let wave = "ec.generate.audiowaveform";
    let (width, height) = (385, 577);
    let size = [f64::from(width), f64::from(height)];
    for (id, radius, overlay, missing, depth, cropped) in [
        (wave, None, false, false, BitDepth::Bpc8, true),
        (spectrum, None, false, false, BitDepth::Bpc16, true),
        (wave, Some(20.0), false, false, BitDepth::Bpc32, true),
        (spectrum, Some(10.0), false, false, BitDepth::Bpc8, true),
        (wave, Some(21.0), false, false, BitDepth::Bpc32, false),
        (spectrum, None, true, false, BitDepth::Bpc8, false),
        (wave, None, false, true, BitDepth::Bpc32, false),
    ] {
        let mut p = Project::default();
        p.settings.bit_depth = depth;
        let mut comp = Comp::new(width, height, FrameRate::new(25, 1), Tick::from_seconds_f64(2.0));
        let audio = p.add_item("x.wav", effectcraft_color::Label::SeaFoam, None, ItemKind::Footage(audio_footage()));
        let a = build::layer(&mut p, &comp, "a", LayerSource::Footage { item: audio }, (width, height), None);
        let solid = Solid { color: [0.2, 0.3, 0.4], width, height, pixel_aspect: 1.0 };
        let sid = p.add_item("S", effectcraft_color::Label::Red, None, ItemKind::Solid(solid));
        let mut s = build::layer(&mut p, &comp, "s", LayerSource::Solid { item: sid }, (width, height), None);
        let spec = effectcraft_effects::find(id).unwrap();
        let mut ids = Ids(&mut p.next_id);
        let mut fx = effectcraft_effects::instantiate(spec, &mut ids, spec.name, size);
        fx.prop_mut("audioLayer").unwrap().value = Value::Layer((!missing).then_some(a.id.0));
        fx.prop_mut("compositeOnOriginal").unwrap().value = Value::Bool(overlay);
        fx.prop_mut("maximumHeight").unwrap().value = Value::Scalar(16.0);
        fx.prop_mut("startPoint").unwrap().value = Value::Vec2([112.125, 250.875]);
        fx.prop_mut("endPoint").unwrap().value = Value::Vec2([263.625, 269.125]);
        let effects = s.props.sub_mut("effects").unwrap();
        effects.children.push(fx.into());
        if let Some(radius) = radius {
            let spec = effectcraft_effects::find("ec.stylize.glow").unwrap();
            let mut glow = effectcraft_effects::instantiate(spec, &mut ids, spec.name, size);
            glow.prop_mut("radius").unwrap().value = Value::Scalar(radius);
            effects.children.push(glow.into());
        }
        comp.layers = vec![s, a].into();
        let cid = p.add_item("C", effectcraft_color::Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let src = Signal(|t| {
            let v = (t * 3500.0).sin() as f32;
            (v, v)
        });
        let r = crate::Renderer::new(&p, &src, crate::RenderOpts::default());
        let comp = p.comp(cid).unwrap();
        let ctx = crate::EvalCtx::new(&p, cid, comp, Tick::from_seconds_f64(0.8));
        let layer = &comp.layers[0];
        let full = r.apply_effects(&ctx, layer, r.source(&ctx, layer).unwrap(), false);
        let actual = r.content_buf(&ctx, layer).unwrap();
        assert_eq!(actual.img.height < full.img.height, cropped, "{id} {radius:?}");
        let [dx, dy] = [0, 1].map(|i| (actual.offset[i] - full.offset[i]) as i64);
        assert!(dx <= 0 && dy <= 0);
        assert!(i64::from(actual.img.width) - dx <= i64::from(full.img.width));
        assert!(i64::from(actual.img.height) - dy <= i64::from(full.img.height));
        for (i, px) in full.img.data.iter().enumerate() {
            let x = (i % full.img.width as usize) as i64;
            let y = (i / full.img.width as usize) as i64;
            let got = actual.img.get(x + dx, y + dy);
            assert_eq!(got.map(f32::to_bits), px.map(f32::to_bits), "{id} {radius:?} at {x},{y}");
        }
    }
}
