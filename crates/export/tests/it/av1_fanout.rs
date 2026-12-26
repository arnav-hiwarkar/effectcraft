//! Compare complete deliveries, including the independent AAC and Opus tails.

use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use effectcraft_export::render_queue::{
    AudioOutput, CodecProfile, ColorDepth, OpusApplication, OutputFormat, OutputModule, RateControlMode, RenderSettings, TimeSpan, WebmVideoCodec,
};
use effectcraft_export::{ExportError, Job, JobOptions, export, export_av1_fanout};
use effectcraft_media::MediaPool;
use effectcraft_project::{ItemId, Project};
use effectcraft_render::passes::block_on;
use effectcraft_time::FrameRate;

use crate::support::{project, write_tone};

fn job<'a>(source: (&'a Project, ItemId), pool: &'a MediaPool, settings: &'a RenderSettings, output: &'a OutputModule, path: &'a Path) -> Job<'a> {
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
