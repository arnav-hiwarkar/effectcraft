//! An MP4 export's AAC audio starts on the source's first sample: the track's edit cuts the
//! encoder's priming. With `EFFECTCRAFT_M10_OUT` set, the export and the source positions of its
//! clicks are also written there, for decoding by AVFoundation and ffmpeg (fork cell M10).

use std::path::Path;

use effectcraft_export::render_queue::{AudioOutput, OutputFormat, OutputModule, RenderSettings, TimeSpan};
use effectcraft_export::{Job, export};
use effectcraft_media::MediaPool;
use effectcraft_time::Tick;

use crate::support::{out_dir, project};

const RATE: u32 = 48_000;
// Keep the channels' clicks in separate windows so a swap cannot match either channel.
const LEFT_CLICKS: [usize; 2] = [4_801, 30_011];
const RIGHT_CLICKS: [usize; 2] = [12_013, 37_223];
/// Half the window searched for each click: more than the largest priming an AAC decoder assumes.
const REACH: usize = 2_400;
// Match M10's detection floor to distinguish a decoded click from codec noise.
const MIN_CLICK: f32 = 0.2;

fn write_clicks(path: &Path) {
    let mut data = vec![0u8; RATE as usize * 4];
    let click = ((0.9 * f32::from(i16::MAX)) as i16).to_le_bytes();
    for (channel, clicks) in [LEFT_CLICKS, RIGHT_CLICKS].into_iter().enumerate() {
        for frame in clicks {
            let offset = frame * 4 + channel * 2;
            data[offset..offset + 2].copy_from_slice(&click);
        }
    }
    let mut w = b"RIFF".to_vec();
    w.extend((36 + data.len() as u32).to_le_bytes());
    w.extend(b"WAVEfmt ");
    w.extend(16u32.to_le_bytes());
    w.extend(1u16.to_le_bytes());
    w.extend(2u16.to_le_bytes());
    w.extend(RATE.to_le_bytes());
    w.extend((RATE * 4).to_le_bytes());
    w.extend(4u16.to_le_bytes());
    w.extend(16u16.to_le_bytes());
    w.extend(b"data");
    w.extend((data.len() as u32).to_le_bytes());
    w.extend(data);
    std::fs::write(path, w).expect("write wav");
}

fn peak(stereo: &[f32], channel: usize, around: usize) -> usize {
    let frames = stereo.len() / 2;
    let level = |frame: usize| stereo[frame * 2 + channel].abs();
    (around.saturating_sub(REACH)..(around + REACH).min(frames)).max_by(|&a, &b| level(a).total_cmp(&level(b))).expect("click window")
}

/// Exports the clicks project as `fmt` to `path` and returns the file's audio track.
fn export_audio_track(fmt: OutputFormat, path: &Path) -> craft_media::isobmff::Track {
    let wav = path.with_extension("wav");
    write_clicks(&wav);
    let (p, cid) = project(Some(&wav));
    let pool = MediaPool::new();
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let om = OutputModule { audio: AudioOutput::On, audio_sample_rate: RATE, audio_channels: 2, ..OutputModule::for_format(fmt) };
    let path_str = path.to_string_lossy();
    let job = Job {
        project: &p,
        footage: &pool,
        expr: None,
        accel: None,
        comp: cid,
        settings: &settings,
        output: &om,
        path: &path_str,
        sink: None,
        options: Default::default(),
        nested_switches: true,
    };
    assert!(export(&job, &mut |_| true).expect("export").audio);
    let bytes = std::fs::read(path).expect("read export");
    let file = craft_media::isobmff::open(bytes.as_slice()).expect("parse export");
    file.tracks.into_iter().find(|t| &t.handler.0 == b"soun").expect("audio track")
}

/// The `roll` group is AAC's: PCM samples decode alone.
#[test]
fn pcm_movie_audio_has_no_roll_group() {
    let track = export_audio_track(OutputFormat::ProRes, &out_dir("pcm-no-roll").join("clicks.mov"));
    assert!(track.sample_groups.is_empty(), "{:?}", track.sample_groups);
}

#[test]
fn aac_movie_audio_starts_on_the_source_sample() {
    let path = out_dir("aac-priming").join("clicks.mp4");
    let track = export_audio_track(OutputFormat::H264, &path);
    let [edit] = track.edits.as_slice() else { panic!("one audio edit, got {:?}", track.edits) };
    assert!(edit.media_time > 0, "the edit cuts the encoder's priming: {edit:?}");
    let [roll] = track.sample_groups.as_slice() else { panic!("one sample group, got {:?}", track.sample_groups) };
    assert_eq!((&roll.grouping_type.0, roll.descriptions.as_slice()), (b"roll", [(-1i16).to_be_bytes().to_vec()].as_slice()), "AAC rolls back one frame");
    assert!(roll.runs.iter().all(|&(_, description)| description == 1), "{:?}", roll.runs);
    assert_eq!(roll.runs.iter().map(|&(n, _)| n as usize).sum::<usize>(), track.samples.len(), "every AAC frame is in the group");

    let footage = effectcraft_media::probe(&path).expect("probe export");
    let decoded = MediaPool::new().audio_samples(&footage, Tick(0), RATE as usize, RATE);
    let native_left = LEFT_CLICKS.map(|frame| peak(&decoded, 0, frame));
    let native_right = RIGHT_CLICKS.map(|frame| peak(&decoded, 1, frame));
    eprintln!("aac priming: edit {edit:?}, native decoder peaks left {native_left:?}, right {native_right:?}");

    // The M10 oracle reads the left channel and expects flat arrays of frames.
    if let Some(dir) = std::env::var_os("EFFECTCRAFT_M10_OUT").filter(|v| !v.is_empty()) {
        let dir = Path::new(&dir);
        std::fs::create_dir_all(dir).expect("mkdir M10 out");
        std::fs::copy(&path, dir.join("clicks.mp4")).expect("copy export");
        let json = format!(
            "{{\"rate\":{RATE},\"clicks\":{LEFT_CLICKS:?},\"edit_media_time\":{},\"native_peaks\":{native_left:?},\"roll_groups\":{}}}\n",
            edit.media_time,
            track.sample_groups.iter().filter(|g| &g.grouping_type.0 == b"roll").count()
        );
        std::fs::write(dir.join("expected.json"), json).expect("write expected.json");
    }
    for (channel, peaks) in [native_left, native_right].into_iter().enumerate() {
        for frame in peaks {
            let amplitude = decoded[frame * 2 + channel].abs();
            assert!(amplitude.is_finite() && amplitude >= MIN_CLICK, "missing click on channel {channel}: peak {amplitude} at frame {frame}");
        }
    }
    assert_eq!(native_left, LEFT_CLICKS, "left clicks land on their source frames");
    assert_eq!(native_right, RIGHT_CLICKS, "right clicks land on their source frames");
}
