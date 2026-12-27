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
