//! Closed GOPs encoding in parallel, seen from outside: the order footage frames are asked
//! for in, and when progress is reported.

use std::sync::{Arc, Mutex};

use effectcraft_color::Label;
use effectcraft_export::render_queue::{AudioOutput, OutputFormat, OutputModule, ProxyUse, RateControlMode, RenderSettings, WebmVideoCodec};
use effectcraft_export::{ExportError, Job, Progress, export};
use effectcraft_project::{Comp, Footage, FootageKind, ItemId, ItemKind, LayerSource, Project, Proxy, build};
use effectcraft_raster::Image;
use effectcraft_render::FootageSource;
use effectcraft_time::{FrameRate, Tick};

use crate::support::{H, W};

const FRAMES: u64 = 32;
const KEYINT: u32 = 8;
/// Threads of the export, and so its frames per batch and its parallel lanes.
const THREADS: u64 = 4;

fn rate() -> FrameRate {
    FrameRate::new(10, 1)
}

/// Records the frame of every footage request.
#[derive(Default)]
struct Asked(Mutex<Vec<u64>>);

impl FootageSource for Asked {
    fn frame(&self, _item: ItemId, _footage: &Footage, t: Tick) -> Option<Arc<Image>> {
        self.0.lock().unwrap().push((t.0 / rate().frame_duration().0) as u64);
        Some(Arc::new(Image::new(W, H)))
    }
}

/// Where the comp's footage is.
#[derive(Clone, Copy, Debug)]
enum Shape {
    Layer,
    Precomp,
    /// An image sequence that shows a movie as its proxy.
    MovieProxy,
}

fn project(kind: FootageKind, shape: Shape) -> (Project, ItemId) {
    let mut p = Project::default();
    let comp = || Comp::new(W, H, rate(), Tick::from_seconds_f64(3.2));
    let footage =
        Footage { path: "clip".into(), kind, width: W, height: H, frame_rate: rate(), duration: comp().duration, has_video: true, ..Default::default() };
    let movie = Footage { kind: FootageKind::Video, ..footage.clone() };
    let item = p.add_item("clip", Label::Red, None, ItemKind::Footage(footage));
    if let Shape::MovieProxy = shape {
        p.item_mut(item).unwrap().proxy = Some(Box::new(Proxy { footage: movie, enabled: true }));
    }
    let mut inner = comp();
    let layer = build::layer(&mut p, &inner, "clip", LayerSource::Footage { item }, (W, H), None);
    inner.layers.push(layer);
    let mut id = p.add_item("Comp 1", Label::Sandstone, None, ItemKind::Comp(inner.into()));
    if let Shape::Precomp = shape {
        let mut outer = comp();
        let layer = build::layer(&mut p, &outer, "Comp 1", LayerSource::Comp { item: id }, (W, H), None);
        outer.layers.push(layer);
        id = p.add_item("Comp 2", Label::Sandstone, None, ItemKind::Comp(outer.into()));
    }
    (p, id)
}

fn module(format: OutputFormat, codec: WebmVideoCodec) -> OutputModule {
    let mut om = OutputModule::for_format(format);
    om.webm_codec = codec;
    om.codec.rate_control = RateControlMode::Quality;
    om.keyframe_interval = KEYINT;
    om.audio = AudioOutput::Off;
    om
}

fn run((p, comp): &(Project, ItemId), om: &OutputModule, asked: &Asked, mut progress: impl FnMut(&Progress) -> bool + Send) -> Result<(), ExportError> {
    let pool = rayon::ThreadPoolBuilder::new().num_threads(THREADS as usize).build().unwrap();
    pool.install(|| {
        let sink = |_: &str, _: Vec<u8>| {};
        let job = Job {
            project: p,
            footage: asked,
            expr: None,
            accel: None,
            comp: *comp,
            // The default shows no proxies.
            settings: &RenderSettings { proxy_use: ProxyUse::CurrentSettings, ..Default::default() },
            output: om,
            path: "/out/movie",
            sink: Some(&sink),
            nested_switches: true,
            options: Default::default(),
        };
        export(&job, &mut progress).map(|_| ())
    })
}

#[test]
fn movie_footage_is_asked_for_in_time_order() {
    for shape in [Shape::Layer, Shape::Precomp, Shape::MovieProxy] {
        // A movie behind a proxy is one too; an image sequence is only the proxy's item.
        let kind = if let Shape::MovieProxy = shape { FootageKind::Sequence } else { FootageKind::Video };
        let asked = Asked::default();
        run(&project(kind, shape), &module(OutputFormat::WebM, WebmVideoCodec::Vp9), &asked, |_| true).unwrap();
        let asked = asked.0.into_inner().unwrap();
        // Frames of one batch render side by side, so only they may arrive out of order.
        let mut newest = 0;
        for &k in &asked {
            assert!(k + THREADS > newest && k <= newest + THREADS, "{shape:?}: jumped from {newest} to {k} in {asked:?}");
            newest = newest.max(k);
        }
        assert_eq!(newest, FRAMES - 1, "{shape:?}");
    }
}

#[test]
fn parallel_gops_report_every_pass_and_stop_on_cancel() {
    let footage = project(FootageKind::Sequence, Shape::Layer);
    for (format, codec) in [(OutputFormat::Hevc, WebmVideoCodec::Vp9), (OutputFormat::WebM, WebmVideoCodec::Av1), (OutputFormat::WebM, WebmVideoCodec::Vp9)] {
        let om = module(format, codec);
        let (asked, mut done) = (Asked::default(), 0);
        run(&footage, &om, &asked, |p| {
            // Every frame rendered so far is encoded, and counted.
            assert_eq!(p.done, asked.0.lock().unwrap().len() as u64, "{format:?} {codec:?}");
            done = p.done;
            true
        })
        .unwrap();
        assert_eq!(done, FRAMES, "{format:?} {codec:?}");
        // Independent images still encode a GOP apart.
        assert!(asked.0.into_inner().unwrap().windows(2).any(|w| w[0].abs_diff(w[1]) >= u64::from(KEYINT)), "{format:?} {codec:?}");

        let asked = Asked::default();
        let stopped = run(&footage, &om, &asked, |p| p.done == 0);
        assert!(matches!(stopped, Err(ExportError::Cancelled)), "{format:?} {codec:?}: {stopped:?}");
        assert_eq!(asked.0.into_inner().unwrap().len() as u64, THREADS, "one pass, {format:?} {codec:?}");
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_refused_opus_track_keeps_the_first_webm_and_one_pass_over_movie_footage() {
    use effectcraft_export::{JobOptions, export_av1_fanout};
    use effectcraft_render::passes::block_on;

    let dir = tempfile::tempdir().unwrap();
    let (p, comp) = project(FootageKind::Video, Shape::Layer);
    let output = module(OutputFormat::Av1, WebmVideoCodec::Av1);
    let good = module(OutputFormat::WebM, WebmVideoCodec::Av1);
    let bad = OutputModule { audio: AudioOutput::On, audio_channels: 3, ..good.clone() };
    let [master, first, invalid, later] = ["master.mp4", "first.webm", "invalid.webm", "later.webm"].map(|file| dir.path().join(file));
    let asked = Asked::default();
    let job = Job {
        project: &p,
        footage: &asked,
        expr: None,
        accel: None,
        comp,
        settings: &RenderSettings::default(),
        output: &output,
        path: master.to_str().unwrap(),
        sink: None,
        nested_switches: true,
        options: JobOptions { strict_footage: true, ..Default::default() },
    };
    let targets = [(&good, first.to_str().unwrap()), (&bad, invalid.to_str().unwrap()), (&good, later.to_str().unwrap())];
    let (report, stages) = block_on(export_av1_fanout(&job, &targets, &mut |_| true)).unwrap();
    assert_eq!(stages.len(), 1);
    for stage in stages {
        stage.publish(None).unwrap();
    }
    assert!(master.exists() && first.exists() && !invalid.exists() && !later.exists());
    let mut reads = asked.0.into_inner().unwrap();
    reads.sort_unstable();
    assert_eq!(reads, (0..report.frames).collect::<Vec<_>>());
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct Moving(Mutex<Vec<u64>>);

#[cfg(not(target_arch = "wasm32"))]
impl FootageSource for Moving {
    fn frame(&self, _: ItemId, _: &Footage, t: Tick) -> Option<Arc<Image>> {
        let k = (t.0 / rate().frame_duration().0) as u64;
        self.0.lock().unwrap().push(k);
        let mut image = Image::new(W, H);
        let mut seed = k as u32 + 1;
        for p in &mut image.data {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let [r, g, b, _] = seed.to_be_bytes();
            *p = [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0];
        }
        Some(Arc::new(image))
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn quality_webm_copies_keep_parallel_gops_and_stop_at_the_first_different_quantizer() {
    use effectcraft_export::{JobOptions, export_av1_ladder};
    use effectcraft_render::passes::block_on;
    use std::fs;

    let (project, comp) = project(FootageKind::Sequence, Shape::Layer);
    let output = module(OutputFormat::WebM, WebmVideoCodec::Av1);
    let mut other = output.clone();
    other.codec.quality = 25;
    for threads in [1, THREADS as usize] {
        let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap();
        pool.install(|| {
            let dir = tempfile::tempdir().unwrap();
            let master = dir.path().join("master.webm");
            let paths: Vec<_> = (0..13).map(|i| dir.path().join(format!("copy-{i}.webm"))).collect();
            let targets: Vec<_> = paths.iter().enumerate().map(|(i, p)| (if i == 11 { &other } else { &output }, p.to_str().unwrap())).collect();
            let source = Moving::default();
            let job = Job {
                project: &project,
                footage: &source,
                expr: None,
                accel: None,
                comp,
                settings: &RenderSettings::default(),
                output: &output,
                path: master.to_str().unwrap(),
                sink: None,
                nested_switches: true,
                options: JobOptions { strict_footage: true, ..Default::default() },
            };
            let (_, stages) = block_on(export_av1_ladder(&job, &targets, &mut |_| true)).unwrap();
            let mut reads = source.0.into_inner().unwrap();
            if threads > 1 {
                assert!(reads.windows(2).any(|w| w[0].abs_diff(w[1]) >= u64::from(KEYINT)), "serialized GOPs: {reads:?}");
            }
            reads.sort_unstable();
            assert_eq!(reads, (0..FRAMES).collect::<Vec<_>>());
            assert_eq!(stages.len(), 11);
            assert!(paths.iter().all(|p| !p.exists()));
            let bytes = fs::read(master).unwrap();
            for (stage, path) in stages.into_iter().zip(&paths) {
                stage.publish(None).unwrap();
                assert!(fs::read(path).unwrap() == bytes);
            }
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 12);
        });
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn av1_ladder_reads_each_moving_picture_once_and_preserves_independent_bitrate_debt() {
    use effectcraft_export::{JobOptions, export_av1_ladder};
    use effectcraft_render::passes::block_on;
    use std::fs;

    let dir = tempfile::tempdir().unwrap();
    let (project, comp) = project(FootageKind::Video, Shape::Layer);
    let movie = Moving::default();
    let mut high = module(OutputFormat::WebM, WebmVideoCodec::Av1);
    high.codec.rate_control = RateControlMode::Bitrate;
    let low = OutputModule { bitrate_kbps: 50, ..high.clone() };
    let [master, follower, reference] = ["high", "low", "solo"].map(|name| dir.path().join(format!("{name}.webm")));
    let job = Job {
        project: &project,
        footage: &movie,
        expr: None,
        accel: None,
        comp,
        settings: &RenderSettings::default(),
        output: &high,
        path: master.to_str().unwrap(),
        sink: None,
        nested_switches: true,
        options: JobOptions { strict_footage: true, ..Default::default() },
    };
    let targets = [(&low, follower.to_str().unwrap())];
    let workers = rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap();
    workers.install(|| {
        let (report, mut stages) = block_on(export_av1_ladder(&job, &targets, &mut |_| true)).unwrap();
        assert_eq!(*movie.0.lock().unwrap(), (0..report.frames).collect::<Vec<_>>());
        stages.pop().unwrap().publish(None).unwrap();
        let reference_job = Job { output: &low, path: reference.to_str().unwrap(), ..job };
        export(&reference_job, &mut |_| true).unwrap();
    });
    let delivered = fs::read(follower).unwrap();
    assert!(delivered != fs::read(master).unwrap(), "a copied high-rate stream is not a low-rate encode");
    assert!(delivered == fs::read(reference).unwrap());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn twelve_scaled_av1_rates_read_one_movie_and_match_continuous_encodes_across_a_keyframe() {
    use std::fs;

    use effectcraft_export::render_queue::{Resize, ResizeQuality, TimeSpan};
    use effectcraft_export::{JobOptions, export_av1_ladder};
    use effectcraft_render::passes::block_on;

    let dir = tempfile::tempdir().unwrap();
    let (project, comp) = project(FootageKind::Video, Shape::Layer);
    let movie = Moving::default();
    let mut master = module(OutputFormat::WebM, WebmVideoCodec::Av1);
    master.codec.rate_control = RateControlMode::Bitrate;
    // A smaller first output must not become the source for larger rungs.
    master.resize = Resize { enabled: true, width: 39, height: 31, lock_aspect: false, quality: ResizeQuality::Low };
    let resize = Resize { enabled: true, width: 47, height: 35, lock_aspect: false, quality: ResizeQuality::High };
    let outputs: Vec<_> = (0..12).map(|i| OutputModule { bitrate_kbps: 50 + 50 * i, resize, ..master.clone() }).collect();
    let paths: Vec<_> = outputs.iter().map(|o| dir.path().join(format!("{}.webm", o.bitrate_kbps))).collect();
    let targets: Vec<_> = outputs.iter().zip(&paths).map(|(o, p)| (o, p.to_str().unwrap())).collect();
    let path = dir.path().join("master.webm");
    let settings = RenderSettings { time_span: TimeSpan::Custom { start: rate().tick_of(0), end: rate().tick_of(13) }, ..Default::default() };
    let job = |output, path| Job {
        project: &project,
        footage: &movie,
        expr: None,
        accel: None,
        comp,
        settings: &settings,
        output,
        path,
        sink: None,
        nested_switches: true,
        options: JobOptions { strict_footage: true, ..Default::default() },
    };
    let solo = path.with_extension("solo.webm");
    let references: Vec<_> = paths.iter().map(|p| p.with_extension("solo.webm")).collect();
    let workers = rayon::ThreadPoolBuilder::new().num_threads(4).build().unwrap();
    workers.install(|| {
        let leader = job(&master, path.to_str().unwrap());
        let (report, stages) = block_on(export_av1_ladder(&leader, &targets, &mut |_| true)).unwrap();
        assert_eq!(stages.len(), outputs.len());
        assert!(report.frames > u64::from(KEYINT));
        assert_eq!(*movie.0.lock().unwrap(), (0..report.frames).collect::<Vec<_>>());
        assert!(report.timing.encoder.ends_with(&format!(", {} scaled pictures packed", report.frames)), "{}", report.timing.encoder);
        export(&job(&master, solo.to_str().unwrap()), &mut |_| true).unwrap();
        assert!(fs::read(&path).unwrap() == fs::read(&solo).unwrap());
        for ((stage, &(output, path)), reference) in stages.into_iter().zip(&targets).zip(&references) {
            let delivered = stage.publish(None).unwrap();
            assert_eq!(delivered.path, path);
            export(&job(output, reference.to_str().unwrap()), &mut |_| true).unwrap();
            assert!(fs::read(path).unwrap() == fs::read(reference).unwrap(), "wrong rate history for {path}");
        }
    });
    assert!(fs::read(paths.first().unwrap()).unwrap() != fs::read(paths.last().unwrap()).unwrap());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn enlarged_ladder_reconstructs_once_per_geometry_and_advances_each_rate_across_a_keyframe() {
    use std::fs;

    use effectcraft_export::render_queue::{CodecProfile, ColorDepth, Resize, ResizeQuality, TimeSpan};
    use effectcraft_export::{JobOptions, export_av1_superres_ladder};
    use effectcraft_render::passes::block_on;

    let dir = tempfile::tempdir().unwrap();
    let (project, comp) = project(FootageKind::Video, Shape::Layer);
    let movie = Moving::default();
    let mut high = module(OutputFormat::WebM, WebmVideoCodec::Av1);
    high.codec.rate_control = RateControlMode::Bitrate;
    high.codec.profile = CodecProfile::Main10;
    high.crop.enabled = true;
    high.crop.right = 1;
    high.crop.bottom = 1;
    high.resize = Resize { enabled: true, width: 95, height: 71, lock_aspect: false, quality: ResizeQuality::High };
    let wide = Resize { width: 125, height: H - 1, ..high.resize };
    let low = Resize { quality: ResizeQuality::Low, ..high.resize };
    let small = Resize { width: 35, height: 27, ..high.resize };
    let refused = Resize { width: 2 * (W - 1) + 1, ..wide };
    let modules = [(50, wide), (75, low), (100, high.resize), (150, small), (600, wide), (800, refused), (900, wide)]
        .map(|(bitrate_kbps, resize)| OutputModule { bitrate_kbps, resize, ..high.clone() });
    let paths = modules.each_ref().map(|m| dir.path().join(format!("{}.webm", m.bitrate_kbps)));
    let targets: Vec<_> = modules.iter().zip(&paths).map(|(m, p)| (m, p.to_str().unwrap())).collect();
    let settings = RenderSettings {
        color_depth: ColorDepth::Bpc16,
        time_span: TimeSpan::Custom { start: Tick::ZERO, end: rate().tick_of(i64::from(KEYINT) + 3) },
        ..Default::default()
    };
    let leader_path = dir.path().join("leader.webm");
    let make = |output, path| Job {
        project: &project,
        footage: &movie,
        expr: None,
        accel: None,
        comp,
        settings: &settings,
        output,
        path,
        sink: None,
        nested_switches: true,
        options: JobOptions { strict_footage: true, ..Default::default() },
    };
    let references = paths.each_ref().map(|p| p.with_extension("solo.webm"));
    let solo_leader = leader_path.with_extension("solo.webm");
    let workers = rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap();
    workers.install(|| {
        let leader = make(&high, leader_path.to_str().unwrap());
        let cancelled = block_on(export_av1_superres_ladder(&leader, &targets, &mut |p| p.done < p.total));
        assert!(matches!(cancelled, Err(ExportError::Cancelled)));
        assert!(fs::read_dir(dir.path()).unwrap().next().is_none());
        movie.0.lock().unwrap().clear();
        let (report, stages) = block_on(export_av1_superres_ladder(&leader, &targets, &mut |_| true)).unwrap();
        assert_eq!(stages.len(), 5);
        assert!(paths.iter().all(|p| !p.exists()));
        assert_eq!(*movie.0.lock().unwrap(), (0..report.frames).collect::<Vec<_>>());
        assert!(report.timing.encoder.contains(&format!(", {} pre-encode back-projections,", 2 * report.frames)));
        let solo = make(&high, solo_leader.to_str().unwrap());
        block_on(export_av1_superres_ladder(&solo, &[], &mut |_| true)).unwrap();
        assert!(fs::read(&leader_path).unwrap() == fs::read(&solo_leader).unwrap());
        for ((stage, &(module, path)), reference) in stages.into_iter().zip(&targets).zip(&references) {
            let delivered = stage.publish_for(&make(module, path)).unwrap();
            assert_eq!((delivered.width, delivered.height), (module.resize.width, module.resize.height));
            let solo = make(module, reference.to_str().unwrap());
            block_on(export_av1_superres_ladder(&solo, &[], &mut |_| true)).unwrap();
            assert!(fs::read(path).unwrap() == fs::read(reference).unwrap(), "rate history changed at {path}");
        }
    });
    assert!(fs::read(&paths[0]).unwrap() != fs::read(&paths[4]).unwrap());
    assert!(!paths[5].exists() && !paths[6].exists());
}
