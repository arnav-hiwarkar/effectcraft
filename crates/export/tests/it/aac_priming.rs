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
/// Source frames of the clicks, off the 1024-frame AAC grid.
const CLICKS: [usize; 2] = [4_801, 30_011];
/// Half the window searched for each click: more than the largest priming an AAC decoder assumes.
const REACH: usize = 2_400;

/// One second of 16-bit stereo silence with a click on both channels at each of [`CLICKS`].
fn write_clicks(path: &Path) {
    let mut data = vec![0u8; RATE as usize * 4];
    for &c in &CLICKS {
        let s = (0.9 * f32::from(i16::MAX)) as i16;
        data[c * 4..c * 4 + 2].copy_from_slice(&s.to_le_bytes());
        data[c * 4 + 2..c * 4 + 4].copy_from_slice(&s.to_le_bytes());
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

/// The frame of the loudest left sample within [`REACH`] of `around`, in interleaved stereo.
fn peak(stereo: &[f32], around: usize) -> usize {
    let frames = stereo.len() / 2;
    (around.saturating_sub(REACH)..(around + REACH).min(frames)).max_by(|&a, &b| stereo[a * 2].abs().total_cmp(&stereo[b * 2].abs())).expect("click window")
}

#[test]
fn aac_movie_audio_starts_on_the_source_sample() {
    let d = out_dir("aac-priming");
    let wav = d.join("clicks.wav");
    write_clicks(&wav);
    let (p, cid) = project(Some(&wav));
    let pool = MediaPool::new();
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let om = OutputModule { audio: AudioOutput::On, audio_sample_rate: RATE, audio_channels: 2, ..OutputModule::for_format(OutputFormat::H264) };
    let path = d.join("clicks.mp4");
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

    let bytes = std::fs::read(&path).expect("read export");
    let file = craft_media::isobmff::open(bytes.as_slice()).expect("parse export");
    let track = file.tracks.iter().find(|t| &t.handler.0 == b"soun").expect("audio track");
    let [edit] = track.edits.as_slice() else { panic!("one audio edit, got {:?}", track.edits) };
    assert!(edit.media_time > 0, "the edit cuts the encoder's priming: {edit:?}");

    let footage = effectcraft_media::probe(&path).expect("probe export");
    let decoded = MediaPool::new().audio_samples(&footage, Tick(0), RATE as usize, RATE);
    let native: Vec<usize> = CLICKS.iter().map(|&c| peak(&decoded, c)).collect();
    eprintln!("aac priming: edit {edit:?}, clicks {CLICKS:?}, native decoder peaks {native:?}");

    if let Some(dir) = std::env::var_os("EFFECTCRAFT_M10_OUT").filter(|v| !v.is_empty()) {
        let dir = Path::new(&dir);
        std::fs::create_dir_all(dir).expect("mkdir M10 out");
        std::fs::copy(&path, dir.join("clicks.mp4")).expect("copy export");
        let json = format!(
            "{{\"rate\":{RATE},\"clicks\":{CLICKS:?},\"edit_media_time\":{},\"native_peaks\":{native:?},\"roll_groups\":{}}}\n",
            edit.media_time,
            track.sample_groups.iter().filter(|g| &g.grouping_type.0 == b"roll").count()
        );
        std::fs::write(dir.join("expected.json"), json).expect("write expected.json");
    }
    assert_eq!(native, CLICKS, "our decoder hears each click on its source sample");
}
