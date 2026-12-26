//! An export takes what an earlier one encoded from the disk cache ([`JobOptions::kept`]): the
//! same file again, and after an edit the one that a whole new export would write.

use std::path::Path;
use std::sync::Arc;

use effectcraft_color::Label;
use effectcraft_export::render_queue::{AudioOutput, Channels, OutputFormat, OutputModule, RateControlMode, RenderSettings, TimeSpan, WebmVideoCodec, sequence_path};
use effectcraft_export::{ExportError, Job, JobOptions, export, export_spliced};
use effectcraft_keyframe::{Keyframe, Value};
use effectcraft_media::MediaPool;
use effectcraft_project::{Comp, ItemId, ItemKind, LayerSource, Project, Solid, build};
use effectcraft_render::disk_cache::DiskCache;
use effectcraft_time::{FrameRate, Tick};

use crate::support::{H, W, write_tone};

mod fragmented;

const FRAMES: u64 = 26;
const KEYINT: u32 = 6;

fn at(k: i64) -> Tick {
    FrameRate::new(10, 1).tick_of(k)
}

/// A bar that moves all the time over a picture file, and a square that shows in frames 8 and 9:
/// in the second group.
fn project(dir: &Path) -> (Project, ItemId) {
    let mut p = Project::default();
    let mut comp = Comp::new(W, H, FrameRate::new(10, 1), at(FRAMES as i64));
    let mut solid = |comp: &Comp, color, w, h| {
        let item = p.add_item("Solid", Label::Red, None, ItemKind::Solid(Solid { color, width: w, height: h, pixel_aspect: 1.0 }));
        build::layer(&mut p, comp, "Solid", LayerSource::Solid { item }, (w, h), None)
    };
    let mut bar = solid(&comp, [0.9, 0.7, 0.1], 10, H);
    bar.props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(at(0), Value::Vec3([5.0, 24.0, 0.0])), Keyframe::new(at(FRAMES as i64), Value::Vec3([60.0, 24.0, 0.0]))];
    let mut square = solid(&comp, [0.1, 0.2, 0.9], 16, 16);
    (square.in_point, square.out_point) = (at(8), at(10));
    comp.layers.extend([square, bar]);
    write_tone(&dir.join("tone.wav"), FRAMES as f64 / 10.0);
    picture(dir, 40);
    for name in ["tone.wav", "back.png"] {
        let f = effectcraft_media::probe(&dir.join(name)).unwrap();
        let size = (f.width, f.height);
        let item = p.add_item(name, Label::SeaFoam, None, ItemKind::Footage(f));
        let l = build::layer(&mut p, &comp, name, LayerSource::Footage { item }, size, None);
        comp.layers.push(l);
    }
    let id = p.add_item("Comp 1", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    (p, id)
}

fn picture(dir: &Path, level: u8) {
    image::RgbaImage::from_fn(W, H, |x, y| image::Rgba([level, (x * 3) as u8, (y * 5) as u8, 255])).save(dir.join("back.png")).unwrap();
}

/// The square in another colour.
fn edited(p: &Project, comp: ItemId) -> Project {
    let mut p = p.clone();
    let LayerSource::Solid { item } = p.comp(comp).unwrap().layers[0].source else { panic!() };
    let ItemKind::Solid(s) = &mut p.items.get_mut(&item).unwrap().kind else { panic!() };
    s.color = [0.9, 0.1, 0.2];
    p
}

/// The files written and the frames that came from an earlier export.
fn run(dir: &Path, project: (&Project, ItemId), om: &OutputModule, kept: Option<&Arc<DiskCache>>) -> (Vec<Vec<u8>>, u64) {
    run_with_policy(dir, project, om, kept, Policy::Groups)
}

#[derive(Clone, Copy)]
enum Policy {
    Groups,
    Default,
    Continuous,
    Even,
}

fn run_with_policy(dir: &Path, project: (&Project, ItemId), om: &OutputModule, kept: Option<&Arc<DiskCache>>, policy: Policy) -> (Vec<Vec<u8>>, u64) {
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    run_with_settings(dir, project, om, kept, policy, &settings)
}

fn run_with_settings(
    dir: &Path,
    (p, comp): (&Project, ItemId),
    om: &OutputModule,
    kept: Option<&Arc<DiskCache>>,
    policy: Policy,
    settings: &RenderSettings,
) -> (Vec<Vec<u8>>, u64) {
    let sequence = om.format.is_sequence();
    let path = dir.join(if sequence { "out_[#####].png" } else { "out.bin" });
    let path = path.to_str().unwrap();
    let job = Job {
        project: p,
        // (nothing decoded before stays)
        footage: &MediaPool::new(),
        expr: None,
        accel: None,
        comp,
        settings,
        output: om,
        path,
        sink: None,
        nested_switches: true,
        options: JobOptions { strict_footage: true, kept: kept.map(|c| &**c), ..Default::default() },
    };
    let mut done = 0;
    let mut progress = |p: &effectcraft_export::Progress| {
        assert!(p.done >= done);
        done = p.done;
        true
    };
    use effectcraft_render::passes::block_on;
    let report = match policy {
        Policy::Groups => export_spliced(&job, &mut progress),
        Policy::Default => export(&job, &mut progress),
        Policy::Continuous => block_on(effectcraft_export::export_continuous_async(&job, &mut progress)),
        Policy::Even => block_on(effectcraft_export::export_even_groups_async(&job, &mut progress)),
    }
    .unwrap();
    assert_eq!((done, report.frames), (FRAMES, FRAMES));
    if let Some(cache) = kept {
        cache.flush();
    }
    let paths = if sequence { (0..FRAMES).map(|k| sequence_path(path, k as i64)).collect() } else { vec![path.to_string()] };
    let files: Vec<Vec<u8>> = paths.iter().map(|p| std::fs::read(p).unwrap()).collect();
    assert_eq!(report.bytes, files.iter().map(|f| f.len() as u64).sum::<u64>());
    (files, report.timing.reused_frames)
}

fn modules() -> Vec<(&'static str, OutputModule)> {
    let module = |format, edit: &dyn Fn(&mut OutputModule)| {
        let mut om = OutputModule::for_format(format);
        om.keyframe_interval = KEYINT;
        om.codec.rate_control = RateControlMode::Quality;
        edit(&mut om);
        om
    };
    let webm = |codec| move |om: &mut OutputModule| om.webm_codec = codec;
    vec![
        ("png", module(OutputFormat::PngSequence, &|_| {})),
        ("prores", module(OutputFormat::ProRes, &|_| {})),
        ("hevc", module(OutputFormat::Hevc, &|_| {})),
        ("av1", module(OutputFormat::Av1, &|_| {})),
        ("vp9", module(OutputFormat::WebM, &webm(WebmVideoCodec::Vp9))),
        ("vp9 alpha", module(OutputFormat::WebM, &|om| om.channels = Channels::Rgba)),
        ("webm av1", module(OutputFormat::WebM, &webm(WebmVideoCodec::Av1))),
        ("h264", module(OutputFormat::H264, &|_| {})),
        ("h264 without B-frames", module(OutputFormat::H264, &|om| om.h264_preset = effectcraft_export::render_queue::H264Preset::Speed)),
        ("hevc bitrate", module(OutputFormat::Hevc, &|om| om.codec.rate_control = RateControlMode::Bitrate)),
        ("av1 bitrate", module(OutputFormat::Av1, &|om| om.codec.rate_control = RateControlMode::Bitrate)),
        ("vp9 bitrate", module(OutputFormat::WebM, &|om| om.webm_bitrate = true)),
    ]
}

/// A rate control carries over from group to group, so a group made on its own differs from the
/// same one in a whole stream.
fn rated(om: &OutputModule) -> bool {
    match om.format {
        OutputFormat::H264 => true,
        OutputFormat::WebM if om.webm_codec == WebmVideoCodec::Vp9 => om.webm_bitrate,
        OutputFormat::Hevc | OutputFormat::Av1 | OutputFormat::WebM => om.codec.rate_control == RateControlMode::Bitrate,
        _ => false,
    }
}

/// `b` shows what `a` does, frame by frame, as our decoders and FFmpeg see them.
fn same_pictures(what: &str, dir: &Path, a: &[u8], b: &[u8]) {
    let (pa, pb) = (dir.join("a.mp4"), dir.join("b.mp4"));
    std::fs::write(&pa, a).unwrap();
    std::fs::write(&pb, b).unwrap();
    let (fa, fb) = (effectcraft_media::probe(&pa).unwrap(), effectcraft_media::probe(&pb).unwrap());
    assert_eq!((fa.duration, fa.frame_rate), (fb.duration, fb.frame_rate), "{what}");
    let pool = MediaPool::new();
    for k in 0..FRAMES as i64 {
        let (a, b) = (pool.frame_at(&fa, at(k)).unwrap(), pool.frame_at(&fb, at(k)).unwrap());
        let off = a.data.iter().zip(&b.data).map(|(a, b)| (0..3).map(|c| (a[c] - b[c]).abs()).sum::<f32>()).sum::<f32>() / a.data.len() as f32;
        assert!(off < 0.05, "{what}: frame {k} is off by {off}");
    }
    let out = std::process::Command::new("ffmpeg").args(["-v", "error", "-xerror", "-i"]).arg(&pb).args(["-f", "null", "-"]).output();
    match out {
        Ok(out) => assert!(out.status.success() && out.stderr.is_empty(), "{what}: {}", String::from_utf8_lossy(&out.stderr)),
        Err(_) => crate::ffmpeg_skip("ffmpeg not found: skipping the oracle"),
    }
}

#[test]
fn a_second_export_writes_the_same_file_from_the_first_and_an_edit_costs_its_group() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let (p, comp) = project(dir);
    let changed = edited(&p, comp);
    for (name, om) in modules() {
        let cache = DiskCache::open(dir.join(format!("cache {name}")), 1 << 30).unwrap();
        let plain = run(dir, (&p, comp), &om, None);
        assert_eq!(plain.1, 0);
        assert!(run(dir, (&p, comp), &om, Some(&cache)) == (plain.0.clone(), 0), "{name}: the first export");
        // In a new session.
        drop(cache);
        let cache = DiskCache::open(dir.join(format!("cache {name}")), 1 << 30).unwrap();
        assert!(run(dir, (&p, comp), &om, Some(&cache)) == (plain.0.clone(), FRAMES), "{name}: the second export");

        let whole = run(dir, (&changed, comp), &om, None).0;
        let (part, reused) = run(dir, (&changed, comp), &om, Some(&cache));
        let made = if om.format.is_sequence() || om.format == OutputFormat::ProRes { 2 } else { u64::from(KEYINT) };
        assert_eq!(reused, FRAMES - made, "{name}");
        assert_ne!(plain.0, whole, "{name}: the edit shows");
        if rated(&om) {
            same_pictures(name, dir, &whole[0], &part[0]);
        } else {
            assert!(whole == part, "{name}: after an edit");
        }
        // Both versions are there now.
        assert!(run(dir, (&changed, comp), &om, Some(&cache)) == (part, FRAMES), "{name}: again");
        assert!(run(dir, (&p, comp), &om, Some(&cache)) == (plain.0, FRAMES), "{name}: the edit undone");
    }
}

#[test]
fn default_export_rejects_mixed_histories_even_when_every_group_is_cached() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let (p, comp) = project(dir);
    let changed = edited(&p, comp);
    for (name, om) in modules().into_iter().filter(|(_, om)| rated(om)) {
        let cache = DiskCache::open(dir.join(name), 1 << 30).unwrap();
        let strict = |p: &Project, cache| run_with_policy(dir, (p, comp), &om, cache, Policy::Default);
        // Populate matching groups, including the edited middle under a different rate history.
        let original = run(dir, (&p, comp), &om, Some(&cache)).0;
        let (_, reused) = run(dir, (&changed, comp), &om, Some(&cache));
        assert!(reused > 0 && reused < FRAMES, "{name}: mixed seed");
        let fresh = strict(&changed, None).0;
        assert_ne!(original, fresh, "{name}: visible edit");
        assert!(strict(&changed, Some(&cache)) == (fresh.clone(), 0), "{name}: reject cached groups");
        assert!(strict(&changed, Some(&cache)) == (fresh, FRAMES), "{name}: repeat");
        assert!(strict(&p, Some(&cache)) == (original.clone(), 0), "{name}: undo");
        assert!(run_with_policy(dir, (&p, comp), &om, Some(&cache), Policy::Continuous) == (original, FRAMES), "{name}: shared history");
    }
}

#[test]
fn continuous_rate_control_never_combines_independently_cached_groups() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let (p, comp) = project(dir);
    let changed = edited(&p, comp);
    for (name, om) in modules().into_iter().filter(|(name, om)| rated(om) || *name == "hevc") {
        let path = dir.join(name);
        let cache = DiskCache::open(&path, 1 << 30).unwrap();
        let whole = |p: &Project, cache: &Arc<DiskCache>| run_with_policy(dir, (p, comp), &om, Some(cache), Policy::Continuous);
        // Even complete coverage by the explicit API's groups proves no common history.
        let original = run(dir, (&p, comp), &om, Some(&cache)).0;
        let first_hits = if rated(&om) { 0 } else { FRAMES };
        assert!(whole(&p, &cache) == (original.clone(), first_hits), "{name}: different policy");
        drop(cache);
        let cache = DiskCache::open(&path, 1 << 30).unwrap();
        assert!(whole(&p, &cache) == (original.clone(), FRAMES), "{name}: persisted history");
        let fresh = run(dir, (&changed, comp), &om, None).0;
        let edit_hits = if rated(&om) { 0 } else { FRAMES - u64::from(KEYINT) };
        assert!(whole(&changed, &cache) == (fresh.clone(), edit_hits), "{name}: edit");
        assert!(whole(&changed, &cache) == (fresh, FRAMES), "{name}: repeat edit");
        assert!(whole(&p, &cache) == (original, FRAMES), "{name}: undo");
    }
}

/// With a rate control for each group, an edited bitrate movie is the one a new export writes,
/// byte for byte, and only the group of the edit is encoded.
#[test]
fn even_groups_make_an_edited_bitrate_movie_the_same_as_a_new_one() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let (p, comp) = project(dir);
    let changed = edited(&p, comp);
    // (the last group is one picture)
    let keyint = 5;
    let taken = |(name, _): &(&str, OutputModule)| name.starts_with("h264") || *name == "av1 bitrate";
    for (name, om) in modules().into_iter().filter(taken) {
        let om = OutputModule { keyframe_interval: keyint, ..om };
        let cache = DiskCache::open(dir.join(name), 1 << 30).unwrap();
        let even = |p: &Project, cache: Option<&Arc<DiskCache>>| run_with_policy(dir, (p, comp), &om, cache, Policy::Even);
        // A continuous history must not stand in for these groups, nor lend them one.
        let continuous = run_with_policy(dir, (&p, comp), &om, Some(&cache), Policy::Continuous).0;
        let plain = even(&p, None).0;
        assert!(even(&p, Some(&cache)) == (plain.clone(), 0), "{name}: the first export");
        assert!(even(&p, Some(&cache)) == (plain.clone(), FRAMES), "{name}: again");
        same_pictures(name, dir, &continuous[0], &plain[0]);

        let fresh = even(&changed, None).0;
        assert_ne!(plain, fresh, "{name}: the edit shows");
        assert!(even(&changed, Some(&cache)) == (fresh.clone(), FRAMES - u64::from(keyint)), "{name}: after an edit");
        assert!(even(&p, Some(&cache)) == (plain, FRAMES), "{name}: the edit undone");
        let decoded = run_with_policy(dir, (&changed, comp), &om, None, Policy::Continuous).0;
        same_pictures(name, dir, &decoded[0], &fresh[0]);
    }
}

#[test]
fn h264_single_picture_runs_are_presented_inside_the_movie_edit() {
    use craft_media::isobmff::{TrackKind, open};
    use effectcraft_export::render_queue::H264Preset;

    let (project, comp) = crate::support::project(None);
    let rate = FrameRate::FPS_29_97;
    for h264_preset in [H264Preset::Speed, H264Preset::Balanced, H264Preset::Quality] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.mp4");
        let output = OutputModule { h264_preset, keyframe_interval: 2, ..OutputModule::for_format(OutputFormat::H264) };
        // First a whole one-frame movie, then a lone frame after a cached two-frame prefix.
        // Reopen the cache each time so a replay must use the offsets saved on disk.
        for (frames, hits) in [(1, None), (1, Some(0)), (1, Some(1)), (2, Some(0)), (3, Some(2)), (3, Some(3))] {
            let cache = hits.map(|_| DiskCache::open(dir.path().join("cache"), 1 << 26).unwrap());
            let time_span = TimeSpan::Custom { start: rate.tick_of(1), end: rate.tick_of(1 + frames) };
            let job = Job {
                project: &project,
                footage: &MediaPool::new(),
                expr: None,
                accel: None,
                comp,
                settings: &RenderSettings { time_span, frame_rate: Some(rate), ..Default::default() },
                output: &output,
                path: path.to_str().unwrap(),
                sink: None,
                nested_switches: true,
                options: JobOptions { strict_footage: true, kept: cache.as_deref(), ..Default::default() },
            };
            let report = export_spliced(&job, &mut |_| true).unwrap();
            assert_eq!(report.timing.reused_frames, hits.unwrap_or(0), "{h264_preset:?} {frames} frames");
            if let Some(cache) = &cache {
                cache.flush();
            }
            let bytes = std::fs::read(&path).unwrap();
            let movie = open(bytes.as_slice()).unwrap();
            let video = movie.tracks.iter().find(|t| t.kind == TrackKind::Video).unwrap();
            assert_eq!(i64::from(video.timescale), rate.num);
            let delay = if h264_preset == H264Preset::Speed { 0 } else { rate.den };
            assert_eq!(video.edit_offset, -delay);
            assert!(video.samples.iter().all(|s| i64::from(s.duration) == rate.den));
            let mut shown: Vec<_> = video.samples.iter().map(|s| s.pts + video.edit_offset).collect();
            shown.sort_unstable();
            assert_eq!(shown, (0..frames).map(|i| i * rate.den).collect::<Vec<_>>(), "{h264_preset:?} {hits:?}");
        }
    }
}

/// H.264 starts groups where the picture changes, too: they are found where they start.
#[test]
fn h264_groups_that_start_at_a_cut_are_found_again() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let (mut p, comp) = project(dir);
    let mut c = p.comp(comp).unwrap().clone();
    let item = p.add_item("Cut", Label::Red, None, ItemKind::Solid(Solid { color: [1.0; 3], width: W, height: H, pixel_aspect: 1.0 }));
    let mut cut = build::layer(&mut p, &c, "Cut", LayerSource::Solid { item }, (W, H), None);
    cut.in_point = at(17);
    c.layers.insert(1, cut);
    *p.comp_mut(comp).unwrap() = c;
    let om = OutputModule { keyframe_interval: 100, ..OutputModule::for_format(OutputFormat::H264) };
    let cache = DiskCache::open(dir.join("cache"), 1 << 30).unwrap();
    let first = run(dir, (&p, comp), &om, Some(&cache));
    assert!(run(dir, (&p, comp), &om, Some(&cache)) == (first.0, FRAMES));
    let changed = edited(&p, comp);
    let (part, reused) = run(dir, (&changed, comp), &om, Some(&cache));
    assert!(reused >= FRAMES - 17 && reused < FRAMES, "{reused}");
    same_pictures("cut", dir, &run(dir, (&changed, comp), &om, None).0[0], &part[0]);
}

#[test]
fn what_no_longer_holds_is_made_again() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let (p, comp) = project(dir);
    for (name, om) in modules().into_iter().filter(|(name, _)| ["png", "prores", "vp9", "h264"].contains(name)) {
        let folder = dir.join(format!("cache {name}"));
        let cache = DiskCache::open(&folder, 1 << 30).unwrap();
        let first = run(dir, (&p, comp), &om, Some(&cache)).0;

        // Damaged past the head that a look before the export reads.
        let folders = std::fs::read_dir(folder.join("encoded")).unwrap();
        for path in folders.flat_map(|sub| std::fs::read_dir(sub.unwrap().path()).unwrap()).map(|file| file.unwrap().path()) {
            let mut data = std::fs::read(&path).unwrap();
            let end = data.len() - 12;
            data[end] ^= 1;
            std::fs::write(&path, data).unwrap();
        }
        let (again, reused) = run(dir, (&p, comp), &om, Some(&cache));
        assert_eq!(reused, 0, "{name}: damaged");
        if rated(&om) {
            same_pictures(name, dir, &first[0], &again[0]);
        } else {
            assert!(first == again, "{name}: damaged");
        }

        // Another quality.
        let other = OutputModule { quality: 40, bitrate_kbps: 300, prores_profile: effectcraft_export::render_queue::ProResProfile::Lt, ..om.clone() };
        assert_eq!(run(dir, (&p, comp), &other, Some(&cache)).1, 0, "{name}: other settings");

        // The picture file changes behind the project's back.
        assert_eq!(run(dir, (&p, comp), &om, Some(&cache)).1, FRAMES, "{name}");
        picture(dir, 200);
        let (new, reused) = run(dir, (&p, comp), &om, Some(&cache));
        assert_eq!(reused, 0, "{name}: a changed file");
        assert!(new == run(dir, (&p, comp), &om, None).0, "{name}: a changed file");
        picture(dir, 40);
    }
}

#[test]
fn changing_a_source_after_buffered_replay_preserves_the_previous_delivery() {
    for (name, om) in modules().into_iter().filter(|(name, _)| ["png", "prores", "h264", "vp9 bitrate"].contains(name)) {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let (p, comp) = project(dir);
        let cache = DiskCache::open(dir.join("cache"), 1 << 30).unwrap();
        let seed = || run_with_policy(dir, (&p, comp), &om, Some(&cache), Policy::Default);
        let first = seed();
        assert!(seed() == (first.0, FRAMES), "{name}: warm cache");
        let path = dir.join(if om.format.is_sequence() { "out_[#####].png" } else { "out.bin" });
        let path = path.to_str().unwrap();
        let previous = if om.format.is_sequence() { sequence_path(path, 0) } else { path.to_string() };
        std::fs::write(&previous, b"previous delivery").unwrap();
        let job = Job {
            project: &p,
            footage: &MediaPool::new(),
            expr: None,
            accel: None,
            comp,
            settings: &RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() },
            output: &om,
            path,
            sink: None,
            nested_switches: true,
            options: JobOptions { strict_footage: true, kept: Some(&cache), ..Default::default() },
        };
        let result = export(&job, &mut |progress| {
            if progress.done == FRAMES {
                std::fs::remove_file(dir.join("back.png")).unwrap();
            }
            true
        });
        let error = result.unwrap_err().to_string();
        assert!(error.contains("source changed while replaying"), "{name}: {error}");
        assert_eq!(std::fs::read(previous).unwrap(), b"previous delivery", "{name}");
    }
}

#[test]
fn a_cancelled_export_leaves_whole_pieces_only() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let (p, comp) = project(dir);
    for (name, om) in modules().into_iter().filter(|(name, _)| ["prores", "hevc", "h264"].contains(name)) {
        let cache = DiskCache::open(dir.join(format!("cache {name}")), 1 << 30).unwrap();
        let path = dir.join("cancelled.bin");
        let job = Job {
            project: &p,
            footage: &MediaPool::new(),
            expr: None,
            accel: None,
            comp,
            settings: &RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() },
            output: &om,
            path: path.to_str().unwrap(),
            sink: None,
            nested_switches: true,
            options: JobOptions { strict_footage: true, kept: Some(&cache), ..Default::default() },
        };
        assert!(matches!(export_spliced(&job, &mut |p| p.done < FRAMES / 2), Err(ExportError::Cancelled)), "{name}");
        cache.flush();
        let whole = run(dir, (&p, comp), &om, None).0;
        let (after, reused) = run(dir, (&p, comp), &om, Some(&cache));
        assert!(reused < FRAMES, "{name}: {reused}");
        if rated(&om) {
            same_pictures(name, dir, &whole[0], &after[0]);
        } else {
            assert!(whole == after, "{name}");
        }
    }
}

#[test]
fn replaying_a_webm_group_across_many_clusters_keeps_every_payload() {
    // Two frames per mux group. A seven-frame GOP ends inside a group
    // and the next batch resumes partway through the following GOP.
    rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap().install(|| {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let (p, comp) = project(dir);
        for codec in [WebmVideoCodec::Vp9, WebmVideoCodec::Av1] {
            let mut om = OutputModule::for_format(OutputFormat::WebM);
            om.webm_codec = codec;
            om.keyframe_interval = 7;
            if codec == WebmVideoCodec::Vp9 {
                om.channels = Channels::Rgba;
            }
            let cache = DiskCache::open(dir.join(format!("{codec:?}")), 1 << 28).unwrap();
            let original = run(dir, (&p, comp), &om, Some(&cache));
            let replay = run(dir, (&p, comp), &om, Some(&cache));
            assert_eq!(replay.1, FRAMES);
            assert!(original.0 == replay.0, "{codec:?} changed when replayed across cluster boundaries");
        }
    });
}

#[test]
fn repeat_dag_a_shared_leaf_invalidates_both_time_windows_and_undo_replays() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let (mut p, leaf) = project(dir);
    let comp = || Comp::new(W, H, FrameRate::new(10, 1), at(FRAMES as i64));
    // One direct edge and one through another composition. The square in the
    // shared source is visible in two non-adjacent groups, each at a different
    // output time. The last group is short and unaffected by the edit.
    let mut wrapper = comp();
    let nested = build::layer(&mut p, &wrapper, "Nested", LayerSource::Comp { item: leaf }, (W, H), None);
    wrapper.layers.push(nested);
    let wrapper = p.add_item("Wrapper", Label::Red, None, ItemKind::Comp(wrapper.into()));
    let mut outer = comp();
    let mut first = build::layer(&mut p, &outer, "First", LayerSource::Comp { item: leaf }, (W, H), None);
    let mut second = build::layer(&mut p, &outer, "Second", LayerSource::Comp { item: wrapper }, (W, H), None);
    first.out_point = at(12);
    second.start_time = first.out_point;
    second.in_point = first.out_point;
    outer.layers.extend([first, second]);
    let root = p.add_item("Root", Label::Red, None, ItemKind::Comp(outer.into()));
    let changed = edited(&p, leaf);
    for format in [OutputFormat::PngSequence, OutputFormat::Hevc] {
        let mut om = OutputModule::for_format(format);
        om.keyframe_interval = KEYINT;
        om.codec.rate_control = RateControlMode::Quality;
        om.audio = effectcraft_export::render_queue::AudioOutput::Off;
        let cache_path = dir.join(format!("dag-{format:?}"));
        let cache = DiskCache::open(&cache_path, 1 << 28).unwrap();
        let export = |project: &Project, cache: Option<&Arc<DiskCache>>| run_with_policy(dir, (project, root), &om, cache, Policy::Default);
        let original = export(&p, Some(&cache)).0;
        drop(cache);
        let cache = DiskCache::open(&cache_path, 1 << 28).unwrap();
        let cold = export(&changed, None).0;
        assert!(original != cold, "{format:?} must show the leaf edit");
        if format.is_sequence() {
            let affected: Vec<_> = original.iter().zip(&cold).enumerate().filter_map(|(i, (a, b))| (a != b).then_some(i)).collect();
            assert_eq!(affected, [8, 9, 20, 21]);
        }
        let (warm, hits) = export(&changed, Some(&cache));
        assert!(warm == cold, "{format:?} stale shared descendant");
        let missed = if format.is_sequence() { 4 } else { 2 * u64::from(KEYINT) };
        assert_eq!(hits, FRAMES - missed, "{format:?} unrelated groups should survive");
        assert!(export(&changed, Some(&cache)) == (cold, FRAMES), "{format:?} repeat");
        assert!(export(&p, Some(&cache)) == (original, FRAMES), "{format:?} undo");
    }
}

#[test]
fn repeat_fields_match_cold_after_cadence_parity_depth_and_phase_edits() {
    use effectcraft_export::render_queue::{ColorDepth, FieldRender, Pulldown, StillBitDepth};

    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let (mut p, comp) = project(dir);
    let scene = p.comp_mut(comp).unwrap();
    scene.width -= 1;
    scene.height -= 1;
    scene.layers[3].props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(43.0);
    let cache = DiskCache::open(dir.join("cache"), 1 << 28).unwrap();
    let mut om = OutputModule::for_format(OutputFormat::PngSequence);
    om.channels = Channels::Rgba;

    // Keep every prior entry live. The same first field can be followed by a
    // different second field, or the same pair woven in the opposite order.
    let mut first = None;
    let mut partial = false;
    for (i, pulldown) in Pulldown::ALL.into_iter().enumerate() {
        for field_render in [FieldRender::UpperFirst, FieldRender::LowerFirst] {
            for phase in [0, 1] {
                let deep = i >= 4;
                om.still_bit_depth = if deep { StillBitDepth::Bpc16 } else { StillBitDepth::Bpc8 };
                let settings = RenderSettings {
                    time_span: TimeSpan::LengthOfComp,
                    field_render,
                    pulldown,
                    pulldown_origin: Some((Tick::ZERO, phase)),
                    color_depth: if deep { ColorDepth::Bpc16 } else { ColorDepth::Bpc8 },
                    ..Default::default()
                };
                let render = |kept| run_with_settings(dir, (&p, comp), &om, kept, Policy::Default, &settings);
                let cold = render(None).0;
                if i == 0 && phase == 0 {
                    if let Some(upper) = &first {
                        assert_ne!(upper, &cold, "the moving bar must distinguish field order");
                    } else {
                        first = Some(cold.clone());
                    }
                }
                let (actual, hits) = render(Some(&cache));
                partial |= hits > 0 && hits < FRAMES;
                for (k, (warm, reference)) in actual.iter().zip(&cold).enumerate() {
                    assert!(warm == reference, "{field_render:?} {pulldown:?} phase {phase} frame {k}");
                }
                let (again, hits) = render(Some(&cache));
                assert_eq!(hits, FRAMES, "{settings:?}");
                assert!(again == cold);
            }
        }
    }
    assert!(partial, "the cadence edits must exercise mixed fresh and retained output");
}

#[test]
fn repeat_movie_will_not_substitute_eight_bit_groups_for_main10() {
    use effectcraft_export::render_queue::CodecProfile;

    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let (p, comp) = project(dir);
    let cache = DiskCache::open(dir.join("cache"), 1 << 28).unwrap();
    let mut om = OutputModule::for_format(OutputFormat::Hevc);
    om.keyframe_interval = KEYINT;
    om.codec.rate_control = RateControlMode::Quality;
    let mut original = None;
    for (profile, expected) in [(CodecProfile::Main, 0), (CodecProfile::Main10, 0), (CodecProfile::Main, FRAMES)] {
        om.codec.profile = profile;
        let render = |kept| run_with_policy(dir, (&p, comp), &om, kept, Policy::Default);
        let reference = render(None).0;
        let (actual, hits) = render(Some(&cache));
        assert_eq!(hits, expected);
        assert!(actual == reference);
        if profile == CodecProfile::Main10 {
            assert_ne!(original.as_ref(), Some(&reference));
        } else {
            original = Some(reference.clone());
        }
        assert!(render(Some(&cache)) == (reference, FRAMES));
    }
}

#[test]
fn webm_quality_reopens_only_the_edited_first_or_short_last_group() {
    let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build().unwrap();
    pool.install(|| {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let (mut original, comp) = project(dir);
        let mut video = OutputModule {
            webm_codec: WebmVideoCodec::Av1,
            keyframe_interval: KEYINT,
            audio: AudioOutput::Off,
            ..OutputModule::for_format(OutputFormat::WebM)
        };
        video.codec.rate_control = RateControlMode::Quality;
        let interval = u64::from(KEYINT);
        for start in [0, FRAMES / interval * interval] {
            let square = &mut original.comp_mut(comp).unwrap().layers[0];
            square.in_point = at(start as i64);
            square.out_point = at(start as i64 + 2);
            let cache = DiskCache::open(dir.join(format!("edge-{start}")), 1 << 28).unwrap();
            let before = run_with_policy(dir, (&original, comp), &video, Some(&cache), Policy::Continuous);
            let changed = edited(&original, comp);
            let mixed = run_with_policy(dir, (&changed, comp), &video, Some(&cache), Policy::Continuous);
            assert_eq!(mixed.1, FRAMES - interval.min(FRAMES - start));
            assert!(before.0 != mixed.0);
            assert!(mixed.0 == run_with_policy(dir, (&changed, comp), &video, None, Policy::Continuous).0);
            assert!(run_with_policy(dir, (&changed, comp), &video, Some(&cache), Policy::Continuous) == (mixed.0, FRAMES));
        }
    });
}

#[test]
fn webm_soundtrack_variants_follow_exact_replay_and_refuse_an_independent_rate() {
    use effectcraft_export::export_av1_ladder;
    use effectcraft_render::passes::block_on;

    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let (original, comp) = project(dir);
    let changed = edited(&original, comp);
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    for mode in [RateControlMode::Bitrate, RateControlMode::Quality] {
        let cache = DiskCache::open(dir.join(format!("{mode:?}-cache")), 1 << 28).unwrap();
        let mut video = OutputModule {
            webm_codec: WebmVideoCodec::Av1,
            keyframe_interval: KEYINT,
            audio: AudioOutput::Off,
            bitrate_kbps: 500,
            ..OutputModule::for_format(OutputFormat::WebM)
        };
        video.codec.rate_control = mode;
        let mono = OutputModule { audio: AudioOutput::On, audio_channels: 1, ..video.clone() };
        let changed_rate = OutputModule { bitrate_kbps: 100, ..video.clone() };
        let hits = if rated(&video) { 0 } else { FRAMES - u64::from(KEYINT) };
        for (name, source, expected) in [("cold", &original, 0), ("warm", &original, FRAMES), ("edit", &changed, hits)] {
            let [master, sound, refused, later] = ["master", "sound", "rate", "later"].map(|s| dir.join(format!("{mode:?}-{name}-{s}.webm")));
            let job = Job {
                project: source,
                footage: &MediaPool::new(),
                expr: None,
                accel: None,
                comp,
                settings: &settings,
                output: &video,
                path: master.to_str().unwrap(),
                sink: None,
                nested_switches: true,
                options: JobOptions { strict_footage: true, kept: Some(&cache), ..Default::default() },
            };
            let targets = [(&mono, sound.to_str().unwrap()), (&changed_rate, refused.to_str().unwrap()), (&video, later.to_str().unwrap())];
            if expected == FRAMES {
                let result = block_on(export_av1_ladder(&job, &targets, &mut |p| p.done < p.total));
                assert!(matches!(result, Err(ExportError::Cancelled)));
                assert!(!master.exists() && !sound.exists());
            }
            let (report, mut stages) = block_on(export_av1_ladder(&job, &targets, &mut |_| true)).unwrap();
            cache.flush();
            assert_eq!(report.timing.reused_frames, expected, "{name} {mode:?}");
            assert!(!report.audio && !sound.exists());
            assert_eq!(stages.len(), 1);
            assert!(stages.pop().unwrap().publish(None).unwrap().audio);
            assert!(!refused.exists() && !later.exists());
            for (path, module) in [(&master, &video), (&sound, &mono)] {
                let reference = run_with_policy(dir, (source, comp), module, None, Policy::Continuous).0;
                assert!(std::fs::read(path).unwrap() == reference[0], "{path:?} diverged");
            }
        }
    }
}

#[test]
fn av1_fanout_interleaves_cached_and_fresh_groups_with_live_opus() {
    use effectcraft_export::export_av1_fanout;
    use effectcraft_render::passes::block_on;

    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let (original, comp) = project(dir);
    let changed = edited(&original, comp);
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    for mode in [RateControlMode::Bitrate, RateControlMode::Quality] {
        let cache = DiskCache::open(dir.join(format!("{mode:?}-cache")), 1 << 28).unwrap();
        let mut mp4 = OutputModule::for_format(OutputFormat::Av1);
        mp4.keyframe_interval = KEYINT;
        mp4.codec.rate_control = mode;
        mp4.audio = AudioOutput::Off;
        let webm = OutputModule {
            format: OutputFormat::WebM,
            webm_codec: WebmVideoCodec::Av1,
            audio: AudioOutput::On,
            audio_channels: 1,
            ..mp4.clone()
        };
        // A warm rate-controlled stream is indivisible. On an edit only
        // the quality path can mix hits and a newly encoded middle GOP.
        let hits = if rated(&mp4) { 0 } else { FRAMES - u64::from(KEYINT) };
        for (name, source, expected) in [("cold", &original, 0), ("warm", &original, FRAMES), ("edit", &changed, hits)] {
            let master = dir.join(format!("{mode:?}-{name}.mp4"));
            let follower = dir.join(format!("{mode:?}-{name}.webm"));
            let job = Job {
                project: source,
                footage: &MediaPool::new(),
                expr: None,
                accel: None,
                comp,
                settings: &settings,
                output: &mp4,
                path: master.to_str().unwrap(),
                sink: None,
                nested_switches: true,
                options: JobOptions { strict_footage: true, kept: Some(&cache), ..Default::default() },
            };
            let targets = [(&webm, follower.to_str().unwrap())];
            if expected == FRAMES {
                let result = block_on(export_av1_fanout(&job, &targets, &mut |p| p.done < p.total));
                assert!(matches!(result, Err(ExportError::Cancelled)));
                assert!(!master.exists() && !follower.exists());
            }
            let (report, mut stages) = block_on(export_av1_fanout(&job, &targets, &mut |_| true)).unwrap();
            cache.flush();
            assert_eq!(report.timing.reused_frames, expected, "{name} {mode:?}");
            assert!(!report.audio && !follower.exists());
            assert_eq!(stages.len(), 1);
            assert!(stages.pop().unwrap().publish(None).unwrap().audio);
            for (path, module) in [(&master, &mp4), (&follower, &webm)] {
                let reference = run_with_policy(dir, (source, comp), module, None, Policy::Continuous).0;
                assert!(std::fs::read(path).unwrap() == reference[0], "{path:?} diverged");
            }
        }
    }
}

#[test]
fn same_job_sequence_replay_preserves_irregular_poses_and_a_single_frame_edit() {
    // Isolate the switch and make the admission windows smaller than the
    // irregular pattern. No global process settings change in the parent.
    if std::env::var_os("EFFECTCRAFT_SEQUENCE_REPEAT_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "kept::same_job_sequence_replay_preserves_irregular_poses_and_a_single_frame_edit", "--nocapture"])
            .env("EFFECTCRAFT_SEQUENCE_REPEAT_CHILD", "1")
            .env("EFFECTCRAFT_TESSERA_SEQUENCE_REPEATS", "1")
            .env("EFFECTCRAFT_PNG_CYCLE", "0")
            .env("RAYON_NUM_THREADS", "2")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let (mut p, comp) = project(dir);
    let scene = p.comp_mut(comp).unwrap();
    scene.width -= 1;
    scene.height -= 1;
    scene.layers[3].props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(43.0);
    // A and B return after different gaps. A single other pose between
    // matching neighbours must survive even when all earlier poses hit.
    scene.layers[1].props.prop_mut("transform/position").unwrap().keys = (0..FRAMES)
        .map(|k| {
            let x = if k == 17 { 29.0 } else { [6.0, 53.0, 6.0, 53.0, 41.0][k as usize % 5] };
            Keyframe::new(at(k as i64), Value::Vec3([x, 24.0, 0.0]))
        })
        .collect();
    let mut generated = p.clone();
    generated.comp_mut(comp).unwrap().layers.truncate(2);
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let path = dir.join("out_[#####].png");
    let path = path.to_str().unwrap();
    let cases = [("footage", &p, cfg!(unix)), ("generated", &generated, true)];
    for ((name, p, expect_repeat), format) in cases.into_iter().flat_map(|case| [OutputFormat::PngSequence, OutputFormat::TargaSequence].map(|f| (case, f))) {
        let mut om = OutputModule::for_format(format);
        om.channels = Channels::Rgba;
        let cold = run_with_policy(dir, (p, comp), &om, None, Policy::Default).0;
        assert_eq!(cold[16], cold[18]);
        assert_ne!(cold[17], cold[2]);
        assert_eq!(cold[2], cold[12]);
        let cache = DiskCache::open(dir.join(format!("{name}-{format:?}-cache")), 1 << 28).unwrap();
        let job = Job {
            project: p,
            footage: &MediaPool::new(),
            expr: None,
            accel: None,
            comp,
            settings: &settings,
            output: &om,
            path,
            sink: None,
            nested_switches: true,
            options: JobOptions { strict_footage: true, kept: Some(&cache), ..Default::default() },
        };
        let report = export(&job, &mut |_| {
            // Make the asynchronous writer deterministic only in this test.
            cache.flush();
            true
        })
        .unwrap();
        assert_eq!(report.timing.reused_frames, 0);
        assert_eq!(report.timing.encoder.contains("files reused within this sequence"), expect_repeat, "{name} {}", report.timing.encoder);
        if name == "generated" {
            // Three recurring positions, the isolated edit and two frames
            // with the square. The writer flush above removes pending races.
            let hits = cache.stats().hits;
            assert!((1..=6).contains(&hits), "{format:?} read {hits} payloads for at most six poses");
        }
        assert_eq!(report.bytes, cold.iter().map(|data| data.len() as u64).sum::<u64>());
        for (k, expected) in cold.iter().enumerate() {
            assert_eq!(&std::fs::read(sequence_path(path, k as i64)).unwrap(), expected, "{format:?} frame {k}");
        }
        assert!(run_with_policy(dir, (p, comp), &om, Some(&cache), Policy::Default) == (cold, FRAMES));
    }
    alternating_files_after_reopen(dir, &mut p, comp);
}

fn alternating_files_after_reopen(dir: &Path, project: &mut Project, comp: ItemId) {
    let layers = &mut project.comp_mut(comp).unwrap().layers;
    layers.remove(0);
    layers[0].props.prop_mut("transform/position").unwrap().keys = (0..FRAMES)
        .map(|k| Keyframe::new(at(k as i64), Value::Vec3([if k % 2 == 0 { 6.0 } else { 53.0 }, 24.0, 0.0])))
        .collect();
    let output = OutputModule::for_format(OutputFormat::PngSequence);
    let cold = run(dir, (project, comp), &output, None).0;
    assert_ne!(cold[0], cold[1]);
    let open = || DiskCache::open(dir.join("loop-cache"), 1 << 28).unwrap();
    let cache = open();
    assert!(run(dir, (project, comp), &output, Some(&cache)) == (cold.clone(), 0));
    drop(cache);
    let cache = open();
    let path = dir.join("loop_[#####].png");
    let path = path.to_str().unwrap();
    for k in [8, 9] {
        std::fs::write(sequence_path(path, k), b"keep").unwrap();
    }
    let job = Job {
        project,
        footage: &MediaPool::new(),
        expr: None,
        accel: None,
        comp,
        settings: &RenderSettings { time_span: TimeSpan::LengthOfComp, skip_existing: true, ..Default::default() },
        output: &output,
        path,
        sink: None,
        nested_switches: true,
        options: JobOptions { strict_footage: true, kept: Some(&cache), ..Default::default() },
    };
    let before = cache.stats().hits;
    let report = export(&job, &mut |_| true).unwrap();
    assert_eq!(report.timing.reused_frames, FRAMES - 2);
    assert_eq!(cache.stats().hits - before, 2, "one verified payload per pose across the skipped window");
    for (k, data) in cold.iter().enumerate() {
        let expected: &[u8] = if matches!(k, 8 | 9) { b"keep" } else { data };
        assert_eq!(std::fs::read(sequence_path(path, k as i64)).unwrap(), expected, "frame {k}");
    }

    // The first envelope fits by itself. The second cannot be retained
    // beside it. Releasing the set must leave regular reads available.
    let size = cache.keys(effectcraft_render::disk_cache::Kind::Encoded).into_iter().map(|key| cache.encoded_bytes(key).unwrap()).max().unwrap();
    let mut replacement = Job {
        settings: &RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() },
        options: JobOptions { strict_footage: true, kept: Some(&cache), cache_budget: Some(size as usize), ..Default::default() },
        ..job
    };
    let before = cache.stats().hits;
    assert_eq!(export(&replacement, &mut |_| true).unwrap().timing.reused_frames, FRAMES);
    assert!(cache.stats().hits - before > 2, "the aggregate budget must force ordinary reads");
    for (k, data) in cold.iter().enumerate() {
        assert_eq!(&std::fs::read(sequence_path(path, k as i64)).unwrap(), data);
    }

    // A purge at the last callback must still protect an existing output.
    replacement.options.cache_budget = None;
    let marker = sequence_path(path, 1);
    std::fs::write(&marker, b"previous export").unwrap();
    let result = export(&replacement, &mut |progress| {
        if progress.done == FRAMES {
            let _ = cache.clear();
        }
        true
    });
    assert!(result.unwrap_err().to_string().contains("source changed while replaying"));
    assert_eq!(std::fs::read(marker).unwrap(), b"previous export");
}

#[test]
fn repeat_sequence_shares_one_verified_file_across_batches_and_respects_interior_cuts() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let (mut p, comp) = project(dir);
    // Leave only the backing image, then introduce a short cut surrounded
    // by identical addresses. A first/last comparison would lose the cut.
    let layers = &mut p.comp_mut(comp).unwrap().layers;
    layers.remove(1);
    let mut card = layers.remove(0);
    let cache = DiskCache::open(dir.join("cache"), 1 << 28).unwrap();
    let om = OutputModule::for_format(OutputFormat::PngSequence);
    let render = |project, kept| run_with_policy(dir, (project, comp), &om, kept, Policy::Default);
    let cold = render(&p, None).0;
    assert!(render(&p, Some(&cache)) == (cold.clone(), 0));
    let before = cache.stats().hits;
    assert!(render(&p, Some(&cache)) == (cold.clone(), FRAMES));
    assert_eq!(cache.stats().hits - before, 1, "the full hold needs one sealed payload read");

    let mut cut = p.clone();
    (card.in_point, card.out_point) = (at(1), at(2));
    cut.comp_mut(comp).unwrap().layers.insert(0, card);
    let edited = render(&cut, None).0;
    assert_ne!(edited[1], cold[1]);
    assert_eq!(edited[2..], cold[2..]);
    assert!(render(&cut, Some(&cache)) == (edited.clone(), FRAMES - 1));
    assert!(render(&cut, Some(&cache)) == (edited, FRAMES));
    assert!(render(&p, Some(&cache)) == (cold, FRAMES));
}

#[test]
fn repeat_sequence_reload_between_batches_revokes_held_bytes_before_publication() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let (mut p, comp) = project(dir);
    let layers = &mut p.comp_mut(comp).unwrap().layers;
    layers.remove(1);
    layers.remove(0);
    let cache = DiskCache::open(dir.join("cache"), 1 << 28).unwrap();
    let om = OutputModule::for_format(OutputFormat::PngSequence);
    let original = run(dir, (&p, comp), &om, Some(&cache)).0;
    let path = dir.join("out_[#####].png");
    let path = path.to_str().unwrap();
    let job = Job {
        project: &p,
        footage: &MediaPool::new(),
        expr: None,
        accel: None,
        comp,
        settings: &RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() },
        output: &om,
        path,
        sink: None,
        nested_switches: true,
        options: JobOptions { strict_footage: true, kept: Some(&cache), ..Default::default() },
    };
    let before = cache.stats().hits;
    let mut dropped = false;
    let result = export(&job, &mut |progress| {
        if !dropped && progress.done > 0 && progress.done < FRAMES {
            assert!(cache.stats().hits > before);
            cache.drop_files([dir.join("back.png").to_str().unwrap()]);
            dropped = true;
        }
        true
    });
    assert!(dropped);
    assert!(result.unwrap_err().to_string().contains("source changed while replaying"));
    for (k, bytes) in original.iter().enumerate() {
        assert_eq!(std::fs::read(sequence_path(path, k as i64)).unwrap(), *bytes);
    }
}

#[test]
fn warm_png_revisits_read_each_pose_once_and_keep_destinations_independent() {
    if std::env::var_os("EFFECTCRAFT_WARM_PNG_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "kept::warm_png_revisits_read_each_pose_once_and_keep_destinations_independent", "--nocapture"])
            .env("EFFECTCRAFT_WARM_PNG_CHILD", "1")
            .env("EFFECTCRAFT_TESSERA_SEQUENCE_REPEATS", "1")
            .env("EFFECTCRAFT_PNG_CYCLE", "0")
            .env("RAYON_NUM_THREADS", "2")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let (mut project, comp) = project(dir);
    let scene = project.comp_mut(comp).unwrap();
    scene.layers.remove(0);
    // Keep the decoded backing plate. A single hold reverses the phase
    // halfway through, so replaying an inferred period loses the edit.
    scene.layers[0].props.prop_mut("transform/position").unwrap().keys = (0..FRAMES)
        .map(|k| {
            let x = if k.is_multiple_of(2) == (k < 13) { 6.0 } else { 53.0 };
            Keyframe::new(at(k as i64), Value::Vec3([x, 24.0, 0.0]))
        })
        .collect();
    let cache = DiskCache::open(dir.join("cache"), 1 << 28).unwrap();
    let om = OutputModule::for_format(OutputFormat::PngSequence);
    let render = |kept| run_with_policy(dir, (&project, comp), &om, kept, Policy::Default);
    let reference = render(None).0;
    assert_ne!(reference[0], reference[1]);
    assert_eq!(reference[0], reference[13]);
    assert!(render(Some(&cache)) == (reference.clone(), 0));
    let before = cache.stats().hits;
    assert!(render(Some(&cache)) == (reference.clone(), FRAMES));
    assert_eq!(cache.stats().hits - before, 2, "one sealed read for each independent PNG");

    let pattern = dir.join("out_[#####].png");
    let path = pattern.to_str().unwrap();
    std::fs::write(sequence_path(path, 0), b"edited separately").unwrap();
    assert_eq!(std::fs::read(sequence_path(path, 13)).unwrap(), reference[13]);
    assert!(render(Some(&cache)) == (reference.clone(), FRAMES));

    // A source reload after the first window must invalidate the original
    // proof and leave the published sequence intact.
    let job = Job {
        project: &project,
        footage: &MediaPool::new(),
        expr: None,
        accel: None,
        comp,
        settings: &RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() },
        output: &om,
        path,
        sink: None,
        nested_switches: true,
        options: JobOptions { strict_footage: true, kept: Some(&cache), ..Default::default() },
    };
    let mut dropped = false;
    let result = export(&job, &mut |progress| {
        if !dropped && progress.done > 0 && progress.done < FRAMES {
            cache.drop_files([dir.join("back.png").to_str().unwrap()]);
            dropped = true;
        }
        true
    });
    assert!(dropped);
    assert!(result.unwrap_err().to_string().contains("source changed while replaying"));
    for (k, bytes) in reference.iter().enumerate() {
        assert_eq!(std::fs::read(sequence_path(path, k as i64)).unwrap(), *bytes);
    }
}

#[test]
fn auto_h264_shares_only_the_selected_presets_history() {
    use effectcraft_export::render_queue::H264Preset;

    // One slice even on a large runner. Enough pixels per second to
    // exercise Speed without encoding a long movie or mocking the pool.
    let (mut p, comp) = crate::support::project(None);
    let scene = p.comp_mut(comp).unwrap();
    scene.width = 4096;
    scene.height = 64;
    scene.layers[0].in_point = Tick::ZERO;
    let rate = FrameRate::new(60, 1);
    let time_span = TimeSpan::Custom { start: Tick::ZERO, end: rate.tick_of(5) };
    let settings = RenderSettings { time_span, frame_rate: Some(rate), ..Default::default() };
    let dir = tempfile::tempdir().unwrap();
    let cache = DiskCache::open(dir.path().join("cache"), 1 << 26).unwrap();
    let path = dir.path().join("result.mp4");
    let run = |h264_preset, kept| {
        let output = OutputModule { h264_preset, bitrate_kbps: 8000, ..OutputModule::for_format(OutputFormat::H264) };
        let job = Job {
            project: &p,
            footage: &MediaPool::new(),
            expr: None,
            accel: None,
            comp,
            settings: &settings,
            output: &output,
            path: path.to_str().unwrap(),
            sink: None,
            nested_switches: true,
            options: JobOptions { strict_footage: true, kept, ..Default::default() },
        };
        let report = export(&job, &mut |_| true).unwrap();
        cache.flush();
        (std::fs::read(&path).unwrap(), report.timing)
    };
    let (speed, _) = run(H264Preset::Speed, None);
    let (balanced, _) = run(H264Preset::Balanced, Some(cache.as_ref()));
    let (auto, decision) = run(H264Preset::Auto, Some(cache.as_ref()));
    assert!(decision.encoder.contains("Auto chose Speed") && decision.encoder.contains("no B-frames"), "{decision:?}");
    assert_eq!(decision.reused_frames, 0);
    assert!(auto == speed && auto != balanced);
    let (replayed, repeat) = run(H264Preset::Speed, Some(cache.as_ref()));
    assert!(replayed == speed && repeat.reused_frames == decision.frames);
}

#[test]
fn cold_artwork_returns_across_classification_windows_and_vetoes_a_new_final_pose() {
    if std::env::var_os("EFFECTCRAFT_COLD_POSES_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "kept::cold_artwork_returns_across_classification_windows_and_vetoes_a_new_final_pose", "--nocapture"])
            .env("EFFECTCRAFT_COLD_POSES_CHILD", "1")
            .env("EFFECTCRAFT_SEQUENCE_POSES", "1")
            .env("EFFECTCRAFT_PNG_CYCLE", "0")
            .env("EFFECTCRAFT_TESSERA_SEQUENCE_REPEATS", "0")
            .env("RAYON_NUM_THREADS", "2")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let rate = FrameRate::FPS_25;
    for novel in [false, true] {
        let mut project = Project::default();
        let mut comp = Comp::new(33, 17, rate, rate.tick_of(100));
        let mut card = build::layer(&mut project, &comp, "Artwork", LayerSource::Shape, (33, 17), None);
        let ids = &mut build::Ids(&mut project.next_id);
        let contents = card.props.sub_mut("contents").unwrap();
        contents.children.push(build::shape_rect(ids, [9.0, 7.0], [0.0; 2], 0.0).into());
        contents.children.push(build::shape_fill(ids, [0.8, 0.2, 0.1, 1.0]).into());
        card.props.prop_mut("transform/position").unwrap().keys = (0..100)
            .map(|k| {
                let phase = k + i64::from(k >= 47) + i64::from(k >= 67);
                let x = if novel && k == 99 { 12.0 } else { 8.0 * (1 + phase % 3) as f64 };
                Keyframe::new(rate.tick_of(k), Value::Vec3([x, 8.0, 0.0]))
            })
            .collect();
        comp.layers.push(card);
        let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        for format in [OutputFormat::PngSequence, OutputFormat::QoiSequence] {
            let pattern = dir.path().join(format!("pose_[###].{}", format.extension()));
            let path = pattern.to_str().unwrap();
            let render = |budget, kept: Option<&DiskCache>| {
                let job = Job {
                    project: &project,
                    footage: &MediaPool::new(),
                    expr: None,
                    accel: None,
                    comp: id,
                    settings: &RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() },
                    output: &OutputModule::for_format(format),
                    path,
                    sink: None,
                    nested_switches: true,
                    options: JobOptions { strict_footage: true, cache_budget: Some(budget), kept, ..Default::default() },
                };
                let report = export(&job, &mut |_| true).unwrap();
                assert_eq!(report.frames, 100);
                assert_eq!(report.timing.reused_frames, 0);
                let files: Vec<_> = (0..100).map(|i| std::fs::read(sequence_path(path, i)).unwrap()).collect();
                assert_eq!(report.bytes, files.iter().map(|file| file.len() as u64).sum::<u64>());
                (files, report.timing.encoder)
            };
            let (reference, denied) = render(4096, None);
            assert!(!denied.contains("files reused within this sequence"));
            assert_ne!(reference[0], reference[1]);
            assert_eq!(reference[2] == reference[99], !novel);
            let cache = DiskCache::open(dir.path().join(format!("cache-{format:?}-{novel}")), 1 << 24).unwrap();
            for disk in [None, Some(cache.as_ref())] {
                let (actual, label) = render(1 << 20, disk);
                assert!(actual == reference, "{format:?} changed bytes across a pose boundary");
                assert_eq!(label.contains("97 files reused within this sequence"), !novel, "{label}");
            }
        }
    }
}

#[test]
fn queue_stills_replay_by_default_with_an_unused_movie_provider() {
    use std::sync::{Mutex, atomic::AtomicBool};

    use effectcraft_color::BlendMode;
    use effectcraft_export::{HardwareJob, HardwareRefusal, HardwareRequest, HardwareVideo, JobCaches};
    use effectcraft_project::{MatteKind, TrackMatte};
    use effectcraft_render::{Backend, LayerCache};

    if std::env::var_os("EFFECTCRAFT_QUEUE_STILLS_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "kept::queue_stills_replay_by_default_with_an_unused_movie_provider", "--nocapture"])
            .env("EFFECTCRAFT_QUEUE_STILLS_CHILD", "1")
            .env_remove("EFFECTCRAFT_TESSERA")
            .env_remove("EFFECTCRAFT_TESSERA_SEQUENCE_REPEATS")
            .env_remove("EFFECTCRAFT_PNG_CYCLE")
            .env_remove("EFFECTCRAFT_SEQUENCE_POSES")
            .env_remove("EFFECTCRAFT_SEQUENCE_MATTE_REUSE")
            .env("RAYON_NUM_THREADS", "2")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }

    struct MovieOnly;
    impl HardwareVideo for MovieOnly {
        fn open<'a>(&'a self, _: &HardwareRequest, _: Option<&'a AtomicBool>) -> Result<Box<dyn HardwareJob + 'a>, HardwareRefusal> {
            panic!("an independent image opened a movie session")
        }
    }

    let rate = FrameRate::FPS_25;
    let cases = [
        (Channels::Rgb, false, false, None),
        (Channels::Rgba, true, false, None),
        (Channels::Alpha, true, false, None),
        (Channels::Alpha, true, true, None),
        (Channels::Rgb, true, false, Some(MatteKind::Alpha)),
        (Channels::Alpha, true, false, Some(MatteKind::LumaInverted)),
        (Channels::Alpha, true, true, Some(MatteKind::LumaInverted)),
    ];
    for (channels, shuffled, novel, mask) in cases {
        let mut project = Project::default();
        let mut comp = Comp::new(33, 17, rate, rate.tick_of(40));
        let solid = Solid { color: [0.5, 0.2, 0.1], width: 8, height: 8, pixel_aspect: 1.0 };
        let item = project.add_item("Card", Label::Sandstone, None, ItemKind::Solid(solid));
        let mut layer = build::layer(&mut project, &comp, "Card", LayerSource::Solid { item }, (8, 8), None);
        layer.props.prop_mut("transform/position").unwrap().keys = (0..40)
            .map(|k| {
                let phase = k + i64::from(shuffled && k >= 17);
                let x = if novel && k == 39 { 12.0 } else { 8.0 * (1 + phase % 3) as f64 };
                Keyframe::new(rate.tick_of(k), Value::Vec3([x, 8.0, 0.0]))
            })
            .collect();
        if let Some(kind) = mask {
            // Only the hidden input moves. In the negative case its last
            // position is new even though the visible paint never changes.
            layer.switches.video = false;
            let ink = Solid { color: [1.0, 0.4, 0.2], width: 33, height: 17, pixel_aspect: 1.0 };
            let item = project.add_item("Ink", Label::Sandstone, None, ItemKind::Solid(ink));
            let mut paint = build::layer(&mut project, &comp, "Ink", LayerSource::Solid { item }, (33, 17), None);
            paint.track_matte = Some(TrackMatte { layer: layer.id, kind });
            paint.blend_mode = BlendMode::Screen;
            comp.layers.extend([layer, paint]);
        } else {
            comp.layers.push(layer);
        }
        let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let render = |budget| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("queue_[###].png");
            let layers = LayerCache::new(1 << 20);
            let renderer = Mutex::new(Some(Backend::Cpu));
            let job = Job {
                project: &project,
                footage: &MediaPool::new(),
                expr: None,
                accel: None,
                comp: id,
                settings: &RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() },
                output: &OutputModule { channels, ..OutputModule::for_format(OutputFormat::PngSequence) },
                path: path.to_str().unwrap(),
                sink: None,
                nested_switches: true,
                options: JobOptions {
                    strict_footage: true,
                    hardware: Some(&MovieOnly),
                    caches: Some(JobCaches { cpu: &layers, gpu: &layers }),
                    renderer: Some(&renderer),
                    cache_budget: Some(budget),
                    ..Default::default()
                },
            };
            let report = export(&job, &mut |_| true).unwrap();
            let files: Vec<_> = (0..40).map(|i| std::fs::read(sequence_path(job.path, i)).unwrap()).collect();
            (files, report.timing.encoder)
        };
        let (reference, denied) = render(1);
        assert!(!denied.contains("PNG cycle planned") && !denied.contains("files reused within this sequence"));
        assert_ne!(reference[0], reference[1]);
        assert_eq!(reference[39] == reference[1], shuffled && !novel);
        let (files, label) = render(1 << 20);
        assert!(files == reference, "{channels:?} output changed with replay");
        assert_eq!(label.contains("PNG cycle planned 37 frames, wrote 37"), !shuffled, "{label}");
        assert_eq!(label.contains("37 files reused within this sequence"), shuffled && !novel, "{label}");
    }
}

#[test]
fn queued_webm_only_starts_other_rates_on_a_complete_live_history() {
    use effectcraft_export::export_av1_ladder;
    use effectcraft_export::render_queue::{Resize, ResizeQuality};
    use effectcraft_render::passes::block_on;

    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let (source, comp) = project(dir);
    let changed = edited(&source, comp);
    let cache = DiskCache::open(dir.join("queued-ladder"), 1 << 28).unwrap();
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let master = OutputModule {
        webm_codec: WebmVideoCodec::Av1,
        keyframe_interval: KEYINT,
        audio: AudioOutput::Off,
        bitrate_kbps: 500,
        ..OutputModule::for_format(OutputFormat::WebM)
    };
    let scaled = OutputModule {
        bitrate_kbps: 90,
        resize: Resize { enabled: true, width: 33, height: 25, lock_aspect: false, quality: ResizeQuality::High },
        ..master.clone()
    };
    for (name, project, warm) in [("cold", &source, false), ("warm", &source, true), ("edit", &changed, false)] {
        let paths = ["master", "copy", "scaled", "later"].map(|s| dir.join(format!("{name}-{s}.webm")));
        let renderer = std::sync::Mutex::new(None);
        let job = Job {
            project,
            footage: &MediaPool::new(),
            expr: None,
            accel: None,
            comp,
            settings: &settings,
            output: &master,
            path: paths[0].to_str().unwrap(),
            sink: None,
            nested_switches: true,
            options: JobOptions { strict_footage: true, renderer: Some(&renderer), kept: Some(&cache), ..Default::default() },
        };
        let targets: Vec<_> = [&master, &scaled, &master].into_iter().zip(&paths[1..]).map(|(o, p)| (o, p.to_str().unwrap())).collect();
        let (report, stages) = block_on(export_av1_ladder(&job, &targets, &mut |_| true)).unwrap();
        cache.flush();
        assert_eq!(report.timing.reused_frames, if warm { FRAMES } else { 0 });
        assert_eq!(stages.len(), if warm { 1 } else { targets.len() });
        assert!(paths[1..].iter().all(|p| !p.exists()));
        for stage in stages {
            stage.publish(None).unwrap();
        }
        let expected = run_with_policy(dir, (project, comp), &master, None, Policy::Continuous).0;
        for path in &paths[..2] {
            assert!(std::fs::read(path).unwrap() == expected[0]);
        }
        if warm {
            assert!(!paths[2].exists() && !paths[3].exists());
        } else {
            assert!(std::fs::read(&paths[3]).unwrap() == expected[0]);
            let solo = run_with_policy(dir, (project, comp), &scaled, None, Policy::Continuous).0;
            assert!(std::fs::read(&paths[2]).unwrap() == solo[0]);
        }
    }
}
