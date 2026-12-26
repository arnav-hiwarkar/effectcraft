use std::fs::File;
use std::time::Duration;

use craft_media::isobmff::{TrackKind, open};
use effectcraft_project::{Comp, ItemId, ItemKind, LayerSource, Project, Solid, build};
use effectcraft_render::{NoFootage, passes::block_on};
use effectcraft_time::FrameRate;

use super::WINDOW;
use crate::frontier::{Cancellation, Event, HeldPreview, Outcome, Pass, Publication, Status, export_adaptive_async, export_held_async};
use crate::render_queue::{AudioOutput, Channels, OutputFormat, OutputModule, RenderSettings, TimeSpan};
use crate::{Job, JobOptions, Report};

const RATE: FrameRate = FrameRate::FPS_29_97;
const COST: Duration = Duration::from_secs(1);

fn scene(on: i64, off: i64) -> (Project, ItemId) {
    let mut project = Project::default();
    let mut comp = Comp::new(129, 97, RATE, RATE.tick_of(165));
    comp.work_area = (RATE.tick_of(15), comp.duration);
    let solid = Solid { color: [1.0, 0.0, 0.0], width: 32, height: 32, pixel_aspect: 1.0 };
    let item = project.add_item("Card", Default::default(), None, ItemKind::Solid(solid));
    let mut layer = build::layer(&mut project, &comp, "Card", LayerSource::Solid { item }, (32, 32), None);
    (layer.in_point, layer.out_point) = (RATE.tick_of(on), RATE.tick_of(off));
    comp.layers.push(layer);
    let id = project.add_item("Movie", Default::default(), None, ItemKind::Comp(comp.into()));
    (project, id)
}

fn pass<'a>(scene: &'a (Project, ItemId), settings: &'a RenderSettings, output: &'a OutputModule, path: &'a str) -> Pass<'a> {
    let job = Job {
        project: &scene.0,
        comp: scene.1,
        settings,
        output,
        path,
        footage: &NoFootage,
        expr: None,
        accel: None,
        sink: None,
        nested_switches: true,
        options: JobOptions { strict_footage: true, ..Default::default() },
    };
    Pass { job, estimate: COST }
}

#[test]
fn compact_movie_expands_to_every_original_rgb_sample_and_its_duration() {
    let dir = tempfile::tempdir().unwrap();
    let [preview, target] = ["held.mov", "full.mov"].map(|name| dir.path().join(name).to_string_lossy().into_owned());
    let scene = scene(75, 105);
    let output = OutputModule::for_format(OutputFormat::Uncompressed);
    let settings = RenderSettings::default();
    let offer = HeldPreview { path: &preview, min_stride: 10, estimate: COST };
    let delivery = pass(&scene, &settings, &output, &target);
    let result = block_on(export_held_async(offer, delivery, WINDOW, &Cancellation::default(), &mut |_| true));
    assert!(result.delivery_fulfilled(), "{result:?}");
    let small = File::open(preview).unwrap();
    let full = File::open(target).unwrap();
    let (a, b) = (open(&small).unwrap(), open(&full).unwrap());
    let (x, y) = (&a.tracks[0], &b.tracks[0]);
    assert_eq!((x.width, x.height), (y.width, y.height));
    assert!(x.samples.len() * 10 <= y.samples.len());
    assert_eq!(a.duration * u64::from(b.timescale), b.duration * u64::from(a.timescale));
    let stride = y.samples.len() / x.samples.len();
    let mut changes = 0;
    let mut last = None;
    for (i, sample) in y.samples.iter().enumerate() {
        let held = &x.samples[i / stride];
        let at = sample.pts * i64::from(x.timescale);
        assert!((held.pts * i64::from(y.timescale)..(held.pts + i64::from(held.duration)) * i64::from(y.timescale)).contains(&at));
        let rgb = b.read_sample(&full, 0, i).unwrap();
        assert_eq!(a.read_sample(&small, 0, i / stride).unwrap(), rgb);
        changes += usize::from(last.as_ref().is_some_and(|p| p != &rgb));
        last = Some(rgb);
    }
    assert!(changes >= 2);
}

#[test]
fn off_grid_cut_at_a_batch_seam_and_single_frame_pulse_prevent_compaction() {
    for scene in [scene(15 + 64, 165), scene(75, 76)] {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("delivery.mov");
        let preview = dir.path().join("preview.mov");
        let settings = RenderSettings::default();
        let output = OutputModule::for_format(OutputFormat::Uncompressed);
        let mut delivery = pass(&scene, &settings, &output, target.to_str().unwrap());
        delivery.estimate = Duration::MAX;
        let offer = HeldPreview { path: preview.to_str().unwrap(), min_stride: 10, estimate: COST };
        let result = block_on(export_held_async(offer, delivery, WINDOW, &Cancellation::default(), &mut |_| true));
        assert!(matches!(result.status, Status::NotAdmitted { .. }));
        assert!(result.published.is_empty() && !preview.exists() && !target.exists());
    }
}

#[test]
fn cancellation_at_delivery_drain_preserves_a_complete_alpha_and_sound_preview() {
    let dir = tempfile::tempdir().unwrap();
    let [small, middle, target] = ["small.mov", "middle.mov", "delivery.mov"].map(|name| dir.path().join(name).to_string_lossy().into_owned());
    let scene = scene(75, 76);
    let settings = RenderSettings { time_span: TimeSpan::Custom { start: RATE.tick_of(74), end: RATE.tick_of(77) }, ..Default::default() };
    let output = OutputModule { format: OutputFormat::Uncompressed, channels: Channels::Rgba, audio: AudioOutput::On, ..Default::default() };
    let delivery = pass(&scene, &settings, &output, &target);
    let result = block_on(export_adaptive_async(&[&small, &middle], COST, delivery, WINDOW, &Cancellation::default(), &mut |event| {
        !matches!(event, Event::Progress { index: 2, progress } if progress.done == progress.total)
    }));
    assert!(matches!(result.status, Status::Cancelled), "{result:?}");
    assert!(matches!(result.published.as_slice(), [p] if p.report.path == small));
    assert!(std::fs::metadata(middle).is_err() && std::fs::metadata(target).is_err());
    let file = File::open(small).unwrap();
    let movie = open(&file).unwrap();
    let video = movie.tracks.iter().find(|t| t.kind == TrackKind::Video).unwrap();
    let audio = movie.tracks.iter().find(|t| t.kind == TrackKind::Audio).unwrap();
    assert!(!audio.samples.is_empty());
    assert_eq!(video.samples.len() as u64, settings.frame_count(scene.0.comp(scene.1).unwrap()));
    assert!(video.samples.iter().all(|s| s.size == 4 * video.width * video.height));
}

#[test]
fn preflight_checks_even_the_names_a_large_budget_would_skip() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("delivery.mov");
    let small = dir.path().join("preview.mov");
    let scene = scene(75, 76);
    let output = OutputModule::for_format(OutputFormat::Uncompressed);
    let settings = RenderSettings::default();
    let delivery = pass(&scene, &settings, &output, target.to_str().unwrap());
    let paths = [small.to_str().unwrap(), target.to_str().unwrap()];
    let result = block_on(export_adaptive_async(&paths, COST, delivery, WINDOW, &Cancellation::default(), &mut |_| true));
    assert!(matches!(result.status, Status::Invalid { .. }));
    assert!(!small.exists() && !target.exists());
}

#[test]
fn late_link_does_not_displace_the_movie_available_at_the_deadline() {
    let receipt = |index, elapsed| Publication { index, elapsed, report: Report::default(), shared_frames: 0, observations: Vec::new() };
    let published = vec![receipt(0, WINDOW / 2), receipt(1, WINDOW)];
    let outcome = Outcome { status: Status::Deadline, delivery_index: 1, published, elapsed: WINDOW, deadline_missed: true };
    assert!(outcome.available_before(WINDOW / 2).is_none());
    assert!(outcome.available_before(WINDOW).unwrap().index < outcome.frontier().unwrap().index);
    assert!(!outcome.delivery_fulfilled());
}
