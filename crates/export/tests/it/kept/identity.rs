//! Differential cache gate. Generated locally from the moving-bar fixture
//! in this module's parent. Never compare two cache-enabled runs as truth.

use effectcraft_export::render_queue::{AlphaMode, ColorDepth, H264Preset, StillBitDepth};
use effectcraft_project::{ColorSpace, Expression, GroupKind};
use effectcraft_render::disk_cache::Kind;
use effectcraft_render::reads::ReadFiles;
use effectcraft_render::{EvalCtx, ExprHost};

use super::*;

#[derive(Clone)]
struct Case {
    project: Project,
    comp: ItemId,
    output: OutputModule,
    settings: RenderSettings,
    expression: Option<Host>,
}

#[derive(Clone)]
struct Host(f64);

impl ExprHost for Host {
    fn eval(&self, _: &EvalCtx, _: &effectcraft_project::Layer, _: &effectcraft_project::Property, _: &Value) -> Result<Value, String> {
        Ok(Value::Scalar(self.0))
    }
}

struct Outcome {
    bytes: Vec<Vec<u8>>,
    hits: u64,
    frames: u64,
    inputs: bool,
}

impl Case {
    fn run(&self, dir: &Path, cache: Option<&DiskCache>) -> Outcome {
        let sequence = self.output.format.is_sequence();
        let path = dir.join(if sequence { "sample_[#####].png" } else { "sample.mp4" });
        let path = path.to_str().unwrap();
        let job = Job {
            project: &self.project,
            comp: self.comp,
            settings: &self.settings,
            output: &self.output,
            path,
            footage: &MediaPool::new(),
            expr: self.expression.as_ref().map(|host| host as &dyn ExprHost),
            accel: None,
            sink: None,
            nested_switches: true,
            options: JobOptions { strict_footage: true, kept: cache, ..Default::default() },
        };
        let report = export(&job, &mut |_| true).unwrap();
        if let Some(cache) = cache {
            cache.flush();
        }
        let read = |path: &str| {
            let data = std::fs::read(path).unwrap();
            std::fs::remove_file(path).unwrap();
            data
        };
        let frames = report.frames;
        let bytes: Vec<_> = if sequence { (0..frames).map(|k| read(&sequence_path(path, k as i64))).collect() } else { vec![read(path)] };
        assert_eq!(bytes.iter().map(|b| b.len() as u64).sum::<u64>(), report.bytes);
        Outcome { bytes, hits: report.timing.reused_frames, frames, inputs: report.timing.encoder.contains("cached inputs re-encoded") }
    }
}

fn noise(p: &mut Project, comp: ItemId, seed: u32) {
    let spec = effectcraft_effects::find("ec.noise.noisealpha").unwrap();
    let mut fx = effectcraft_effects::instantiate(spec, &mut build::Ids(&mut p.next_id), spec.name, [10.0, H as f64]);
    fx.get_mut("amount").unwrap().value = Value::Scalar(75.0);
    fx.get_mut("originalAlpha").unwrap().value = Value::Enum(2);
    fx.get_mut("randomSeed").unwrap().value = Value::Scalar(f64::from(seed));
    p.comp_mut(comp).unwrap().layers[1].props.sub_mut("effects").unwrap().children.push(fx.into());
}

fn title(p: &mut Project, comp: ItemId, size: f64, font: &str) {
    let scene = p.comp(comp).unwrap().clone();
    let mut layer = build::layer(p, &scene, "Title", LayerSource::Text, (W, H), None);
    let Value::Text(doc) = &mut layer.props.prop_mut("text/sourceText").unwrap().value else { panic!() };
    doc.text = "Ki".into();
    doc.font = font.into();
    doc.style = "Regular".into();
    doc.size = size;
    layer.props.prop_mut("transform/position").unwrap().value = Value::Vec3([12.0, 28.0, 0.0]);
    p.comp_mut(comp).unwrap().layers.insert(0, layer);
}

fn nest(case: &mut Case) {
    let mut scene = Comp::new(W, H, FrameRate::new(10, 1), at(4));
    let layer = build::layer(&mut case.project, &scene, "Child", LayerSource::Comp { item: case.comp }, (W, H), None);
    scene.layers.push(layer);
    case.comp = case.project.add_item("Root", Label::Red, None, ItemKind::Comp(scene.into()));
}

// Different contexts exercise each edit without combining independent
// mutations in a pair. A second changed field could mask a missing key.
fn pair(base: &Case, family: &str, salt: u32) -> (Case, Case) {
    let mut before = base.clone();
    let comp = base.comp;
    let scene = before.project.comp_mut(comp).unwrap();
    if family != "asset" {
        scene.layers.truncate(2);
    }
    scene.duration = at(4);
    let pulse = 1 + i64::from(salt % 2);
    (scene.layers[0].in_point, scene.layers[0].out_point) = (at(pulse), at(pulse + 1));
    let x = f64::from(salt);
    scene.background = [(0.1 + x / 32.0) as f32, 0.2, 0.6];
    let bar = &mut scene.layers[1];
    bar.props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(at(0), Value::Vec3([6.0 + x, 24.0, 0.0])), Keyframe::new(at(3), Value::Vec3([55.0 - x, 24.0, 0.0]))];
    bar.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(55.0 + x);
    if matches!(family, "cut" | "bitrate" | "preset" | "interval" | "fps" | "codec") {
        before.output.format = OutputFormat::H264;
    }
    if family == "alpha" {
        before.output.channels = Channels::Rgba;
    }
    if family == "expression" {
        bar.props.prop_mut("transform/opacity").unwrap().expr = Some(Expression { text: format!("value + {salt}"), enabled: true });
        before.expression = Some(Host(10.0));
    }
    let mut after = before.clone();
    let scene = after.project.comp_mut(comp).unwrap();
    match family {
        "cut" => after.project = edited(&before.project, comp),
        "nested" => {
            after.project = edited(&before.project, comp);
            nest(&mut before);
            nest(&mut after);
        }
        "timing" => scene.layers[0].in_point = at(0),
        "keyframe" => scene.layers[1].props.prop_mut("transform/position").unwrap().keys[1].value = Value::Vec3([10.0, 12.0 + x, 0.0]),
        "expression" => after.expression = Some(Host(80.0 + x)),
        "seed" => {
            noise(&mut before.project, comp, 0);
            noise(&mut after.project, comp, 100 + salt);
        }
        "font" => {
            title(&mut before.project, comp, 12.0 + x, "Inter");
            title(&mut after.project, comp, 12.0 + x, "Noto Serif");
        }
        "asset" => {} // Replace the file after populating the original entry.
        "colour" => {
            before.project.settings.working_space = Some(ColorSpace::Srgb);
            after.project.settings.working_space = Some(ColorSpace::Srgb);
            after.project.settings.output_space = Some(ColorSpace::Rec709);
        }
        "alpha" => after.output.alpha_mode = AlphaMode::Premultiplied,
        "resolution" => after.settings.resolution = (33.0 + x) / 64.0,
        "fps" => after.settings.frame_rate = Some(FrameRate::new(11 + i64::from(salt), 1)),
        "bitrate" => after.output.bitrate_kbps = 130 + salt * 30,
        "preset" => after.output.h264_preset = H264Preset::Speed,
        "interval" => after.output.keyframe_interval = 1,
        "codec" => after.output.format = OutputFormat::PngSequence,
        "depth" => after.settings.color_depth = ColorDepth::Bpc16,
        "precision" => after.output.still_bit_depth = StillBitDepth::Bpc16,
        _ => unreachable!(),
    }
    (before, after)
}

#[test]
fn mutation_gate_compares_edits_to_uncached_exports() {
    if std::env::var_os("EFFECTCRAFT_IDENTITY_CHILD").is_none() {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "kept::identity::mutation_gate_compares_edits_to_uncached_exports", "--nocapture"])
            .env("EFFECTCRAFT_IDENTITY_CHILD", "1")
            .env("EFFECTCRAFT_TESSERA_REVISION_INPUTS", "1")
            .env("RAYON_NUM_THREADS", "2")
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&child.stderr);
        eprint!("{log}");
        assert!(child.status.success() && log.contains("identity gate:"), "{}", String::from_utf8_lossy(&child.stdout));
        return;
    }
    let folder = tempfile::tempdir().unwrap();
    let dir = folder.path();
    let (project, comp) = project(dir);
    let base = Case {
        project,
        comp,
        output: OutputModule { audio: AudioOutput::Off, keyframe_interval: KEYINT, ..OutputModule::for_format(OutputFormat::PngSequence) },
        settings: RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() },
        expression: None,
    };
    let cache = DiskCache::open(dir.join("identity"), 1 << 28).unwrap();
    cache.set_read_us_per_mb(0);
    let mut checked = 0;
    let mut mixed = 0;
    let mut changed = 0;
    for family in [
        "cut",
        "nested",
        "timing",
        "keyframe",
        "expression",
        "seed",
        "font",
        "asset",
        "colour",
        "alpha",
        "resolution",
        "fps",
        "bitrate",
        "preset",
        "interval",
        "codec",
        "depth",
        "precision",
    ] {
        for i in 0..16 {
            let salt = (i * 11 + 7) % 16;
            let (before, after) = pair(&base, family, salt);
            let original = before.run(dir, Some(&cache));
            if family == "asset" {
                picture(dir, 80 + salt as u8);
            }
            let reference = after.run(dir, None);
            let actual = after.run(dir, Some(&cache));
            let again = after.run(dir, Some(&cache));
            let label = format!("{family} salt={salt}");
            assert!(actual.bytes == reference.bytes && again.bytes == reference.bytes, "stale export for {label}");
            assert_eq!(actual.frames, reference.frames, "{label}");
            if family == "expression" {
                assert_eq!((actual.hits, again.hits), (0, 0), "opaque host {label}");
            } else if family != "asset" {
                assert_eq!(again.hits, reference.frames, "positive control {label}");
            }
            if after.output.format == OutputFormat::H264 {
                assert!(actual.hits == 0 || actual.hits == actual.frames, "spliced history for {label}");
            }
            if family == "cut" && actual.inputs {
                mixed += 1;
            }
            changed += usize::from(original.bytes != reference.bytes);
            checked += 1;
        }
    }
    assert!(checked >= 200 && mixed > 0 && changed >= 200, "insufficient coverage {checked} pairs, {changed} changed, {mixed} mixed");
    eprintln!("identity gate: {checked} mutations, {changed} changed filesets, {mixed} mixed AVC, 0 wrong");
}

#[test]
fn foreign_effect_versions_never_authorize_a_cached_export() {
    use effectcraft_render::{NoFootage, RenderOpts, Renderer, cache::FrameKeys};

    let dir = tempfile::tempdir().unwrap();
    let (mut project, comp) = project(dir.path());
    let spec = effectcraft_effects::find("ec.color.tint").unwrap();
    let mut fx = effectcraft_effects::instantiate(spec, &mut build::Ids(&mut project.next_id), spec.name, [16.0, 16.0]);
    for version in 0..16 {
        fx.kind = GroupKind::Effect { effect: format!("example.tint.v{version}") };
        let mut candidate = project.clone();
        candidate.comp_mut(comp).unwrap().layers[1].props.sub_mut("effects").unwrap().children.push(fx.clone().into());
        let r = Renderer::new(&candidate, &NoFootage, RenderOpts::default());
        let keys = FrameKeys::for_export(&r, comp, FRAMES);
        assert!(r.frame_key(comp, at(1), &keys).is_none());
    }
}

#[test]
fn ripple_trim_slip_and_lengthen_match_fresh_pictures_and_quality_movies() {
    let rate = FrameRate::FPS_30;
    let mut project = Project::default();
    let mut scene = Comp::new(64, 48, rate, rate.tick_of(27));
    for i in 0..3 {
        ripple::card(&mut project, &mut scene, i, i as i64 * 9, i as i64 * 9 + 9);
    }
    let comp = project.add_item("Cuts", Label::Sandstone, None, ItemKind::Comp(scene.into()));
    let inserted = ripple::ripple(&project, comp, 9, 3);
    let mut trimmed = project.clone();
    trimmed.comp_mut(comp).unwrap().layers[1].in_point += rate.tick_of(1);
    let mut slipped = project.clone();
    slipped.comp_mut(comp).unwrap().layers[1].start_time += rate.tick_of(1);
    let mut longer = project.clone();
    longer.comp_mut(comp).unwrap().duration += rate.tick_of(3);

    for format in [OutputFormat::PngSequence, OutputFormat::Hevc] {
        let mut output = OutputModule::for_format(format);
        output.codec.rate_control = RateControlMode::Quality;
        output.keyframe_interval = 3;
        output.audio = AudioOutput::Off;
        let original = Case {
            project: project.clone(),
            comp,
            output,
            settings: RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() },
            expression: None,
        };
        for (name, edit) in [("ripple", &inserted), ("trim", &trimmed), ("slip", &slipped), ("lengthen", &longer)] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let cache = DiskCache::open(root.join("cache"), 64 << 20).unwrap();
            let before = original.run(root, Some(&cache));
            let after = Case { project: edit.clone(), ..original.clone() };
            let actual = after.run(root, Some(&cache));
            let fresh = after.run(root, None);
            assert!(fresh.bytes != before.bytes, "{format:?} {name} must change the movie");
            assert!(actual.bytes == fresh.bytes, "{format:?} {name} reused a wrong picture");
            let warm = after.run(root, Some(&cache));
            assert_eq!(warm.hits, fresh.frames, "{format:?} {name} warm control");
            assert!(warm.bytes == fresh.bytes, "{format:?} {name} wrong repeat");
            let undo = original.run(root, Some(&cache));
            assert!(undo.bytes == before.bytes, "{format:?} {name} wrong undo");
            eprintln!("{format:?} {name} recovered {}/{} frames", actual.hits, fresh.frames);
        }
    }
}

fn assert_cut_clock(bytes: &[u8], frames: u64, rate: FrameRate) {
    use craft_media::isobmff::{TrackKind, open};

    let movie = open(bytes).unwrap();
    let video = movie.tracks.iter().find(|t| t.kind == TrackKind::Video).unwrap();
    assert_eq!(video.samples.len() as u64, frames);
    for (k, sample) in video.samples.iter().enumerate() {
        assert_eq!((sample.pts + video.edit_offset) * rate.num, k as i64 * rate.den * i64::from(video.timescale));
        assert_eq!(i64::from(sample.duration) * rate.num, rate.den * i64::from(video.timescale));
        // Three shots of nine frames each, maximum interval six.
        assert_eq!(sample.is_sync, matches!(k % 9, 0 | 6), "sync at {k}");
    }
    let audio = movie.tracks.iter().find(|t| t.kind == TrackKind::Audio).unwrap();
    assert_eq!(audio.edits.len(), 1, "one AAC edit across all video cuts");
    let edit = audio.edits[0];
    assert_eq!(edit.media_time, i64::from(audio.samples[0].duration));
    assert_eq!(edit.segment_duration * rate.num as u64, frames * rate.den as u64 * u64::from(movie.timescale));
}

#[test]
fn cut_cache_reencodes_the_off_grid_middle_shot_and_rebuilds_audio() {
    if std::env::var("EFFECTCRAFT_CUT_CACHE").as_deref() != Ok("1") {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "kept::identity::cut_cache_reencodes_the_off_grid_middle_shot_and_rebuilds_audio", "--nocapture"])
            .env("EFFECTCRAFT_CUT_CACHE", "1")
            .env("RAYON_NUM_THREADS", "2")
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&child.stderr);
        assert!(child.status.success() && log.contains("cut joins complete"), "{log}");
        return;
    }

    let rate = FrameRate::FPS_30;
    let mut project = Project::default();
    let mut scene = Comp::new(64, 48, rate, rate.tick_of(27));
    for i in 0..3 {
        ripple::card(&mut project, &mut scene, i, i as i64 * 9, i as i64 * 9 + 9);
    }
    let media = tempfile::tempdir().unwrap();
    let tone = media.path().join("stereo.wav");
    write_tone(&tone, 1.0);
    let source = effectcraft_media::probe(&tone).unwrap();
    let item = project.add_item("Tone", Label::SeaFoam, None, ItemKind::Footage(source));
    let track = build::layer(&mut project, &scene, "Tone", LayerSource::Footage { item }, (0, 0), None);
    scene.layers.push(track);
    let comp = project.add_item("Cuts", Label::Sandstone, None, ItemKind::Comp(scene.into()));
    for format in [OutputFormat::Hevc, OutputFormat::Av1] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let cache = DiskCache::open(root.join("before"), 64 << 20).unwrap();
        let empty = DiskCache::open(root.join("fresh"), 64 << 20).unwrap();
        let mut output = OutputModule::for_format(format);
        output.codec.rate_control = RateControlMode::Quality;
        output.keyframe_interval = 6;
        output.audio = AudioOutput::On;
        output.audio_channels = 2;
        let original = Case {
            project: project.clone(),
            comp,
            output,
            settings: RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() },
            expression: None,
        };
        let before = original.run(root, Some(&cache));
        let original_keys = cache.keys(Kind::Encoded);
        let mut edit = original.clone();
        edit.project.comp_mut(comp).unwrap().layers[1].props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(25.0);
        // Both the reference and the candidate must use the same GOP layout.
        // The empty cache has no encoded entries from either edit.
        let fresh = edit.run(root, Some(&empty));
        let joined = edit.run(root, Some(&cache));
        assert_eq!(fresh.hits, 0);
        assert!(before.bytes != fresh.bytes);
        assert_eq!(joined.hits, 18, "{format:?} both complete neighbouring shots");
        assert!(joined.bytes == fresh.bytes, "{format:?} changed at a fresh/replayed seam");
        let warm = edit.run(root, Some(&cache));
        assert_eq!(warm.hits, fresh.frames);
        assert!(warm.bytes == fresh.bytes);
        assert_cut_clock(&joined.bytes[0], joined.frames, rate);

        // Replace each edited group in turn with a sealed, correctly sized
        // entry whose second packet falsely claims to start a new GOP.
        // Reject it before muxing anything and keep both adjacent hits.
        for count in [6, 3] {
            let edited = cache.keys(Kind::Encoded).into_iter().filter(|key| !original_keys.contains(key));
            let mut changed = edited.filter_map(|key| {
                let unit = cache.get_encoded(key)?;
                (unit.packets.len() == count).then_some((key, unit))
            });
            let (key, mut unit) = changed.next().expect("missing edited group");
            assert!(changed.next().is_none());
            unit.packets[1].key = true;
            assert!(cache.put_encoded(key, unit, &ReadFiles::default(), cache.drop_generation(), std::time::SystemTime::now()));
            cache.flush();
            assert!(cache.get_encoded(key).unwrap().packets[1].key);
            let repaired = edit.run(root, Some(&cache));
            assert_eq!(repaired.hits, fresh.frames - count as u64);
            assert!(repaired.bytes == fresh.bytes, "{format:?} failed to isolate a damaged group of {count} frames");
            assert_cut_clock(&repaired.bytes[0], repaired.frames, rate);
            assert!(!cache.get_encoded(key).unwrap().packets[1].key);
        }

        // Keep the video closure unchanged. A stale whole-movie hit would
        // deliver the stereo mix again instead of rebuilding mono AAC.
        let mut mono = edit.clone();
        mono.output.audio_channels = 1;
        let remixed = mono.run(root, Some(&cache));
        let mono_cache = DiskCache::open(root.join("mono"), 64 << 20).unwrap();
        let reference = mono.run(root, Some(&mono_cache));
        assert_eq!(reference.hits, 0);
        assert_eq!(remixed.hits, fresh.frames);
        assert!(remixed.bytes != joined.bytes && remixed.bytes == reference.bytes);
        assert_cut_clock(&remixed.bytes[0], remixed.frames, rate);
        let movie = root.join("joined.mp4");
        std::fs::write(&movie, &joined.bytes[0]).unwrap();
        let decoded = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-xerror", "-i"])
            .arg(movie)
            .args(["-map", "0:v:0", "-map", "0:a:0", "-f", "framemd5", "-"])
            .output();
        match decoded {
            Ok(out) => {
                assert!(out.status.success() && out.stderr.is_empty(), "{format:?}: {}", String::from_utf8_lossy(&out.stderr));
                let hashes = String::from_utf8(out.stdout).unwrap();
                let rows = |stream: &str| hashes.lines().filter(|line| line.split_once(',').is_some_and(|(id, _)| id.trim() == stream)).count();
                assert_eq!(rows("0") as u64, joined.frames);
                assert!(rows("1") > 0);
            }
            Err(_) => crate::ffmpeg_skip("ffmpeg not found: skipping the independent join decode"),
        }
    }
    eprintln!("cut joins complete");
}

// A two-frame lead puts all eight three-picture groups off the global grid.
// The extra card is initially hidden by solo, then extended and made visible.
fn occupancy_case(format: OutputFormat) -> Case {
    let rate = FrameRate::FPS_30;
    let mut project = Project::default();
    let mut scene = Comp::new(64, 48, rate, rate.tick_of(26));
    ripple::card(&mut project, &mut scene, 0, 0, 2);
    ripple::card(&mut project, &mut scene, 1, 2, 26);
    ripple::card(&mut project, &mut scene, 2, 6, 7);
    scene.layers[0].switches.solo = true;
    scene.layers[1].switches.solo = true;
    let comp = project.add_item("Solo cuts", Label::Sandstone, None, ItemKind::Comp(scene.into()));
    let mut output = OutputModule::for_format(format);
    output.codec.rate_control = RateControlMode::Quality;
    output.keyframe_interval = 3;
    output.audio = AudioOutput::Off;
    Case { project, comp, output, settings: RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() }, expression: None }
}

fn check_occupancy(format: OutputFormat, exhaustive: bool) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let case = occupancy_case(format);
    let cache = DiskCache::open(root.join("seed"), 64 << 20).unwrap();
    let cold = case.run(root, Some(&cache));
    assert_eq!(cold.hits, 0);
    let mut groups: Vec<_> = cache
        .keys(Kind::Encoded)
        .into_iter()
        .filter_map(|key| {
            let unit = cache.get_encoded(key)?;
            (unit.packets.len() == 3).then_some((key, unit))
        })
        .collect();
    assert_eq!(groups.len(), 8, "a hidden layer split the shot");
    // No dependence on the directory enumeration order. All subsets of
    // these eight keys cover every temporal arrangement of hits and misses.
    groups.sort_unstable_by_key(|&(key, _)| key);
    for mask in 0..=255u32 {
        if !exhaustive && !matches!(mask, 0x55 | 0xaa | 0xff) {
            continue;
        }
        let slot = tempfile::tempdir_in(root).unwrap();
        let subset = DiskCache::open(slot.path().join("subset"), 64 << 20).unwrap();
        for (i, (key, unit)) in groups.iter().enumerate() {
            if mask & (1 << i) != 0 {
                assert!(subset.put_encoded(*key, unit.clone(), &ReadFiles::default(), subset.drop_generation(), std::time::SystemTime::now()));
            }
        }
        subset.flush();
        let joined = case.run(root, Some(&subset));
        assert_eq!(joined.hits, u64::from(mask.count_ones()) * 3, "{format:?} mask {mask:#04x}");
        assert!(joined.bytes == cold.bytes, "{format:?} cache occupancy changed delivery at {mask:#04x}");
    }

    let mut edited = case.clone();
    edited.project.comp_mut(edited.comp).unwrap().layers[2].out_point = FrameRate::FPS_30.tick_of(8);
    let hidden = edited.run(root, Some(&cache));
    assert!(hidden.hits >= cold.frames - 3, "hidden edit invalidated another group");
    assert!(hidden.bytes == cold.bytes, "hidden edit changed the movie");
    edited.project.comp_mut(edited.comp).unwrap().layers[2].switches.solo = true;
    let visible = edited.run(root, Some(&cache));
    let empty = DiskCache::open(root.join("visible"), 64 << 20).unwrap();
    let reference = edited.run(root, Some(&empty));
    assert!(visible.bytes != cold.bytes && visible.bytes == reference.bytes, "revealed layer failed to invalidate");
}

#[test]
fn shot_delivery_is_independent_of_cache_occupancy() {
    // Set EFFECTCRAFT_OCCUPANCY_SWEEP=1 for the full 256 masks per
    // codec and pool size. Isolate the movie and Rayon switches by process.
    let exhaustive = std::env::var("EFFECTCRAFT_OCCUPANCY_SWEEP").as_deref() == Ok("1");
    if std::env::var_os("EFFECTCRAFT_OCCUPANCY_CHILD").is_some() {
        for format in [OutputFormat::Hevc, OutputFormat::Av1] {
            check_occupancy(format, exhaustive);
        }
        eprintln!("occupancy complete");
        return;
    }
    for workers in ["1", "8"] {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "kept::identity::shot_delivery_is_independent_of_cache_occupancy", "--nocapture"])
            .env("EFFECTCRAFT_OCCUPANCY_CHILD", "1")
            .env("EFFECTCRAFT_CUT_CACHE", "1")
            .env("EFFECTCRAFT_TESSERA_REPEATS", "0")
            .env("RAYON_NUM_THREADS", workers)
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&child.stderr);
        assert!(child.status.success() && log.contains("occupancy complete"), "{workers} workers: {log}");
    }
}
