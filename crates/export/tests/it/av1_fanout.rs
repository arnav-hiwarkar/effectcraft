//! Compare complete deliveries, including the independent AAC and Opus tails.

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use effectcraft_export::render_queue::{
    AudioOutput, CodecProfile, ColorDepth, OpusApplication, OutputFormat, OutputModule, RateControlMode, RenderSettings, TimeSpan, WebmVideoCodec,
};
use effectcraft_export::{ExportError, Job, JobOptions, export, export_av1_copies, export_av1_fanout};
use effectcraft_media::MediaPool;
use effectcraft_project::{Footage, ItemId, Project};
use effectcraft_raster::Image;
use effectcraft_render::FootageSource;
use effectcraft_render::passes::block_on;
use effectcraft_time::{FrameRate, Tick};

use crate::support::{project, write_tone};

fn job<'a>(source: (&'a Project, ItemId), pool: &'a dyn FootageSource, settings: &'a RenderSettings, output: &'a OutputModule, path: &'a Path) -> Job<'a> {
    Job {
        project: source.0,
        footage: pool,
        expr: None,
        accel: None,
        comp: source.1,
        settings,
        output,
        path: path.to_str().unwrap(),
        sink: None,
        nested_switches: true,
        options: JobOptions { strict_footage: true, ..Default::default() },
    }
}

fn webm(leader: &OutputModule) -> OutputModule {
    OutputModule {
        format: OutputFormat::WebM,
        webm_codec: WebmVideoCodec::Av1,
        audio_channels: 1,
        opus_application: OpusApplication::Voip,
        opus_bitrate_kbps: 32,
        ..leader.clone()
    }
}

#[test]
fn cross_container_groups_match_standalone_movies_with_different_soundtracks() {
    let dir = tempfile::tempdir().unwrap();
    let tone = dir.path().join("tone.wav");
    write_tone(&tone, 1.2);
    let (project, id) = project(Some(&tone));
    let settings =
        RenderSettings { frame_rate: Some(FrameRate::FPS_29_97), time_span: TimeSpan::LengthOfComp, color_depth: ColorDepth::Bpc16, ..Default::default() };
    let pool = MediaPool::new();
    for mode in [RateControlMode::Bitrate, RateControlMode::Quality] {
        let mut mp4 = OutputModule::for_format(OutputFormat::Av1);
        mp4.keyframe_interval = 5;
        mp4.codec.rate_control = mode;
        mp4.codec.profile = CodecProfile::Main10;
        mp4.crop.enabled = true;
        mp4.crop.right = 1;
        mp4.crop.bottom = 1;
        mp4.audio = AudioOutput::On;
        mp4.audio_sample_rate = 44_100;
        let mono = webm(&mp4);
        let silent = OutputModule { audio: AudioOutput::Off, ..mono.clone() };
        let mut mismatch = mono.clone();
        mismatch.codec.profile = CodecProfile::Main;
        let [a, b, c, d] = ["master.mp4", "mono.webm", "silent.webm", "other.webm"].map(|name| dir.path().join(format!("{mode:?}-{name}")));
        let leader = job((&project, id), &pool, &settings, &mp4, &a);
        let targets = [(&mono, b.to_str().unwrap()), (&silent, c.to_str().unwrap()), (&mismatch, d.to_str().unwrap())];
        let (report, stages) = block_on(export_av1_fanout(&leader, &targets, &mut |_| true)).unwrap();
        assert!(report.audio && a.exists() && !b.exists() && !c.exists() && !d.exists());
        assert_eq!(stages.len(), 2);
        for (index, stage) in stages.into_iter().enumerate() {
            let delivered = stage.publish(None).unwrap();
            assert_eq!(delivered.audio, index == 0);
            assert_eq!(delivered.frames, report.frames);
            assert_eq!(delivered.path, targets[index].1);
        }
        assert!(!d.exists());
        for (output, path) in [(&mp4, a), (&mono, b), (&silent, c)] {
            let reference = dir.path().join(format!("solo-{}", path.file_name().unwrap().to_string_lossy()));
            export(&job((&project, id), &pool, &settings, output, &reference), &mut |_| true).unwrap();
            assert!(fs::read(&path).unwrap() == fs::read(reference).unwrap(), "{path:?} diverged");
        }
    }
}

#[test]
fn stop_and_late_files_preserve_committed_outputs_and_drop_private_stages() {
    let dir = tempfile::tempdir().unwrap();
    let (project, id) = project(None);
    let pool = MediaPool::new();
    let settings = RenderSettings::default();
    let mp4 = OutputModule::for_format(OutputFormat::Av1);
    let video = webm(&mp4);
    let master = dir.path().join("master.mp4");
    let leader = job((&project, id), &pool, &settings, &mp4, &master);
    let paths = ["first.webm", "second.webm", "third.webm"].map(|name| dir.path().join(name));
    let targets = paths.each_ref().map(|path| (&video, path.to_str().unwrap()));
    // A single worker must reach a later group and cancel without waiting
    // for another worker to consume a packet.
    let threads = rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap();
    threads.install(|| {
        let result = block_on(export_av1_fanout(&leader, &targets, &mut |p| p.done < p.total));
        assert!(matches!(result, Err(ExportError::Cancelled)));
    });
    assert!(fs::read_dir(dir.path()).unwrap().next().is_none());
    let (_, stages) = block_on(export_av1_fanout(&leader, &targets, &mut |_| true)).unwrap();
    let committed = fs::read(&master).unwrap();
    let mut stages = stages.into_iter();
    fs::write(&paths[0], b"late arrival").unwrap();
    assert!(stages.next().unwrap().publish(None).is_err());
    assert!(matches!(stages.next().unwrap().publish(Some(&AtomicBool::new(true))), Err(ExportError::Cancelled)));
    drop(stages);
    assert_eq!(fs::read(master).unwrap(), committed);
    assert_eq!(fs::read(&paths[0]).unwrap(), b"late arrival");
    assert!(!paths[1].exists() && !paths[2].exists());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
}

#[test]
fn staged_webm_and_pcm_reject_an_edited_slot_at_the_same_path() {
    let dir = tempfile::tempdir().unwrap();
    let tone = dir.path().join("tone.wav");
    write_tone(&tone, 1.2);
    let (project, id) = project(Some(&tone));
    let pool = MediaPool::new();
    let settings = RenderSettings::default();
    for format in [OutputFormat::Av1, OutputFormat::Wav] {
        let master = OutputModule::for_format(format);
        let mut output = if format == OutputFormat::Av1 { webm(&master) } else { OutputModule::for_format(OutputFormat::Aiff) };
        output.audio_channels = 1;
        let path = dir.path().join(format!("leader.{}", format.extension()));
        let [good, edited] = ["good", "edited"].map(|name| dir.path().join(format!("{name}.{}", output.format.extension())));
        let leader = job((&project, id), &pool, &settings, &master, &path);
        let targets = [(&output, good.to_str().unwrap()), (&output, edited.to_str().unwrap())];
        let (_, stages) = if format == OutputFormat::Av1 {
            block_on(export_av1_fanout(&leader, &targets, &mut |_| true))
        } else {
            block_on(effectcraft_export::export_pcm_fanout(&leader, &targets, &mut |_| true))
        }
        .unwrap();
        let mut pending = stages.into_iter();
        pending.next().unwrap().publish_for(&job((&project, id), &pool, &settings, &output, &good)).unwrap();
        let stereo = OutputModule { audio_channels: 2, ..output.clone() };
        assert!(pending.next().unwrap().publish_for(&job((&project, id), &pool, &settings, &stereo, &edited)).is_err());
        assert!(good.exists() && !edited.exists());
    }
    // One input and two successfully published pairs, no private stages.
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 5);
}

#[test]
fn ladder_shares_nonadjacent_resizes_under_pressure_but_keeps_filters_and_rates_separate() {
    use effectcraft_export::export_av1_ladder;
    use effectcraft_export::render_queue::{Resize, ResizeQuality};

    // Two held poses, with a hard edge entering between keyframes.
    let dir = tempfile::tempdir().unwrap();
    let (source, id) = project(None);
    let pool = MediaPool::new();
    let settings = RenderSettings::default();
    let mut master = webm(&OutputModule::for_format(OutputFormat::Av1));
    master.audio = AudioOutput::Off;
    master.keyframe_interval = 3;
    master.codec.rate_control = RateControlMode::Bitrate;
    let high = Resize { enabled: true, width: 23, height: 17, lock_aspect: false, quality: ResizeQuality::High };
    let low = Resize { quality: ResizeQuality::Low, ..high };
    let outputs = [(50, high), (90, low), (150, high), (200, high)].map(|(bitrate_kbps, resize)| OutputModule { bitrate_kbps, resize, ..master.clone() });
    let paths = ["first", "different-filter", "shared", "overflow"].map(|s| dir.path().join(format!("{s}.webm")));
    let targets: Vec<_> = outputs.iter().zip(&paths).map(|(o, p)| (o, p.to_str().unwrap())).collect();
    let path = dir.path().join("leader.webm");
    let mut leader = job((&source, id), &pool, &settings, &master, &path);
    // Room for three padded encoders, one bicubic resize with prefilter,
    // and one bilinear resize. A second bicubic reservation would not fit.
    let free = || Some(4 * (3 * 40 * 128 * 128 + 6 * 16 * 23 * 17));
    leader.options.free_memory = Some(&free);
    let (report, stages) = block_on(export_av1_ladder(&leader, &targets, &mut |_| true)).unwrap();
    assert_eq!(stages.len(), 3);
    assert!(paths.iter().all(|p| !p.exists()));
    let (_, counts) = report.timing.encoder.rsplit_once(", ").unwrap();
    let packs = counts.split_whitespace().next().unwrap().parse::<u64>().unwrap();
    assert!(packs > 0 && packs < report.frames, "expected reuse across repeated frames and rates, got {counts}");
    for (stage, (output, path)) in stages.into_iter().zip(targets) {
        let delivered = stage.publish(None).unwrap();
        assert_eq!(delivered.path, path);
        let reference = Path::new(path).with_extension("solo.webm");
        export(&job((&source, id), &pool, &settings, output, &reference), &mut |_| true).unwrap();
        assert!(fs::read(path).unwrap() == fs::read(reference).unwrap(), "diverged at {path}");
    }
    assert!(!paths[3].exists());
}

#[test]
fn ladder_matches_each_standalone_rate_resize_audio_and_odd_main10_matte() {
    use effectcraft_export::export_av1_ladder;
    use effectcraft_export::render_queue::{Channels, Resize, ResizeQuality};

    let dir = tempfile::tempdir().unwrap();
    let tone = dir.path().join("tone.wav");
    write_tone(&tone, 1.2);
    let (source, id) = project(Some(&tone));
    let pool = MediaPool::new();
    let settings = RenderSettings { frame_rate: Some(FrameRate::FPS_29_97), color_depth: ColorDepth::Bpc16, ..Default::default() };
    for channels in [Channels::Rgb, Channels::Alpha] {
        let mut master = webm(&OutputModule::for_format(OutputFormat::Av1));
        master.channels = channels;
        master.codec.profile = CodecProfile::Main10;
        master.keyframe_interval = 5;
        master.audio = AudioOutput::Off;
        master.crop.enabled = true;
        master.crop.right = 1;
        master.crop.bottom = 1;
        let mono = OutputModule {
            bitrate_kbps: 200,
            audio: AudioOutput::On,
            resize: Resize { enabled: true, width: 45, height: 33, lock_aspect: false, quality: ResizeQuality::High },
            ..master.clone()
        };
        let low = OutputModule {
            bitrate_kbps: 50,
            resize: Resize { enabled: true, width: 23, height: 17, lock_aspect: false, quality: ResizeQuality::Low },
            ..master.clone()
        };
        let incompatible = OutputModule { keyframe_interval: 3, ..low.clone() };
        let [a, b, c, d] = ["source", "mono", "low", "retimed"].map(|stem| dir.path().join(format!("{channels:?}-{stem}.webm")));
        let leader = job((&source, id), &pool, &settings, &master, &a);
        let targets = [(&mono, b.to_str().unwrap()), (&low, c.to_str().unwrap()), (&incompatible, d.to_str().unwrap())];
        let stopped = block_on(export_av1_ladder(&leader, &targets, &mut |p| p.done < p.total));
        assert!(matches!(stopped, Err(ExportError::Cancelled)));
        assert!(!a.exists() && !b.exists() && !c.exists() && !d.exists());
        let (report, stages) = block_on(export_av1_ladder(&leader, &targets, &mut |_| true)).unwrap();
        assert!(a.exists() && !b.exists() && !c.exists() && !d.exists());
        assert_eq!(stages.len(), 2);
        for (i, stage) in stages.into_iter().enumerate() {
            let delivered = stage.publish(None).unwrap();
            assert_eq!(delivered.frames, report.frames);
            assert_eq!(delivered.audio, i == 0);
            assert_eq!(delivered.path, targets[i].1);
        }
        for (output, path) in [(&master, a), (&mono, b), (&low, c)] {
            let reference = dir.path().join(format!("solo-{}", path.file_name().unwrap().to_string_lossy()));
            export(&job((&source, id), &pool, &settings, output, &reference), &mut |_| true).unwrap();
            assert!(fs::read(&path).unwrap() == fs::read(reference).unwrap(), "{path:?} diverged");
        }
    }
}

#[derive(Default)]
struct Reads {
    pool: MediaPool,
    frames: AtomicUsize,
    calls: AtomicUsize,
}

impl FootageSource for Reads {
    fn frame(&self, item: ItemId, footage: &Footage, t: Tick) -> Option<Arc<Image>> {
        self.pool.frame(item, footage, t)
    }
    fn audio(&self, item: ItemId, footage: &Footage, t: Tick, frames: usize, rate: u32) -> Option<Vec<f32>> {
        self.frames.fetch_add(frames, Ordering::Relaxed);
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.pool.audio(item, footage, t, frames, rate)
    }
}

#[test]
fn silent_leader_reuses_adjacent_opus_packets_through_an_off_grid_tail() {
    use effectcraft_export::export_av1_ladder;

    let dir = tempfile::tempdir().unwrap();
    let tone = dir.path().join("audio.wav");
    write_tone(&tone, 1.2);
    let (source, id) = project(Some(&tone));
    let media = MediaPool::new();
    let rate = FrameRate::FPS_29_97;
    let settings = RenderSettings {
        frame_rate: Some(rate),
        time_span: TimeSpan::Custom { start: rate.tick_of(1), end: rate.tick_of(8) + Tick::from_units(17, 48_000) },
        ..Default::default()
    };
    let mut silent = webm(&OutputModule::for_format(OutputFormat::Av1));
    silent.audio = AudioOutput::Off;
    silent.keyframe_interval = 3;
    let mono = OutputModule { audio: AudioOutput::On, ..silent.clone() };
    let low = OutputModule { audio: AudioOutput::Auto, bitrate_kbps: 100, audio_sample_rate: 44_100, ..mono.clone() };
    let stereo = OutputModule { audio_channels: 2, opus_bitrate_kbps: 64, ..mono.clone() };
    let music = OutputModule { opus_application: OpusApplication::Audio, ..mono.clone() };
    // The second ordering has no adjacent matches. Every repeat crosses
    // another recipe, including the lower-rate picture with mono audio.
    for (order, outputs) in [[&mono, &low, &silent, &stereo, &stereo, &music, &mono, &mono], [&mono, &stereo, &low, &silent, &mono, &stereo, &music, &silent]]
        .into_iter()
        .enumerate()
    {
        for workers in [1, 3] {
            rayon::ThreadPoolBuilder::new().num_threads(workers).build().unwrap().install(|| {
                let path = dir.path().join(format!("master-{order}-{workers}.webm"));
                let paths: Vec<_> = (0..outputs.len()).map(|i| dir.path().join(format!("sound-{order}-{workers}-{i}.webm"))).collect();
                let targets: Vec<_> = outputs.into_iter().zip(&paths).map(|(o, p)| (o, p.to_str().unwrap())).collect();
                let leader = job((&source, id), &media, &settings, &silent, &path);
                let (report, stages) = block_on(export_av1_ladder(&leader, &targets, &mut |_| true)).unwrap();
                assert_eq!(stages.len(), targets.len());
                assert!(report.timing.encoder.contains("follower Opus groups reused"));
                assert_eq!(report.timing.encoder.contains("follower WebM groups mirrored"), order == 0);
                for (stage, (output, path)) in stages.into_iter().zip(targets) {
                    stage.publish(None).unwrap();
                    let solo = Path::new(path).with_extension("reference.webm");
                    export(&job((&source, id), &media, &settings, output, &solo), &mut |_| true).unwrap();
                    assert!(fs::read(path).unwrap() == fs::read(solo).unwrap(), "soundtrack drift at {path}");
                }
            });
        }
    }
}

#[test]
fn ladder_shares_one_opus_mix_across_rates_but_keeps_distinct_recipes() {
    use effectcraft_export::export_av1_ladder;
    use effectcraft_export::render_queue::{Resize, ResizeQuality};

    let dir = tempfile::tempdir().unwrap();
    let tone = dir.path().join("input.wav");
    write_tone(&tone, 1.2);
    let source = project(Some(&tone));
    let reads = Reads::default();
    let rate = FrameRate::FPS_29_97;
    let settings = RenderSettings {
        frame_rate: Some(rate),
        time_span: TimeSpan::Custom { start: rate.tick_of(1), end: rate.tick_of(8) + Tick::from_units(17, 48_000) },
        color_depth: ColorDepth::Bpc16,
        ..Default::default()
    };
    let mut master = webm(&OutputModule::for_format(OutputFormat::Av1));
    master.audio = AudioOutput::On;
    master.codec.profile = CodecProfile::Main10;
    let low = OutputModule {
        audio: AudioOutput::Auto,
        audio_sample_rate: 44_100,
        resize: Resize { enabled: true, width: 23, height: 17, lock_aspect: false, quality: ResizeQuality::Low },
        ..master.clone()
    };
    let mut outputs: Vec<_> = (0..11).map(|i| OutputModule { bitrate_kbps: 100 + i * 10, ..low.clone() }).collect();
    outputs.extend([
        OutputModule { opus_application: OpusApplication::Audio, ..low.clone() },
        OutputModule { opus_bitrate_kbps: 24, ..low.clone() },
        OutputModule { audio_channels: 2, ..low.clone() },
        OutputModule { audio: AudioOutput::Off, ..low },
    ]);
    let paths: Vec<_> = (0..outputs.len()).map(|i| dir.path().join(format!("rung-{i}.webm"))).collect();
    let targets: Vec<_> = outputs.iter().zip(&paths).map(|(o, path)| (o, path.to_str().unwrap())).collect();
    let path = dir.path().join("leader.webm");
    let leader = job((&source.0, source.1), &reads, &settings, &master, &path);
    let reference = dir.path().join("single.webm");
    export(&job((&source.0, source.1), &reads, &settings, &master, &reference), &mut |_| true).unwrap();
    let one = reads.frames.swap(0, Ordering::Relaxed);
    assert!(one > 0);
    let (_, stages) = block_on(export_av1_ladder(&leader, &targets, &mut |_| true)).unwrap();
    assert_eq!(stages.len(), targets.len());
    assert_eq!(fs::read(&path).unwrap(), fs::read(&reference).unwrap());
    let mixed = reads.frames.load(Ordering::Relaxed);
    eprintln!("ladder audio source frames: single={one} mixed={mixed} outputs={}", targets.len() + 1);
    // Even distinct encoder histories use the same stereo mix. Off
    // reads nothing. Check every independent recipe against its solo bytes.
    assert_eq!(mixed, one);
    for (stage, (output, path)) in stages.into_iter().zip(targets) {
        stage.publish(None).unwrap();
        let reference = Path::new(path).with_extension("solo.webm");
        export(&job((&source.0, source.1), &reads.pool, &settings, output, &reference), &mut |_| true).unwrap();
        assert!(fs::read(path).unwrap() == fs::read(&reference).unwrap(), "Opus or picture mismatch for {path}");
    }

    // With a silent master, the first audible follower must seed the mix.
    // A single worker must never wait for a second worker to do that.
    let silent = OutputModule { audio: AudioOutput::Off, ..master };
    for workers in [1, 3] {
        let path = dir.path().join(format!("silent-master-{workers}.webm"));
        let leader = job((&source.0, source.1), &reads, &settings, &silent, &path);
        let variants: Vec<_> = (0..12).map(|i| OutputModule { opus_bitrate_kbps: 24 + i * 4, ..outputs[0].clone() }).collect();
        let paths: Vec<_> = (0..variants.len()).map(|i| dir.path().join(format!("variant-{workers}-{i}.webm"))).collect();
        let targets: Vec<_> = variants.iter().zip(&paths).map(|(o, path)| (o, path.to_str().unwrap())).collect();
        reads.frames.store(0, Ordering::Relaxed);
        rayon::ThreadPoolBuilder::new().num_threads(workers).build().unwrap().install(|| {
            let (report, stages) = block_on(export_av1_ladder(&leader, &targets, &mut |_| true)).unwrap();
            assert!(!report.audio);
            assert_eq!(stages.len(), targets.len());
            assert_eq!(reads.frames.load(Ordering::Relaxed), one);
            for stage in stages {
                assert!(stage.publish(None).unwrap().audio);
            }
            // Compare both the first and final worker batches at the same
            // pool size so cluster boundaries agree.
            for index in [2, variants.len() - 1] {
                let solo = dir.path().join(format!("variant-solo-{workers}-{index}.webm"));
                export(&job((&source.0, source.1), &reads.pool, &settings, &variants[index], &solo), &mut |_| true).unwrap();
                assert!(fs::read(&paths[index]).unwrap() == fs::read(solo).unwrap());
            }
            assert!(fs::read(paths.first().unwrap()).unwrap() != fs::read(paths.last().unwrap()).unwrap());
        });
    }
}

fn same_packets(delivery: &Path, reference: &Path) {
    let bytes = fs::read(delivery).unwrap();
    let solo = fs::read(reference).unwrap();
    let actual = craft_media::matroska::open(bytes.as_slice()).unwrap();
    let expected = craft_media::matroska::open(solo.as_slice()).unwrap();
    assert!(actual.clusters.len() > expected.clusters.len(), "expected an early drain");
    assert_eq!(actual.tracks.len(), expected.tracks.len());
    for (i, (a, b)) in actual.tracks.iter().zip(&expected.tracks).enumerate() {
        assert_eq!(a.codec_private, b.codec_private);
        assert_eq!(a.samples.len(), b.samples.len());
        for (k, (x, y)) in a.samples.iter().zip(&b.samples).enumerate() {
            assert_eq!((x.pts, x.duration, x.keyframe), (y.pts, y.duration, y.keyframe));
            assert_eq!(actual.read_sample(&bytes, i, k).unwrap(), expected.read_sample(&solo, i, k).unwrap());
        }
        // The last Opus payload in this movie ends in a BlockGroup whose
        // remaining bytes carry DiscardPadding. The demuxer omits that field.
        if a.kind == craft_media::matroska::TrackKind::Audio {
            let end = |s: &craft_media::matroska::Sample| s.offset as usize + s.size as usize;
            let tail = &solo[end(b.samples.last().unwrap())..];
            assert!(!tail.is_empty());
            assert_eq!(&bytes[end(a.samples.last().unwrap())..], tail);
        }
    }
}

#[test]
fn zero_mux_headroom_preserves_the_whole_prefix_and_opus_tail() {
    use effectcraft_export::credits::{self, Stage};

    // Isolate the global credit limits and async I/O switch from other tests.
    if std::env::var_os("EFFECTCRAFT_FANOUT_PRESSURE_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "av1_fanout::zero_mux_headroom_preserves_the_whole_prefix_and_opus_tail", "--nocapture"])
            .env("EFFECTCRAFT_FANOUT_PRESSURE_CHILD", "1")
            .env("EFFECTCRAFT_STAGE_CREDITS", "1")
            .env("EFFECTCRAFT_ASYNC_IO", "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    credits::set_stage_limit(Stage::Mux, 0);
    let dir = tempfile::tempdir().unwrap();
    let tone = dir.path().join("tone.wav");
    write_tone(&tone, 1.2);
    let (source, id) = project(Some(&tone));
    let pool = MediaPool::new();
    let settings = RenderSettings { frame_rate: Some(FrameRate::FPS_29_97), color_depth: ColorDepth::Bpc16, ..Default::default() };
    let mut mp4 = OutputModule::for_format(OutputFormat::Av1);
    mp4.audio = AudioOutput::Off;
    mp4.codec.profile = CodecProfile::Main10;
    mp4.crop.enabled = true;
    mp4.crop.right = 1;
    mp4.crop.bottom = 1;
    let mono = OutputModule { audio: AudioOutput::On, ..webm(&mp4) };
    let silent = webm(&mp4);
    let master = dir.path().join("master.mp4");
    let leader = job((&source, id), &pool, &settings, &mp4, &master);
    let paths: Vec<_> = (0..11).map(|i| dir.path().join(format!("{i}.webm"))).collect();
    let targets: Vec<_> = paths.iter().enumerate().map(|(i, path)| (if i < 2 { &mono } else { &silent }, path.to_str().unwrap())).collect();
    rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap().install(|| {
        let cancelled = block_on(export_av1_fanout(&leader, &targets, &mut |p| p.done < p.total));
        assert!(matches!(cancelled, Err(ExportError::Cancelled)));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        assert_eq!(credits::receipt().live, 0);
        let before = credits::receipt();
        assert!(before.fallbacks > 0 && before.unfunded == 0);
        // Exercise mux pressure *after* admission too. An unfunded
        // admission forbids all spare capacity, including async writes.
        credits::set_stage_limit(Stage::Mux, usize::MAX);
        let start = std::time::Instant::now();
        let (report, stages) = block_on(export_av1_fanout(&leader, &targets, &mut |p| {
            if p.done > 0 {
                credits::set_stage_limit(Stage::Mux, 0);
            }
            true
        }))
        .unwrap();
        assert_eq!(stages.len(), paths.len());
        assert!(paths.iter().all(|p| !p.exists()));
        for stage in stages {
            assert_eq!(stage.publish(None).unwrap().frames, report.frames);
        }
        let shared = start.elapsed();
        let receipt = credits::receipt();
        assert!(receipt.stage(Stage::Mux).denied > before.stage(Stage::Mux).denied && receipt.stage(Stage::Write).peak > 0);
        assert_eq!(receipt.live, 0);
        let reference = dir.path().join("solo.mp4");
        let start = std::time::Instant::now();
        export(&job((&source, id), &pool, &settings, &mp4, &reference), &mut |_| true).unwrap();
        let mut independent = start.elapsed();
        assert_eq!(fs::read(&master).unwrap(), fs::read(reference).unwrap());
        for (i, (output, path)) in targets.iter().enumerate() {
            let reference = dir.path().join(format!("solo-{i}.webm"));
            let start = std::time::Instant::now();
            export(&job((&source, id), &pool, &settings, output, &reference), &mut |_| true).unwrap();
            independent += start.elapsed();
            same_packets(Path::new(path), &reference);
        }
        eprintln!("one worker, zero mux headroom, {} frames, MP4 + {} WebMs, shared {shared:?}, independent {independent:?}", report.frames, paths.len());
    });
}

#[test]
fn adjacent_matching_webms_mix_once_and_a_new_opus_rate_starts_a_new_stream() {
    let dir = tempfile::tempdir().unwrap();
    let tone = dir.path().join("tone.wav");
    write_tone(&tone, 1.2);
    let (source, id) = project(Some(&tone));
    let settings = RenderSettings::default();
    let counted = Reads::default();
    let master = OutputModule { audio: AudioOutput::Off, ..OutputModule::for_format(OutputFormat::Av1) };
    let mono = OutputModule { audio: AudioOutput::On, ..webm(&master) };
    let different = OutputModule { opus_bitrate_kbps: 64, ..mono.clone() };
    // PCM sample rate is inactive for Opus, even across a shared run.
    let copy = OutputModule { audio_sample_rate: 24_000, ..mono.clone() };
    let run = |name: &str, outputs: &[&OutputModule]| {
        let path = dir.path().join(format!("{name}.mp4"));
        let leader = job((&source, id), &counted, &settings, &master, &path);
        let paths: Vec<_> = (0..outputs.len()).map(|i| dir.path().join(format!("{name}-{i}.webm"))).collect();
        let targets: Vec<_> = outputs.iter().zip(&paths).map(|(&output, path)| (output, path.to_str().unwrap())).collect();
        counted.calls.store(0, Ordering::Relaxed);
        let (_, stages) = block_on(export_av1_fanout(&leader, &targets, &mut |_| true)).unwrap();
        assert_eq!(stages.len(), outputs.len());
        for stage in stages {
            stage.publish(None).unwrap();
        }
        let bytes: Vec<_> = paths.iter().map(|p| fs::read(p).unwrap()).collect();
        (counted.calls.load(Ordering::Relaxed), bytes)
    };
    let (once, reference) = run("one", &[&mono]);
    assert!(once > 0);
    let (many, copies) = run("many", &[&copy, &mono, &copy, &mono, &copy, &mono, &copy, &mono, &copy, &mono, &copy, &mono]);
    assert_eq!(many, once);
    assert!(copies.iter().all(|bytes| bytes == &reference[0]));
    let (distinct, variants) = run("two-rates", &[&mono, &copy, &different, &different]);
    assert!(distinct > once);
    assert!(variants[0] == reference[0] && variants[1] == reference[0]);
    let solo = dir.path().join("other.webm");
    export(&job((&source, id), &counted.pool, &settings, &different, &solo), &mut |_| true).unwrap();
    assert!(variants[2] == fs::read(solo).unwrap() && variants[2] == variants[3]);
    assert!(variants[0] != variants[2]);
    let (interleaved, shuffled) = run("interleaved", &[&mono, &different, &copy, &different, &mono]);
    assert_eq!(interleaved, distinct);
    for (i, bytes) in shuffled.iter().enumerate() {
        assert!(bytes == &variants[if i % 2 == 0 { 0 } else { 2 }]);
    }
}

#[test]
fn identical_mp4s_share_one_audio_mix_and_stop_before_an_edited_track() {
    let dir = tempfile::tempdir().unwrap();
    let tone = dir.path().join("tone.wav");
    write_tone(&tone, 1.2);
    let (project, id) = project(Some(&tone));
    let settings = RenderSettings { frame_rate: Some(FrameRate::FPS_29_97), ..Default::default() };
    let counted = Reads::default();
    let master = OutputModule { audio: AudioOutput::On, audio_sample_rate: 44_100, ..OutputModule::for_format(OutputFormat::Av1) };
    let copy = OutputModule { name: "Archive".into(), output: "archive.mp4".into(), ..master.clone() };
    let edited = OutputModule { audio_sample_rate: 48_000, ..copy.clone() };
    let solo = dir.path().join("solo.mp4");
    export(&job((&project, id), &counted, &settings, &master, &solo), &mut |_| true).unwrap();
    let mixed = counted.frames.swap(0, Ordering::Relaxed);
    assert!(mixed > 0);

    let path = dir.path().join("master.mp4");
    let leader = job((&project, id), &counted, &settings, &master, &path);
    let paths: Vec<_> = (0..13).map(|n| dir.path().join(format!("copy-{n}.mp4"))).collect();
    let targets: Vec<_> = paths.iter().enumerate().map(|(n, p)| (if n == 11 { &edited } else { &copy }, p.to_str().unwrap())).collect();
    let (report, stages) = block_on(export_av1_copies(&leader, &targets, &mut |_| true)).unwrap();
    assert_eq!(stages.len(), 11);
    assert!(report.audio && paths.iter().all(|p| !p.exists()));
    let bytes = fs::read(&path).unwrap();
    assert!(bytes == fs::read(solo).unwrap());
    // A stage must not reopen or hard-link the public path.
    fs::write(&path, b"changed after publication").unwrap();
    for (stage, output) in stages.into_iter().zip(&paths) {
        let delivered = stage.publish_for(&job((&project, id), &counted, &settings, &copy, output)).unwrap();
        assert!(delivered.audio && delivered.frames == report.frames && delivered.bytes == report.bytes);
        assert!(fs::read(output).unwrap() == bytes);
        fs::write(output, b"independent edit").unwrap();
    }
    assert_eq!(counted.frames.load(Ordering::Relaxed), mixed);
    assert!(!paths[11].exists() && !paths[12].exists());
}

#[test]
fn mp4_stages_reject_cancelled_changed_or_occupied_slots() {
    let dir = tempfile::tempdir().unwrap();
    let (project, id) = project(None);
    let pool = MediaPool::new();
    let settings = RenderSettings::default();
    let module = OutputModule::for_format(OutputFormat::Av1);
    let path = dir.path().join("leader.mp4");
    let leader = job((&project, id), &pool, &settings, &module, &path);
    let paths = ["edit.mp4", "late.mp4", "stop.mp4", "later.mp4"].map(|name| dir.path().join(name));
    let targets = paths.each_ref().map(|p| (&module, p.to_str().unwrap()));
    let result = block_on(export_av1_copies(&leader, &targets, &mut |p| p.done < p.total));
    assert!(matches!(result, Err(ExportError::Cancelled)));
    assert!(fs::read_dir(dir.path()).unwrap().next().is_none());

    let (_, stages) = block_on(export_av1_copies(&leader, &targets, &mut |_| true)).unwrap();
    let mut pending = stages.into_iter();
    let edited = OutputModule { audio: AudioOutput::On, audio_sample_rate: 44_100, ..module.clone() };
    let slot = job((&project, id), &pool, &settings, &edited, &paths[0]);
    assert!(pending.next().unwrap().publish_for(&slot).is_err());
    fs::write(&paths[1], b"late arrival").unwrap();
    assert!(pending.next().unwrap().publish(None).is_err());
    assert!(matches!(pending.next().unwrap().publish(Some(&AtomicBool::new(true))), Err(ExportError::Cancelled)));
    drop(pending);
    assert!(path.exists());
    assert_eq!(fs::read(&paths[1]).unwrap(), b"late arrival");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
}

#[test]
fn webm_soundtracks_borrow_two_interleaved_video_histories_under_one_extra_encoder_budget() {
    use effectcraft_export::export_av1_ladder;
    use effectcraft_export::render_queue::{Resize, ResizeQuality};

    let dir = tempfile::tempdir().unwrap();
    let tone = dir.path().join("tone.wav");
    write_tone(&tone, 1.2);
    let (project, id) = project(Some(&tone));
    let rate = FrameRate::FPS_29_97;
    let settings = RenderSettings {
        frame_rate: Some(rate),
        time_span: TimeSpan::Custom { start: Tick::ZERO, end: rate.tick_of(18) + Tick::from_units(17, 48_000) },
        color_depth: ColorDepth::Bpc16,
        ..Default::default()
    };
    let pool = MediaPool::new();
    let mut master = webm(&OutputModule::for_format(OutputFormat::Av1));
    master.audio = AudioOutput::On;
    master.keyframe_interval = 4;
    master.codec.profile = CodecProfile::Main10;
    master.crop.enabled = true;
    master.crop.right = 1;
    master.crop.bottom = 1;
    let resized = OutputModule {
        bitrate_kbps: 120,
        resize: Resize { enabled: true, width: 41, height: 29, quality: ResizeQuality::High, lock_aspect: false },
        ..master.clone()
    };
    let silent = OutputModule { audio: AudioOutput::Off, ..master.clone() };
    let stereo = OutputModule { audio_channels: 2, opus_application: OpusApplication::Audio, opus_bitrate_kbps: 96, ..resized.clone() };
    let alternate = OutputModule { opus_bitrate_kbps: 64, ..master.clone() };
    let changed_filter = OutputModule { resize: Resize { quality: ResizeQuality::Low, ..resized.resize }, ..resized.clone() };
    let outputs = [&silent, &resized, &alternate, &stereo, &master, &changed_filter, &silent];
    let paths: Vec<_> = (0..outputs.len()).map(|i| dir.path().join(format!("track-{i}.webm"))).collect();
    let targets: Vec<_> = outputs.iter().zip(&paths).map(|(&o, p)| (o, p.to_str().unwrap())).collect();
    let path = dir.path().join("master.webm");
    // Exactly one additional padded encoder and one output surface. Changing
    // only the filter must still require a new video history.
    let free = || Some(4 * (40 * 128 * 128 + 16 * 41 * 29));
    let mut leader = job((&project, id), &pool, &settings, &master, &path);
    leader.options.free_memory = Some(&free);
    let workers = rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap();
    workers.install(|| {
        let (report, stages) = block_on(export_av1_ladder(&leader, &targets, &mut |_| true)).unwrap();
        assert_eq!(stages.len(), 5);
        assert!(report.timing.encoder.contains("4 WebM outputs reused AV1 packets"));
        assert!(paths.iter().all(|p| !p.exists()));
        for (stage, (&module, target)) in stages.into_iter().zip(outputs.iter().zip(&paths)) {
            let mut slot = job((&project, id), &pool, &settings, module, target);
            slot.options.free_memory = Some(&free);
            let delivered = stage.publish_for(&slot).unwrap();
            assert_eq!(delivered.audio, module.audio == AudioOutput::On);
            let reference = target.with_extension("solo.webm");
            let solo = Job { path: reference.to_str().unwrap(), ..slot };
            export(&solo, &mut |_| true).unwrap();
            assert!(fs::read(target).unwrap() == fs::read(reference).unwrap(), "wrong interleave or history at {target:?}");
        }
    });
    assert!(fs::read(&paths[4]).unwrap() == fs::read(path).unwrap());
    assert!(!paths[5].exists() && !paths[6].exists());
}

#[test]
fn interleaved_mp4_mirrors_and_webm_muxes_preserve_slot_order_and_audio_clocks() {
    let dir = tempfile::tempdir().unwrap();
    let tone = dir.path().join("tone.wav");
    write_tone(&tone, 1.2);
    let (project, id) = project(Some(&tone));
    let pool = MediaPool::new();
    let settings = RenderSettings { frame_rate: Some(FrameRate::FPS_29_97), ..Default::default() };
    let mp4 = OutputModule { audio: AudioOutput::On, audio_sample_rate: 44_100, keyframe_interval: 5, ..OutputModule::for_format(OutputFormat::Av1) };
    let opus = webm(&mp4);
    let silent = OutputModule { audio: AudioOutput::Off, ..opus.clone() };
    let other = OutputModule { audio_sample_rate: 48_000, ..mp4.clone() };
    let outputs = [&mp4, &opus, &mp4, &silent, &other, &opus];
    let paths = ["a.mp4", "b.webm", "c.mp4", "d.webm", "e.mp4", "f.webm"].map(|name| dir.path().join(name));
    let targets = outputs.into_iter().zip(&paths).map(|(om, path)| (om, path.to_str().unwrap())).collect::<Vec<_>>();
    let path = dir.path().join("master.mp4");
    let leader = job((&project, id), &pool, &settings, &mp4, &path);
    let (report, stages) = block_on(export_av1_fanout(&leader, &targets, &mut |_| true)).unwrap();
    assert_eq!(stages.len(), 4);
    assert!(paths.iter().all(|p| !p.exists()));
    for (i, stage) in stages.into_iter().enumerate() {
        let slot = job((&project, id), &pool, &settings, outputs[i], &paths[i]);
        let published = stage.publish_for(&slot).unwrap();
        assert_eq!(published.frames, report.frames);
        assert_eq!(published.audio, i != 3);
        assert_eq!(published.timing.frames, report.frames);
        if outputs[i].format == OutputFormat::Av1 {
            assert!(fs::read(&paths[i]).unwrap() == fs::read(&path).unwrap());
        } else {
            let reference = paths[i].with_extension("solo.webm");
            export(&job((&project, id), &pool, &settings, outputs[i], &reference), &mut |_| true).unwrap();
            assert!(fs::read(&paths[i]).unwrap() == fs::read(reference).unwrap());
        }
    }
    assert!(!paths[4].exists() && !paths[5].exists());
}

#[test]
fn a_failed_middle_stage_discards_later_files_of_either_container() {
    let (project, id) = project(None);
    let pool = MediaPool::new();
    let settings = RenderSettings::default();
    let mp4 = OutputModule::for_format(OutputFormat::Av1);
    let web = webm(&mp4);
    for (outer, inner) in [(&mp4, &web), (&web, &mp4)] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("master.mp4");
        let leader = job((&project, id), &pool, &settings, &mp4, &path);
        let paths = ["first", "occupied", "last"].map(|name| dir.path().join(name));
        let targets = [outer, inner, outer].into_iter().zip(&paths).map(|(om, p)| (om, p.to_str().unwrap())).collect::<Vec<_>>();
        let (_, stages) = block_on(export_av1_fanout(&leader, &targets, &mut |p| {
            // Admission already saw a free name. Make just the middle
            // writer fail when opening its private stage.
            if p.done == 0 {
                fs::create_dir_all(&paths[1]).unwrap();
            }
            true
        }))
        .unwrap();
        assert_eq!(stages.len(), 1);
        for stage in stages {
            stage.publish_for(&job((&project, id), &pool, &settings, outer, &paths[0])).unwrap();
        }
        assert!(path.is_file() && paths[0].is_file() && paths[1].is_dir());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
    }
}

#[test]
fn a_blocked_mp4_mirror_stops_later_webm_audio_before_the_first_mix() {
    let dir = tempfile::tempdir().unwrap();
    let tone = dir.path().join("tone.wav");
    write_tone(&tone, 1.2);
    let (source, id) = project(Some(&tone));
    let settings = RenderSettings::default();
    let mp4 = OutputModule { audio: AudioOutput::Off, ..OutputModule::for_format(OutputFormat::Av1) };
    let silent = webm(&mp4);
    let audible = OutputModule { audio: AudioOutput::On, ..silent.clone() };
    rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap().install(|| {
        let run = |outputs: &[&OutputModule], block_mirror: bool| {
            let folder = tempfile::tempdir().unwrap();
            let reads = Reads::default();
            let master = folder.path().join("master.mp4");
            let leader = job((&source, id), &reads, &settings, &mp4, &master);
            let paths = ["silent.webm", "mirror.mp4", "audible.webm"].map(|name| folder.path().join(name));
            let targets = outputs.iter().zip(&paths).map(|(&output, path)| (output, path.to_str().unwrap())).collect::<Vec<_>>();
            let (_, stages) = block_on(export_av1_fanout(&leader, &targets, &mut |p| {
                if block_mirror && p.done == 0 {
                    // The mirror passed planning but cannot open its private file.
                    fs::create_dir_all(&paths[1]).unwrap();
                }
                true
            }))
            .unwrap();
            let expected = if block_mirror { 1 } else { outputs.len() };
            assert_eq!(stages.len(), expected);
            for (i, stage) in stages.into_iter().enumerate() {
                stage.publish_for(&job((&source, id), &reads, &settings, outputs[i], &paths[i])).unwrap();
            }
            assert!(master.is_file());
            if block_mirror {
                assert!(paths[1].is_dir() && !paths[2].exists());
            }
            assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 1 + expected + usize::from(block_mirror));
            (reads.frames.load(Ordering::Relaxed), fs::read(&paths[0]).unwrap())
        };
        let all = [&silent, &mp4, &audible];
        let (baseline, prefix) = run(&all[..1], false);
        let (complete, _) = run(&all, false);
        assert!(complete > baseline);
        let (blocked, first) = run(&all, true);
        assert_eq!(blocked, baseline);
        assert!(first == prefix);
    });
}

#[test]
fn staged_queue_slot_rejects_independent_graph_clock_and_delivery_mutations() {
    let dir = tempfile::tempdir().unwrap();
    let (project, id) = project(None);
    let pool = MediaPool::new();
    // Capture the input recipe, not the depth-overridden rendering clone.
    let settings = RenderSettings { color_depth: ColorDepth::Bpc16, ..Default::default() };
    let mp4 = OutputModule::for_format(OutputFormat::Av1);
    let web = webm(&mp4);
    let master = dir.path().join("master.mp4");
    let path = dir.path().join("pending.webm");
    let mut leader = job((&project, id), &pool, &settings, &mp4, &master);
    // A derivative job may have inherited a snapshot belonging to another graph.
    let mut stale = project.clone();
    stale.comp_mut(id).unwrap().background = [0.9, 0.0, 0.0];
    let stale = Arc::new(stale);
    leader.options.project_snapshot = Some(&stale);
    let targets = [(&web, path.to_str().unwrap())];
    let (_, mut stages) = block_on(export_av1_fanout(&leader, &targets, &mut |_| true)).unwrap();
    let stage = stages.pop().unwrap();
    let accepts = |p: &Project, s: &RenderSettings, om: &OutputModule| stage.matches_slot(&job((p, id), &pool, s, om, &path));
    assert!(accepts(&project.clone(), &settings, &web));
    assert!(!accepts(&stale, &settings, &web));
    // Change only one input at a time. Some adjacent ticks still yield
    // exactly the same number of frames and the same destination size.
    for i in 1..=32 {
        let mut graph = project.clone();
        graph.comp_mut(id).unwrap().background[0] = i as f32 / 64.0;
        assert!(!accepts(&graph, &settings, &web));
        let mut graph = project.clone();
        graph.comp_mut(id).unwrap().layers[0].in_point = Tick(i);
        assert!(!accepts(&graph, &settings, &web));
        let mut graph = project.clone();
        graph.comp_mut(id).unwrap().work_area.0 = Tick(i);
        assert!(!accepts(&graph, &settings, &web));
        let rate = RenderSettings { frame_rate: Some(FrameRate::new(11 + i, 1)), ..settings.clone() };
        assert!(!accepts(&project, &rate, &web));
        let trim = RenderSettings { time_span: TimeSpan::Custom { start: Tick(i), end: project.comp(id).unwrap().duration }, ..settings.clone() };
        assert!(!accepts(&project, &trim, &web));
        let scale = RenderSettings { resolution: i as f64 / 64.0, ..settings.clone() };
        assert!(!accepts(&project, &scale, &web));
        let opus = OutputModule { opus_bitrate_kbps: web.opus_bitrate_kbps + i as u32, ..web.clone() };
        assert!(!accepts(&project, &settings, &opus));
        let video = OutputModule { bitrate_kbps: web.bitrate_kbps + i as u32, ..web.clone() };
        assert!(!accepts(&project, &settings, &video));
    }
    let mut slot = job((&project, id), &pool, &settings, &web, &path);
    slot.comp = ItemId(id.0 + 1);
    assert!(!stage.matches_slot(&slot));
    slot.comp = id;
    slot.nested_switches = false;
    assert!(!stage.matches_slot(&slot));
    slot.nested_switches = true;
    slot.options.strict_footage = false;
    assert!(!stage.matches_slot(&slot));
    let changed = job((&stale, id), &pool, &settings, &web, &path);
    assert!(stage.publish_for(&changed).is_err());
    assert!(master.exists() && !path.exists());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn continuous_mp4_mirrors_share_aac_and_one_provider_negotiation() {
    use effectcraft_export::{HardwareJob, HardwareRefusal, HardwareRequest, HardwareVideo, export_mp4_copies};

    struct Busy(AtomicUsize);
    impl HardwareVideo for Busy {
        fn open<'a>(&'a self, _: &HardwareRequest, _: Option<&'a AtomicBool>) -> Result<Box<dyn HardwareJob + 'a>, HardwareRefusal> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Err(HardwareRefusal::Declined("mirror test busy".into()))
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let tone = dir.path().join("audio.wav");
    write_tone(&tone, 1.2);
    let (source, id) = project(Some(&tone));
    let rate = FrameRate::FPS_29_97;
    let settings = RenderSettings {
        frame_rate: Some(rate),
        time_span: TimeSpan::Custom { start: rate.tick_of(1), end: rate.tick_of(8) + Tick::from_units(17, 44_100) },
        ..Default::default()
    };
    for format in [OutputFormat::H264, OutputFormat::Hevc] {
        let module = OutputModule { audio: AudioOutput::On, audio_sample_rate: 44_100, ..OutputModule::for_format(format) };
        let copy = OutputModule { name: "Archive".into(), output: "archive.mp4".into(), ..module.clone() };
        let changed = OutputModule { audio_sample_rate: 48_000, ..copy.clone() };
        let counted = Reads::default();
        let solo = dir.path().join(format!("{format:?}-solo.mp4"));
        let reference = export(&job((&source, id), &counted, &settings, &module, &solo), &mut |_| true).unwrap();
        let mixed = counted.frames.swap(0, Ordering::Relaxed);
        assert!(mixed > 0);
        let provider = Busy(AtomicUsize::new(0));
        let path = dir.path().join(format!("{format:?}-leader.mp4"));
        let mut leader = job((&source, id), &counted, &settings, &module, &path);
        leader.options.hardware = Some(&provider);
        let paths = ["first", "second", "different", "later"].map(|name| dir.path().join(format!("{format:?}-{name}.mp4")));
        let targets = [&copy, &copy, &changed, &copy].into_iter().zip(&paths).map(|(om, p)| (om, p.to_str().unwrap())).collect::<Vec<_>>();
        let start = std::time::Instant::now();
        let (report, stages) = block_on(export_mp4_copies(&leader, &targets, &mut |_| true)).unwrap();
        assert_eq!(provider.0.load(Ordering::Relaxed), 1);
        assert!(report.timing.encoder.contains("mirror test busy"));
        assert_eq!(stages.len(), 2);
        assert!(paths.iter().all(|p| !p.exists()));
        for (stage, target) in stages.into_iter().zip(&paths) {
            let receipt = stage.publish_for(&job((&source, id), &counted, &settings, &copy, target)).unwrap();
            assert!(receipt.audio && receipt.bytes == report.bytes && receipt.frames == reference.frames);
        }
        let elapsed = start.elapsed();
        assert_eq!(counted.frames.load(Ordering::Relaxed), mixed);
        let bytes = fs::read(path).unwrap();
        assert!(bytes == fs::read(solo).unwrap());
        for file in &paths[..2] {
            assert!(fs::read(file).unwrap() == bytes);
        }
        assert!(!paths[2].exists() && !paths[3].exists());
        eprintln!("{format:?} one export {:?}s, three deliveries with provider refusal and publication {elapsed:?}", reference.timing.wall_seconds);
    }
}
