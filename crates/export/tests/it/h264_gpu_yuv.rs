//! Movie exports with an accelerator that converts frames to 4:2:0 itself
//! (`Accelerator::comp_frame_yuv420`): the file is the same as the CPU conversion's, and frames
//! the accelerator can't take (another size than the codec's, crop) fall back to the RGBA path.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::support::out_dir;
use effectcraft_color::Label;
use effectcraft_export::render_queue::{Channels, CodecProfile, ColorDepth, OutputFormat, OutputModule, RenderSettings, TimeSpan, WebmVideoCodec};
use effectcraft_export::{Job, export};
use effectcraft_project::{Comp, ItemId, ItemKind, LayerSource, Project, Solid, build};
use effectcraft_raster::Image;
use effectcraft_raster::yuv::{Codes420, Yuv420};
use effectcraft_render::{Accelerator, NoFootage, Pending420, Renderer};
use effectcraft_time::{FrameRate, Tick};

/// Renders on the CPU; converts to 4:2:0 with the export's own function when `yuv` is set.
/// `deferred`: claims deferred readbacks (a browser worker's GPU), whose frames render in passes.
/// `stop_after`: the device stops for good after that many planes (`available` turns false).
struct Fake {
    yuv: bool,
    yuv_frames: AtomicUsize,
    deferred: bool,
    stop_after: usize,
    /// Frames asking for planes right now, and the most at once after the stop.
    asking: AtomicUsize,
    most_after_stop: AtomicUsize,
    /// `Accelerator::frame_end` calls: one per rendered comp frame, planes or not.
    frame_ends: AtomicUsize,
    /// Planes started and not waited for, the most at once, and the way they were last asked for.
    pending: AtomicUsize,
    most_pending: AtomicUsize,
    asked: std::sync::Mutex<Option<Yuv420>>,
}

impl Fake {
    fn new(yuv: bool, deferred: bool, stop_after: usize) -> Self {
        Fake {
            yuv,
            yuv_frames: AtomicUsize::new(0),
            deferred,
            stop_after,
            asking: AtomicUsize::new(0),
            most_after_stop: AtomicUsize::new(0),
            frame_ends: AtomicUsize::new(0),
            pending: AtomicUsize::new(0),
            most_pending: AtomicUsize::new(0),
            asked: Default::default(),
        }
    }
}

impl Accelerator for Fake {
    fn name(&self) -> String {
        "fake".into()
    }
    fn comp_frame(&self, r: &Renderer, comp: ItemId, t: Tick) -> Option<Image> {
        Some(r.comp_frame_cpu(comp, t))
    }
    fn comp_frame_yuv420(&self, r: &Renderer, comp: ItemId, t: Tick, bg: [f32; 3], to: Yuv420) -> Option<Pending420<'_>> {
        if !self.yuv {
            return None;
        }
        if self.yuv_frames.fetch_add(1, Ordering::SeqCst) >= self.stop_after {
            self.yuv_frames.fetch_sub(1, Ordering::SeqCst);
            // Stopped: every frame still asks first, so asks that overlap are frames rendering at once.
            let now = self.asking.fetch_add(1, Ordering::SeqCst) + 1;
            self.most_after_stop.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(30));
            self.asking.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        *self.asked.lock().unwrap() = Some(to);
        let planes = to.over(&r.comp_frame_cpu(comp, t), bg);
        let now = self.pending.fetch_add(1, Ordering::SeqCst) + 1;
        self.most_pending.fetch_max(now, Ordering::SeqCst);
        Some(Pending420::new(move || {
            self.pending.fetch_sub(1, Ordering::SeqCst);
            Some(planes)
        }))
    }
    fn frame_end(&self) {
        self.frame_ends.fetch_add(1, Ordering::SeqCst);
    }
    fn available(&self) -> bool {
        self.yuv_frames.load(Ordering::SeqCst) < self.stop_after
    }
    fn miss_gate(&self) -> Option<std::sync::Arc<std::sync::atomic::AtomicBool>> {
        self.deferred.then(Default::default)
    }
    fn supports_effect(&self, _id: &str) -> bool {
        false
    }
    fn effects(&self, _chain: &[effectcraft_render::FxStep], _buf: &effectcraft_effects::Buf, _levels: Option<f32>) -> Option<effectcraft_effects::Buf> {
        None
    }
}

fn project() -> (Project, ItemId) {
    let mut p = Project::default();
    p.settings.gpu_acceleration = true;
    let mut comp = Comp::new(64, 48, FrameRate::new(10, 1), Tick::from_seconds_f64(0.6));
    comp.background = [0.1, 0.1, 0.4];
    let sid = p.add_item("Red", Label::Red, None, ItemKind::Solid(Solid { color: [1.0, 0.2, 0.0], width: 30, height: 20, pixel_aspect: 1.0 }));
    let mut l = build::layer(&mut p, &comp, "Red", LayerSource::Solid { item: sid }, (30, 20), None);
    l.in_point = comp.frame_rate.tick_of(2);
    comp.layers.push(l);
    let cid = p.add_item("Comp 1", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    (p, cid)
}

fn run(p: &Project, cid: ItemId, accel: Option<&dyn Accelerator>, s: &RenderSettings, path: &Path) -> Vec<u8> {
    run_as(p, cid, accel, s, &OutputModule::for_format(OutputFormat::H264), path)
}

fn run_as(p: &Project, cid: ItemId, accel: Option<&dyn Accelerator>, s: &RenderSettings, om: &OutputModule, path: &Path) -> Vec<u8> {
    let om = OutputModule { bitrate_kbps: 4000, ..om.clone() };
    let path = path.to_string_lossy().to_string();
    // These tests are about the accelerator's own path: no measuring against the CPU (#3335).
    let gpu = std::sync::Mutex::new(Some(effectcraft_render::Backend::Gpu));
    let job = Job {
        project: p,
        footage: &NoFootage,
        expr: None,
        accel,
        comp: cid,
        settings: s,
        output: &om,
        path: &path,
        sink: None,
        options: effectcraft_export::JobOptions { renderer: Some(&gpu), ..Default::default() },
        nested_switches: true,
    };
    export(&job, &mut |_| true).expect("export");
    std::fs::read(&path).expect("read")
}

#[test]
fn accelerator_planes_encode_like_the_cpu_conversion() {
    let d = out_dir("h264-gpu-yuv");
    let (mut p, cid) = project();
    // Across more than one 16-frame batch so the second batch renders beside the encoder.
    p.comp_mut(cid).unwrap().duration = Tick::from_seconds_f64(2.0);
    let s = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let yuv = Fake::new(true, false, usize::MAX);
    let rgba = Fake::new(false, false, usize::MAX);
    let yuv_mp4 = d.join("yuv.mp4");
    let a = run(&p, cid, Some(&yuv), &s, &yuv_mp4);
    let b = run(&p, cid, Some(&rgba), &s, &d.join("rgba.mp4"));
    let c = run(&p, cid, None, &s, &d.join("cpu.mp4"));
    assert_eq!(yuv.yuv_frames.load(Ordering::SeqCst), 20, "every frame came from the accelerator");
    assert_eq!(yuv.frame_ends.load(Ordering::SeqCst), 20, "every planes frame ends once");
    assert_eq!(rgba.frame_ends.load(Ordering::SeqCst), 20, "every RGBA frame ends once");
    assert!(a == b && b == c, "the three files differ");
    let f = effectcraft_media::probe(&yuv_mp4).expect("probe yuv.mp4");
    assert_eq!((f.width, f.height), (64, 48));
    assert_eq!(f.frame_rate.frame_at(f.duration - Tick(1)) + 1, 20);
    let pool = effectcraft_media::MediaPool::new();
    for k in 0..20 {
        let img = pool.frame_at(&f, f.frame_rate.tick_of(k)).expect("decode frame");
        assert_eq!((img.width, img.height), (64, 48));
    }
}

#[test]
fn frames_the_accelerator_cannot_take_fall_back_to_rgba() {
    let d = out_dir("h264-gpu-yuv-fallback");
    let (p, cid) = project();
    let base = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    // Renders at 62×47, encodes at 62×46 (the codec size): planes of the render would not fit.
    let odd = RenderSettings { resolution: 31.0 / 32.0, ..base.clone() };
    let yuv = Fake::new(true, false, usize::MAX);
    let a = run(&p, cid, Some(&yuv), &odd, &d.join("yuv.mp4"));
    let c = run(&p, cid, None, &odd, &d.join("cpu.mp4"));
    assert_eq!(yuv.yuv_frames.load(Ordering::SeqCst), 0);
    assert_eq!(yuv.frame_ends.load(Ordering::SeqCst), 6, "every fallback frame ends once");
    assert!(a == c);
}

/// Above 8 bpc the colour is dithered on its way to 8 bits, so an H.264 export doesn't band
/// (#2022): the accelerator is asked to dither too, and the file is the CPU's.
#[test]
fn planes_above_8_bpc_are_dithered() {
    let d = out_dir("h264-gpu-yuv-16bpc");
    let (p, cid) = project();
    let s = RenderSettings { time_span: TimeSpan::LengthOfComp, color_depth: ColorDepth::Bpc16, ..Default::default() };
    let yuv = Fake::new(true, false, usize::MAX);
    let a = run(&p, cid, Some(&yuv), &s, &d.join("yuv.mp4"));
    let c = run(&p, cid, None, &s, &d.join("cpu.mp4"));
    assert_eq!(*yuv.asked.lock().unwrap(), Some(Yuv420 { codes: Codes420::Eight, dither: true }));
    assert!(a == c);
}

/// Every encoder of 4:2:0 frames gets the accelerator's planes in its own codes, one frame
/// started while another is waited for, and writes the file it writes from CPU frames. An alpha
/// track needs the RGBA frames. WebM frames may have odd sides.
#[test]
fn every_420_encoder_takes_the_accelerators_planes() {
    let d = out_dir("gpu-yuv-formats");
    let (mut p, cid) = project();
    let s = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let of = |format, profile, webm_codec, channels| {
        let mut om = OutputModule { webm_codec, channels, ..OutputModule::for_format(format) };
        om.codec.profile = profile;
        om
    };
    use {CodecProfile as P, OutputFormat as F, WebmVideoCodec as W};
    // Enough threads for batches of more than two frames wherever the machine runs it, and the same
    // WebM clusters for both files.
    let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build().unwrap();
    for (name, om, codes) in [
        ("hevc8.mp4", of(F::Hevc, P::Main, W::Vp9, Channels::Rgb), Some(Codes420::Eight)),
        ("hevc10.mp4", of(F::Hevc, P::Main10, W::Vp9, Channels::Rgb), Some(Codes420::Ten)),
        ("av1-8.mp4", of(F::Av1, P::Main, W::Vp9, Channels::Rgb), Some(Codes420::Eight)),
        ("av1-10.mp4", of(F::Av1, P::Main10, W::Vp9, Channels::Rgb), Some(Codes420::Ten)),
        ("vp9.webm", of(F::WebM, P::Main, W::Vp9, Channels::Rgb), Some(Codes420::EightMean)),
        ("vp9-alpha.webm", of(F::WebM, P::Main, W::Vp9, Channels::Rgba), None),
        ("av1-10.webm", of(F::WebM, P::Main10, W::Av1, Channels::Rgb), Some(Codes420::Ten)),
    ] {
        let side = if om.format == F::WebM { 63 } else { 64 };
        p.comp_mut(cid).unwrap().width = side;
        let yuv = Fake::new(true, false, usize::MAX);
        let a = pool.install(|| run_as(&p, cid, Some(&yuv), &s, &om, &d.join(name)));
        let c = pool.install(|| run_as(&p, cid, None, &s, &om, &d.join(format!("cpu-{name}"))));
        assert!(a == c, "{name}: the files differ");
        assert_eq!(*yuv.asked.lock().unwrap(), codes.map(Yuv420::from), "{name}");
        assert_eq!(yuv.frame_ends.load(Ordering::SeqCst), 6, "{name}: every frame ends once");
        assert_eq!(yuv.most_pending.load(Ordering::SeqCst), if codes.is_some() { 2 } else { 0 }, "{name}");
    }
}

/// With deferred readbacks the export keeps rendering frames in passes (`Cx::frames`), never
/// through the blocking per-frame path the planes use.
#[test]
fn deferred_accelerators_keep_the_pass_based_path() {
    let d = out_dir("h264-gpu-yuv-deferred");
    let (p, cid) = project();
    let s = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let deferred = Fake::new(true, true, usize::MAX);
    let a = run(&p, cid, Some(&deferred), &s, &d.join("deferred.mp4"));
    let c = run(&p, cid, None, &s, &d.join("cpu.mp4"));
    assert_eq!(deferred.yuv_frames.load(Ordering::SeqCst), 0, "no planes asked for");
    assert!(a == c);
}

/// An accelerator that stops for good mid-export (`available` false): the frames left render
/// on the CPU side by side, not one at a time under the GPU's frames-in-flight cap (as
/// `Cx::frames` does), and the file is still the CPU's.
#[test]
fn frames_after_the_accelerator_stops_render_on_the_cpu() {
    let d = out_dir("h264-gpu-yuv-stops");
    let (p, cid) = project();
    let s = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let stops = Fake::new(true, false, 1);
    // Enough threads for frames to overlap wherever the machine runs it.
    let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build().unwrap();
    let a = pool.install(|| run(&p, cid, Some(&stops), &s, &d.join("stops.mp4")));
    let c = run(&p, cid, None, &s, &d.join("cpu.mp4"));
    assert_eq!(stops.yuv_frames.load(Ordering::SeqCst), 1, "planes only until the stop");
    assert!(stops.most_after_stop.load(Ordering::SeqCst) > 1, "frames after the stop rendered one at a time");
    assert!(a == c);
}

#[cfg(all(feature = "pipeline-planner", not(target_arch = "wasm32")))]
#[test]
fn streamed_mp4_matches_cpu_with_continuous_audio_across_a_short_tail() {
    use effectcraft_export::render_queue::AudioOutput;
    let d = out_dir("planned-gpu-audio");
    let (mut p, cid) = project();
    let comp = p.comp_mut(cid).unwrap();
    comp.frame_rate = FrameRate::new(30_000, 1001);
    comp.duration = comp.frame_rate.tick_of(11);
    comp.layers[0].in_point = comp.frame_rate.tick_of(5);
    comp.layers[0].out_point = comp.frame_rate.tick_of(9);
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let output = OutputModule { audio: AudioOutput::On, audio_sample_rate: 44_100, ..OutputModule::for_format(OutputFormat::H264) };
    let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build().unwrap();
    let accel = Fake::new(true, false, usize::MAX);
    let cpu = pool.install(|| run_as(&p, cid, None, &settings, &output, &d.join("cpu.mp4")));
    let packed = pool.install(|| run_as(&p, cid, Some(&accel), &settings, &output, &d.join("packed.mp4")));
    assert!(packed == cpu, "streaming changed MP4 samples or interleaving");
    assert_eq!(accel.pending.load(Ordering::SeqCst), 0);
}

/// The first batch settles the renderer, then one frame leads the encoder. Lose
/// the device while filling the ring, with another batch still to render.
#[test]
fn mp4_survives_device_loss_during_streaming_and_drains_the_short_tail() {
    let d = out_dir("gpu-yuv-stream-stop");
    let (mut p, cid) = project();
    let comp = p.comp_mut(cid).unwrap();
    comp.duration = comp.frame_rate.tick_of(15);
    comp.layers[0].in_point = comp.frame_rate.tick_of(6);
    comp.layers[0].out_point = comp.frame_rate.tick_of(11);
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build().unwrap();
    let cpu = pool.install(|| run(&p, cid, None, &settings, &d.join("cpu.mp4")));
    for stop in [7, usize::MAX] {
        let accel = Fake::new(true, false, stop);
        let file = pool.install(|| run(&p, cid, Some(&accel), &settings, &d.join(format!("{stop}.mp4"))));
        assert!(file == cpu, "frames shifted across the handoff at {stop}");
        assert_eq!(accel.frame_ends.load(Ordering::SeqCst), 15);
        assert_eq!(accel.pending.load(Ordering::SeqCst), 0);
        assert_eq!(accel.yuv_frames.load(Ordering::SeqCst), stop.min(15));
        if stop < 15 {
            assert!(accel.most_after_stop.load(Ordering::SeqCst) > 1);
        }
    }
}

#[test]
fn webm_cancellation_discards_one_batch_of_rendered_frames() {
    use effectcraft_export::ExportError;

    let (mut p, cid) = project();
    p.comp_mut(cid).unwrap().duration = Tick::from_seconds_f64(4.0);
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    for codec in [WebmVideoCodec::Vp9, WebmVideoCodec::Av1] {
        // One GOP longer than the comp: a single stream, which renders one batch ahead.
        let output = OutputModule { webm_codec: codec, keyframe_interval: 1000, ..OutputModule::for_format(OutputFormat::WebM) };
        let gpu = std::sync::Mutex::new(Some(effectcraft_render::Backend::Gpu));
        let accel = Fake::new(false, false, usize::MAX);
        let job = Job {
            project: &p,
            footage: &NoFootage,
            expr: None,
            accel: Some(&accel),
            comp: cid,
            settings: &settings,
            output: &output,
            path: "/out/cancel.webm",
            sink: Some(&|_, _| panic!("cancelled movie delivered")),
            options: effectcraft_export::JobOptions { renderer: Some(&gpu), ..Default::default() },
            nested_switches: true,
        };
        let mut done = 0;
        let result = export(&job, &mut |progress| {
            done = progress.done;
            done == 0
        });
        assert!(matches!(result, Err(ExportError::Cancelled)));
        assert!(done > 0);
        // Only the written batch counts as progress. Its successor has rendered, but no more.
        assert_eq!(accel.frame_ends.load(Ordering::SeqCst) as u64, 2 * done, "{codec:?}");
    }
}

/// Reuse the CPU-backed accelerator to exercise the actual GPU scheduling path
/// without relying on a device. A hole before the cut must not shift later files.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn image_sequence_capped_windows_preserve_files_across_resume_and_a_short_tail() {
    use effectcraft_export::render_queue::{ExrBitDepth, StillBitDepth, sequence_path};
    let (mut p, cid) = project();
    let comp = p.comp_mut(cid).unwrap();
    comp.width += 1;
    comp.height += 1;
    let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build().unwrap();
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, skip_existing: true, ..Default::default() };
    let run = |output: &OutputModule, cap| {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("test_[###].frame").to_string_lossy().into_owned();
        std::fs::write(sequence_path(&path, 1), b"existing").unwrap();
        let renderer = std::sync::Mutex::new(Some(effectcraft_render::Backend::Gpu));
        let accel = Fake::new(false, false, usize::MAX);
        let job = Job {
            project: &p,
            footage: &NoFootage,
            expr: None,
            accel: Some(&accel),
            comp: cid,
            settings: &settings,
            output,
            path: &path,
            sink: None,
            options: effectcraft_export::JobOptions { renderer: Some(&renderer), gpu_frames: Some(cap), ..Default::default() },
            nested_switches: true,
        };
        let mut progress = Vec::new();
        let report = pool
            .install(|| {
                export(&job, &mut |p| {
                    progress.push(p.done);
                    true
                })
            })
            .unwrap();
        let files: Vec<_> = (0..report.frames).map(|i| std::fs::read(sequence_path(&path, i as i64)).unwrap()).collect();
        assert_eq!(files[1], b"existing");
        assert_ne!(files[0], files[2]);
        assert_eq!(report.bytes, files.iter().enumerate().filter(|(i, _)| *i != 1).map(|(_, bytes)| bytes.len() as u64).sum::<u64>());
        if std::env::var_os("EFFECTCRAFT_SEQUENCE_PARALLEL").is_some_and(|v| v == "1")
            && std::env::var_os("EFFECTCRAFT_GPU_INFLIGHT").is_none()
            && std::env::var_os("EFFECTCRAFT_CPU_INFLIGHT").is_none()
            && progress.windows(2).any(|pair| pair[1] - pair[0] >= 3)
        {
            let deep_png = output.format == OutputFormat::PngSequence && output.still_bit_depth == StillBitDepth::Bpc16;
            if output.format == OutputFormat::TargaSequence {
                assert_eq!(report.timing.encoder.contains("overlapping Targa packing"), cap == 1);
                assert!(!report.timing.encoder.contains("overlapping compression"));
            } else {
                assert_eq!(report.timing.encoder.contains("overlapping compression"), cap == 1 && !deep_png);
            }
        }
        files
    };
    for format in [OutputFormat::PngSequence, OutputFormat::ExrSequence, OutputFormat::TargaSequence] {
        let mut output = OutputModule { channels: Channels::Rgba, ..OutputModule::for_format(format) };
        for _ in 0..2 {
            let reference = run(&output, 4);
            assert!(reference == run(&output, 1), "file identity changed for {format:?}");
            output.still_bit_depth = StillBitDepth::Bpc16;
            output.exr_bit_depth = ExrBitDepth::Half;
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn short_nested_av1_queue_keeps_the_chosen_renderer_and_direct_gpu_conversion() {
    use effectcraft_export::render_queue::{AudioOutput, Resize, ResizeQuality};
    use effectcraft_export::{JobOptions, export_av1_ladder};
    use effectcraft_render::Backend;
    use effectcraft_render::passes::block_on;

    let dir = tempfile::tempdir().unwrap();
    let (mut project, inner) = project();
    let mut outer = Comp::new(64, 48, FrameRate::new(10, 1), Tick::from_seconds_f64(0.6));
    let nested = build::layer(&mut project, &outer, "Nested", LayerSource::Comp { item: inner }, (64, 48), None);
    outer.layers.push(nested);
    let comp = project.add_item("Outer", Label::Sandstone, None, ItemKind::Comp(outer.into()));
    let master = OutputModule {
        audio: AudioOutput::Off,
        webm_codec: WebmVideoCodec::Av1,
        bitrate_kbps: 800,
        keyframe_interval: 3,
        ..OutputModule::for_format(OutputFormat::WebM)
    };
    let rate = OutputModule { bitrate_kbps: 110, ..master.clone() };
    let scaled = OutputModule { resize: Resize { enabled: true, width: 33, height: 25, lock_aspect: false, quality: ResizeQuality::High }, ..rate.clone() };
    let cases = [(Backend::Cpu, false, true), (Backend::Cpu, false, false), (Backend::Gpu, false, true), (Backend::Gpu, true, true)];
    for (backend, logged_deep, strict) in cases {
        let profile = if logged_deep { CodecProfile::Main10 } else { CodecProfile::Main };
        let [master, rate, scaled] = [master.clone(), rate.clone(), scaled.clone()].map(|mut output| {
            output.codec.profile = profile;
            output
        });
        let cache = logged_deep.then(|| effectcraft_render::disk_cache::DiskCache::open(dir.path().join("deep-cache"), 1 << 26).unwrap());
        let accel = Fake::new(true, false, usize::MAX);
        let renderer = std::sync::Mutex::new(Some(backend));
        let paths = ["leader", "rate", "scaled"].map(|s| dir.path().join(format!("{backend:?}-{profile:?}-{strict}-{s}.webm")));
        let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, color_depth: ColorDepth::Bpc16, ..Default::default() };
        let job = Job {
            project: &project,
            footage: &NoFootage,
            expr: None,
            accel: Some(&accel),
            comp,
            settings: &settings,
            output: &master,
            path: paths[0].to_str().unwrap(),
            sink: None,
            nested_switches: true,
            options: JobOptions { strict_footage: strict, renderer: Some(&renderer), kept: cache.as_deref(), ..Default::default() },
        };
        let targets = [(&rate, paths[1].to_str().unwrap()), (&scaled, paths[2].to_str().unwrap())];
        let (report, stages) = block_on(export_av1_ladder(&job, &targets, &mut |_| true)).unwrap();
        assert!(report.frames < 12);
        let direct = backend == Backend::Gpu && !logged_deep;
        assert_eq!(accel.yuv_frames.load(Ordering::SeqCst) > 0, direct);
        // A different size would replace the unscaled GPU planes with a
        // float readback. Keep the rate-only prefix in that case.
        // With retained deep Main10, ordinary exports already read back
        // floats for both sizes, so that extra rate can be staged too.
        assert_eq!(stages.len(), if direct { 1 } else { 2 });
        for stage in stages {
            stage.publish(None).unwrap();
        }
        assert_eq!(paths[2].exists(), !direct);
        for (path, output) in paths.iter().zip([&master, &rate, &scaled]).filter(|(p, _)| p.exists()) {
            let solo = path.with_extension("solo.webm");
            let reference = Job {
                output,
                path: solo.to_str().unwrap(),
                options: JobOptions { strict_footage: strict, renderer: Some(&renderer), ..Default::default() },
                ..job
            };
            export(&reference, &mut |_| true).unwrap();
            assert!(std::fs::read(path).unwrap() == std::fs::read(solo).unwrap());
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn allowing_missing_inputs_does_not_share_an_unread_nested_file() {
    use effectcraft_export::render_queue::AudioOutput;
    use effectcraft_export::{JobOptions, export_av1_ladder};
    use effectcraft_project::Footage;
    use effectcraft_render::passes::block_on;

    let dir = tempfile::tempdir().unwrap();
    let (mut project, inner) = project();
    let footage = project.add_item("External", Label::Red, None, ItemKind::Footage(Footage::default()));
    let mut outer = Comp::new(64, 48, FrameRate::new(10, 1), Tick::from_seconds_f64(0.6));
    let nested = build::layer(&mut project, &outer, "Nested", LayerSource::Comp { item: inner }, (64, 48), None);
    outer.layers.push(nested);
    let comp = project.add_item("Outer", Label::Sandstone, None, ItemKind::Comp(outer.into()));
    let master = OutputModule { audio: AudioOutput::Off, webm_codec: WebmVideoCodec::Av1, bitrate_kbps: 800, ..OutputModule::for_format(OutputFormat::WebM) };
    let rate = OutputModule { bitrate_kbps: 110, ..master.clone() };
    let stage_count = |project: &Project, label| {
        let path = dir.path().join(format!("{label}.webm"));
        let follower = dir.path().join("other.webm");
        let renderer = std::sync::Mutex::new(None);
        let job = Job {
            project,
            comp,
            output: &master,
            path: path.to_str().unwrap(),
            footage: &NoFootage,
            expr: None,
            accel: None,
            settings: &RenderSettings::default(),
            sink: None,
            nested_switches: true,
            options: JobOptions { strict_footage: false, renderer: Some(&renderer), ..Default::default() },
        };
        let targets = [(&rate, follower.to_str().unwrap())];
        let (_, stages) = block_on(export_av1_ladder(&job, &targets, &mut |_| true)).unwrap();
        stages.len()
    };
    // An unused project item is harmless. Even a hidden nested file layer
    // prevents proving the whole graph independent of footage.
    assert_eq!(stage_count(&project, "unrelated"), 1);
    let template = project.comp(inner).unwrap().clone();
    let mut layer = build::layer(&mut project, &template, "External", LayerSource::Footage { item: footage }, (64, 48), None);
    layer.switches.video = false;
    layer.switches.audio = false;
    project.comp_mut(inner).unwrap().layers.push(layer);
    assert_eq!(stage_count(&project, "reachable"), 0);
}
