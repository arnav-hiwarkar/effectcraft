use super::*;
use crate::render_queue::OutputModule;
use effectcraft_color::Label;
use effectcraft_project::{Comp, ItemKind, Project};
use effectcraft_time::FrameRate;

#[test]
fn unknown_power_never_grants_permission_and_battery_requires_an_explicit_grant() {
    let mut state = Conditions { idle: true, ..Default::default() };
    assert!(!state.permits(true));
    state.power = Power::Battery;
    assert!(!state.permits(false));
    assert!(state.permits(true));
    state.idle = false;
    assert!(!state.permits(true));
}

// Private spools deliberately share a single process slot.
static IDLE: Mutex<()> = Mutex::new(());

#[test]
fn only_a_current_matching_group_survives_the_handoff_to_the_movie_writer() {
    let _idle = IDLE.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("movie.mp4");
    let mut project = Project::default();
    let rate = FrameRate::FPS_25;
    let comp = Comp::new(64, 48, rate, rate.tick_of(5));
    let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let job = |output| Job {
        project: &project,
        footage: &effectcraft_render::NoFootage,
        expr: None,
        accel: None,
        comp: id,
        settings: &settings,
        output,
        path: path.to_str().unwrap(),
        sink: None,
        nested_switches: true,
        options: JobOptions { strict_footage: true, ..Default::default() },
    };
    let mut output = OutputModule::for_format(OutputFormat::Hevc);
    output.codec.rate_control = RateControlMode::Quality;
    output.keyframe_interval = 3;
    output.audio = AudioOutput::Off;
    let mut rated = output.clone();
    rated.keyframe_interval = 1;
    rated.codec.rate_control = RateControlMode::Bitrate;
    let mut changed = output.clone();
    changed.codec.quality = if output.codec.quality == 1 { 100 } else { 1 };

    let revision = Revision { clock: Arc::new(AtomicU64::new(1)), expected: 1 };
    let mut worker = Speculator::default();
    // Inject an isolated grant so concurrent foreground tests cannot preempt us.
    static POOL: Pool = Pool::new(usize::MAX);
    let warm = |worker: &mut Speculator, job: Job<'_>, start| worker.try_prepare(&job, start, 1, revision.clone(), &POOL, |_| true).unwrap();
    assert!(!warm(&mut worker, job(&rated), 0));
    assert!(!warm(&mut worker, job(&output), 1));
    assert!(warm(&mut worker, job(&output), 3));
    assert!(!path.exists());
    let report = worker.export(job(&output), &mut |_| true).unwrap();
    assert!(report.timing.reused_frames > 0 && report.timing.reused_frames < report.frames);
    assert_eq!(worker.receipt().replayed_frames, report.timing.reused_frames);
    let delivered = std::fs::read(&path).unwrap();

    assert!(warm(&mut worker, job(&output), 3));
    let result = worker.export(job(&output), &mut |p| p.done < p.total);
    assert!(matches!(result, Err(ExportError::Cancelled)));
    assert_eq!(std::fs::read(&path).unwrap(), delivered);
    assert!(worker.receipt().wasted_frames > 0);

    assert!(warm(&mut worker, job(&output), 3));
    let miss = worker.export(job(&changed), &mut |_| true).unwrap();
    assert_eq!(miss.timing.reused_frames, 0);
    assert!(warm(&mut worker, job(&output), 3));
    revision.clock.fetch_add(1, Ordering::Release);
    let stale = worker.export(job(&output), &mut |_| true).unwrap();
    assert_eq!(stale.timing.reused_frames, 0);
    assert!(!warm(&mut worker, job(&output), 3));
    assert!(worker.receipt().misses > worker.receipt().hits);

    let next = Revision { clock: revision.clock.clone(), expected: revision.clock.load(Ordering::Acquire) };
    assert!(worker.try_prepare(&job(&output), 3, 1, next, &POOL, |_| true).unwrap());
    let before = std::fs::read(&path).unwrap();
    let late = worker.export(job(&output), &mut |p| {
        if p.done == p.total {
            revision.clock.fetch_add(1, Ordering::Release);
        }
        true
    });
    assert!(matches!(late, Err(ExportError::Cancelled)));
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn lookahead_keeps_verified_groups_and_excludes_a_write_interrupted_before_handoff() {
    let _idle = IDLE.lock().unwrap();
    static POOL: Pool = Pool::new(MOVIE as usize);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("groups.mp4");
    let rate = FrameRate::FPS_25;
    let mut project = Project::default();
    let comp = Comp::new(64, 48, rate, rate.tick_of(5));
    let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let mut output = OutputModule::for_format(OutputFormat::Hevc);
    output.codec.rate_control = RateControlMode::Quality;
    output.keyframe_interval = 3;
    output.audio = AudioOutput::Off;
    let job = || Job {
        project: &project,
        footage: &effectcraft_render::NoFootage,
        expr: None,
        accel: None,
        comp: id,
        settings: &settings,
        output: &output,
        path: path.to_str().unwrap(),
        sink: None,
        nested_switches: true,
        options: JobOptions { strict_footage: true, ..Default::default() },
    };
    let revision = Revision { clock: Arc::new(AtomicU64::new(1)), expected: 1 };
    let mut worker = Speculator::default();
    let held = POOL.acquire(&[(Stage::Write, 1)], usize::MAX).unwrap();
    assert!(!worker.try_prepare(&job(), 0, 2, revision.clone(), &POOL, |_| true).unwrap());
    assert_eq!(POOL.receipt().live, held.bytes(Stage::Write));
    drop(held);

    // Even with static pictures the short tail has a different action.
    // Withdraw permission as soon as both entries reach the private index.
    let mut interrupted = false;
    let grant = |_| {
        let cache = SLOT.lock().unwrap().as_ref().and_then(|(owner, _)| owner.upgrade());
        interrupted |= cache.is_some_and(|c| c.keys(effectcraft_render::disk_cache::Kind::Encoded).len() > 1);
        !interrupted
    };
    assert!(worker.try_prepare(&job(), 0, 2, revision.clone(), &POOL, grant).unwrap());
    assert!(interrupted && !path.exists());
    assert_eq!(POOL.receipt().live, 0);
    let partial = worker.export(job(), &mut |_| true).unwrap();
    assert_eq!(partial.timing.reused_frames, u64::from(output.keyframe_interval));
    assert!(partial.timing.reused_frames < partial.frames);

    let prior = worker.receipt();
    assert!(worker.try_prepare(&job(), 0, 2, revision, &POOL, |_| true).unwrap());
    let full = worker.export(job(), &mut |_| true).unwrap();
    assert_eq!(full.timing.reused_frames, full.frames);
    assert!(full.timing.reused_frames > partial.timing.reused_frames);
    assert_eq!(worker.receipt().wasted_frames, prior.wasted_frames);
    assert_eq!(POOL.receipt().live, 0);
}
