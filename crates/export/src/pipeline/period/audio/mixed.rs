//! A captured AVC source shares no audio with the destination edit.
use craft_audio::pcm_export::{SampleFormat, write_wav};
use craft_media::isobmff::open;
use effectcraft_media::MediaPool;
use effectcraft_project::render_queue::{AudioOutput, H264Preset, OutputFormat, OutputModule, RenderSettings, TimeSpan};
use effectcraft_project::{Comp, ItemKind, LayerSource, Project, build};
use effectcraft_render::passes::block_on;
use effectcraft_time::{FrameRate, Tick};

use super::{assert_sweep, job, read_audio_track, scene, wave};
use crate::AvcIntermediate;

#[test]
fn mixed_avc_trims_copy_only_whole_groups_over_one_live_aac_edit() {
    let dir = tempfile::tempdir().unwrap();
    for (rate, sr, start, copied) in [(FrameRate::FPS_23_976, 44_100, 1, 3..9), (FrameRate::FPS_29_97, 48_000, 2, 7..12)] {
        let (mut project, id, _) = scene();
        let source = project.comp_mut(id).unwrap();
        source.layers.truncate(1);
        source.frame_rate = rate;
        source.duration = rate.tick_of(12);
        source.work_area = (Tick::ZERO, source.duration);
        source.layers[0].in_point = rate.tick_of(5);
        source.layers[0].out_point = source.duration;
        let settings = RenderSettings::default();
        let video =
            OutputModule { keyframe_interval: 8, h264_preset: H264Preset::Balanced, audio: AudioOutput::Off, ..OutputModule::for_format(OutputFormat::H264) };
        let capture = job(&project, id, &settings, &video, "source.mp4");
        let cuts = [3, 7, 9].map(|k| rate.tick_of(k));
        let clip = block_on(AvcIntermediate::render(capture, &cuts, 1 << 20, &mut |_| true)).unwrap();

        let pool = MediaPool::new();
        let mut edit = Project::default();
        let mut comp = Comp::new(64, 48, rate, rate.tick_of(12));
        let signal: Vec<_> = (0..i64::from(sr)).map(|i| wave(i, sr)).collect();
        let wav = write_wav(&signal, 1, sr, SampleFormat::Float32).unwrap();
        for (name, bytes, size) in [("sweep.wav", wav.into(), (0, 0)), ("clip.mp4", clip.bytes(), (64, 48))] {
            let (f, _) = pool.probe_and_add_bytes(name, bytes, false).unwrap();
            let item = edit.add_item(name, Default::default(), None, ItemKind::Footage(f));
            comp.layers.push(build::layer(&mut edit, &comp, name, LayerSource::Footage { item }, size, None));
        }
        let id = edit.add_item("Edit", Default::default(), None, ItemKind::Comp(comp.into()));
        let end = start + 10;
        let trim = RenderSettings { time_span: TimeSpan::Custom { start: rate.tick_of(start), end: rate.tick_of(end) }, ..settings };
        let output = OutputModule { audio: AudioOutput::Auto, audio_sample_rate: sr, ..video };
        let run = |project: &Project, name: &str, reuse: bool| {
            let path = dir.path().join(name);
            let mut target = job(project, id, &trim, &output, path.to_str().unwrap());
            target.footage = &pool;
            let report = if reuse { block_on(clip.export(&target, &mut |_| true)) } else { crate::export(&target, &mut |_| true) }.unwrap();
            assert!(report.audio);
            (path, report.timing.encoder)
        };
        let (fresh, _) = run(&edit, "fresh.mp4", false);
        let (mixed, receipt) = run(&edit, "mixed.mp4", true);
        let n = copied.len();
        assert!(receipt.contains(&format!("{n} samples copied, {} re-encoded", 10 - n)), "{receipt}");
        let input = clip.bytes();
        let original = open(input.as_ref()).unwrap();
        let bytes = std::fs::read(&mixed).unwrap();
        let movie = open(bytes.as_slice()).unwrap();
        for src in copied.clone() {
            let dst = src - start as usize;
            assert_eq!(movie.read_sample(bytes.as_slice(), 0, dst).unwrap(), original.read_sample(input.as_ref(), 0, src).unwrap());
        }
        let position = |k: i64| k * rate.den * i64::from(sr) / rate.num;
        let origin = position(start);
        let samples = position(end) - origin;
        let actual = read_audio_track(&mixed, sr, samples);
        assert!(actual == read_audio_track(&fresh, sr, samples), "AAC data or decoded waveform changed at {sr} Hz");
        for edge in [3, 7, 9] {
            if edge >= copied.start && edge <= copied.end {
                assert_sweep(&actual.1, sr, origin, position(edge as i64));
            }
        }

        edit.comp_mut(id).unwrap().layers[0].switches.solo = true;
        assert!(!run(&edit, "solo.mp4", true).1.contains("samples copied"));
    }
}

#[test]
fn cached_prefix_pays_its_aac_boundary_before_the_first_fresh_picture() {
    use effectcraft_project::{Keyframe, Value, render_queue::RateControlMode};
    use effectcraft_render::disk_cache::DiskCache;

    // Force the cached-to-fresh transition at frame eight to land on a
    // two-picture mux window regardless of runner CPU count.
    rayon::ThreadPoolBuilder::new().num_threads(2).stack_size(8 << 20).build().unwrap().install(|| {
        let dir = tempfile::tempdir().unwrap();
        let cache = DiskCache::open(dir.path().join("cache"), 32 << 20).unwrap();
        let (mut project, id, _) = scene();
        project.settings.gpu_acceleration = false;
        let comp = project.comp_mut(id).unwrap();
        comp.layers[1].switches.video = false;
        // Make all groups distinct, with the edit inside the third group.
        let layer = &mut comp.layers[0];
        (layer.in_point, layer.out_point) = comp.work_area;
        let pose = |i: i64| Keyframe::new(super::RATE.tick_of(1 + i), Value::Vec3([16.0 + i as f64, 24.0, 0.0])).hold();
        layer.props.prop_mut("transform/position").unwrap().keys = (0..16).map(pose).collect();
        let mut output = OutputModule::for_format(OutputFormat::Hevc);
        output.codec.rate_control = RateControlMode::Quality;
        output.keyframe_interval = 4;
        output.audio = AudioOutput::On;
        output.audio_sample_rate = 44_100;
        let settings = RenderSettings::default();
        let run = |project: &Project, name: &str, cached: bool| {
            let path = dir.path().join(name);
            let mut target = job(project, id, &settings, &output, path.to_str().unwrap());
            if cached {
                target.options.kept = Some(cache.as_ref());
            }
            let report = crate::export(&target, &mut |_| true).unwrap();
            assert!(report.audio);
            cache.flush();
            (path, report.timing.reused_frames)
        };
        assert_eq!(run(&project, "seed.mp4", true).1, 0);
        project.comp_mut(id).unwrap().layers[0].props.prop_mut("transform/position").unwrap().keys[10].value = Value::Vec3([45.0, 24.0, 0.0]);
        let (fresh, _) = run(&project, "fresh.mp4", false);
        let (mixed, reused) = run(&project, "mixed.mp4", true);
        assert_eq!(reused, super::FRAMES - u64::from(output.keyframe_interval));
        let sr = output.audio_sample_rate;
        let actual = super::audio_track(&mixed, sr);
        assert!(actual == super::audio_track(&fresh, sr));
        for edge in [8, 12] {
            assert_sweep(&actual.1, sr, super::boundary(1, sr), super::boundary(1 + edge, sr));
        }
        // Payload equality alone cannot detect an audio chunk written late.
        let order = |path| {
            let bytes = std::fs::read(path).unwrap();
            let movie = open(bytes.as_slice()).unwrap();
            let mut samples = Vec::new();
            for (track, t) in movie.tracks.iter().enumerate() {
                samples.extend(t.samples.iter().map(|s| (s.offset, track, s.pts)));
            }
            samples.sort_unstable();
            samples.into_iter().map(|(_, track, pts)| (track, pts)).collect::<Vec<_>>()
        };
        assert_eq!(order(mixed), order(fresh));
    });
}
