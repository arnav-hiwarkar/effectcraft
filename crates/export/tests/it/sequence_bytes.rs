//! Byte stability across render batch sizes, using the animated movie fixture.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use effectcraft_export::render_queue::{OutputFormat, OutputModule, RenderSettings, TimeSpan, sequence_path};
use effectcraft_export::{Job, export};
use effectcraft_render::NoFootage;
use rayon::ThreadPoolBuilder;

use crate::movie_bytes::{export_bytes, project};

fn in_pool<T: Send>(threads: usize, render: impl FnOnce() -> T + Send) -> T {
    ThreadPoolBuilder::new().num_threads(threads).build().expect("export pool").install(render)
}

fn check_pin(bytes: impl Iterator<Item = u8>, expected: u64) {
    let hash = bytes.fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3));
    assert_eq!(hash, expected, "FNV-1a pin");
}

fn check_movie(format: OutputFormat, path: &str, expected: u64) {
    let two = in_pool(2, || export_bytes(format, path));
    let eight = in_pool(8, || export_bytes(format, path));
    assert!(!two.is_empty(), "{format:?} produced no bytes");
    assert!(two == eight, "{format:?} bytes differ between thread pools");
    check_pin(two.into_iter(), expected);
}

#[test]
fn gif_bytes_are_pinned() {
    check_movie(OutputFormat::Gif, "/out/pinned.gif", 2_942_156_354_614_862_540);
}

#[test]
fn uncompressed_mov_bytes_are_pinned() {
    // The shared fixture has no audio layers.
    check_movie(OutputFormat::Uncompressed, "/out/pinned.mov", 8_913_380_015_273_706_752);
}

fn targa_frames() -> Vec<Vec<u8>> {
    let (project, comp) = project();
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let output = OutputModule::for_format(OutputFormat::TargaSequence);
    let path = "/out/pinned_[#####].tga";
    let files = Arc::new(Mutex::new(BTreeMap::new()));
    let captured = Arc::clone(&files);
    let sink = move |path: &str, bytes: Vec<u8>| {
        assert!(!bytes.is_empty(), "{path} produced no bytes");
        assert!(captured.lock().unwrap().insert(path.to_owned(), bytes).is_none(), "repeated frame {path}");
    };
    let job = Job {
        project: &project,
        footage: &NoFootage,
        expr: None,
        accel: None,
        comp,
        settings: &settings,
        output: &output,
        path,
        sink: Some(&sink),
        options: Default::default(),
        nested_switches: true,
    };
    let report = export(&job, &mut |_| true).expect("Targa export");
    let mut files = files.lock().unwrap();
    assert_eq!(report.frames, 60);
    assert_eq!(files.len() as u64, report.frames);
    (0..60).map(|frame| files.remove(&sequence_path(path, frame)).expect("numbered Targa frame")).collect()
}

#[test]
fn targa_sequence_bytes_are_pinned() {
    let two = in_pool(2, targa_frames);
    let eight = in_pool(8, targa_frames);
    for (frame, (a, b)) in two.iter().zip(&eight).enumerate() {
        assert!(a == b, "Targa frame {frame} bytes differ between thread pools");
    }
    check_pin(two.into_iter().flatten(), 15_408_350_431_234_261_325);
}
