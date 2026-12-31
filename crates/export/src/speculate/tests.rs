use super::*;
use crate::render_queue::OutputModule;
use effectcraft_color::Label;
use effectcraft_project::{Comp, ItemKind, Project};
use effectcraft_time::FrameRate;
use std::sync::atomic::AtomicU64;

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
    let warm = |worker: &mut Speculator, job: Job<'_>, start| worker.try_prepare(&job, start, Plan::ONE, revision.clone(), &POOL, |_| true).unwrap();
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

    // Same revision, range and quality. Neither change can use the sealed
    // tail, and a fresh export must not keep its private cache alive.
    let mut av1 = output.clone();
    av1.format = OutputFormat::Av1;
    let mut main10 = output.clone();
    main10.codec.profile = CodecProfile::Main10;
    for incompatible in [&av1, &main10] {
        assert!(warm(&mut worker, job(&output), 3));
        let stale = Arc::downgrade(&worker.ready.as_ref().unwrap().spool.cache);
        let before = worker.receipt();
        let mut progressed = false;
        let fresh = worker
            .export(job(incompatible), &mut |_| {
                progressed = true;
                assert!(stale.upgrade().is_none());
                true
            })
            .unwrap();
        assert!(progressed);
        assert_eq!(fresh.timing.reused_frames, 0);
        assert_eq!(worker.receipt().misses, before.misses + 1);
        assert_eq!(worker.receipt().wasted_frames - before.wasted_frames, report.timing.reused_frames);
    }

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
    assert!(worker.try_prepare(&job(&output), 3, Plan::ONE, next, &POOL, |_| true).unwrap());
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
fn trimming_the_only_recorded_occurrence_keeps_an_identical_later_group() {
    let _idle = IDLE.lock().unwrap();
    static POOL: Pool = Pool::new(usize::MAX);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("repeated.mp4");
    let rate = FrameRate::FPS_25;
    let mut project = Project::default();
    let comp = Comp::new(64, 48, rate, rate.tick_of(36));
    let id = project.add_item("Hold", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    let mut output = OutputModule::for_format(OutputFormat::Hevc);
    output.codec.rate_control = RateControlMode::Quality;
    output.keyframe_interval = 3;
    output.audio = AudioOutput::Off;
    let full = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let tail = RenderSettings { time_span: TimeSpan::Custom { start: rate.tick_of(3), end: rate.tick_of(36) }, ..full.clone() };
    let job = |settings| Job {
        project: &project,
        footage: &effectcraft_render::NoFootage,
        expr: None,
        accel: None,
        comp: id,
        settings,
        output: &output,
        path: path.to_str().unwrap(),
        sink: None,
        nested_switches: true,
        options: JobOptions { strict_footage: true, ..Default::default() },
    };
    let cold = crate::export(&job(&tail), &mut |_| true).unwrap();
    let reference = std::fs::read(&path).unwrap();
    let revision = Revision { clock: Arc::new(AtomicU64::new(1)), expected: 1 };
    let mut worker = Speculator::default();
    assert!(worker.try_prepare(&job(&full), 0, Plan::ahead(12), revision, &POOL, |_| true).unwrap());
    assert_eq!(worker.receipt().prepared, 1);
    assert!(cold.frames > 10 * u64::from(output.keyframe_interval));
    let linked = worker.export(job(&tail), &mut |_| true).unwrap();
    assert_eq!(linked.timing.reused_frames, cold.frames);
    assert_eq!(worker.receipt().wasted_frames, 0);
    assert_eq!(worker.receipt().last_sealed_frames, u64::from(output.keyframe_interval));
    assert_eq!(worker.receipt().last_unused_frames, 0);
    assert_eq!(std::fs::read(&path).unwrap(), reference);
}

fn lookahead_project(rate: FrameRate) -> (Project, effectcraft_project::ItemId) {
    use effectcraft_project::{Keyframe, LayerSource, Solid, Value, build};

    let mut project = Project::default();
    let mut comp = Comp::new(64, 48, rate, rate.tick_of(5));
    let solid = Solid { width: 8, height: 8, color: [0.0, 1.0, 0.0], pixel_aspect: 1.0 };
    let item = project.add_item("Card", Label::Red, None, ItemKind::Solid(solid));
    let mut card = build::layer(&mut project, &comp, "Card", LayerSource::Solid { item }, (8, 8), None);
    card.props.prop_mut("transform/position").unwrap().keys =
        [(0, 8.0), (4, 56.0)].into_iter().map(|(k, x)| Keyframe::new(rate.tick_of(k), Value::Vec3([x, 24.0, 0.0]))).collect();
    comp.layers.push(card);
    let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    (project, id)
}

fn lookahead_job<'a>(
    project: &'a Project,
    id: effectcraft_project::ItemId,
    settings: &'a RenderSettings,
    output: &'a OutputModule,
    path: &'a std::path::Path,
) -> Job<'a> {
    Job {
        project,
        footage: &effectcraft_render::NoFootage,
        expr: None,
        accel: None,
        comp: id,
        settings,
        output,
        path: path.to_str().unwrap(),
        sink: None,
        nested_switches: true,
        options: JobOptions { strict_footage: true, ..Default::default() },
    }
}

static LOOKAHEAD_POOL: Pool = Pool::new(MOVIE as usize);

struct LookaheadCase {
    worker: Speculator,
    project: Project,
    id: effectcraft_project::ItemId,
    settings: RenderSettings,
    output: OutputModule,
    path: std::path::PathBuf,
    rate: FrameRate,
    revision: Revision,
    partial_frames: u64,
    partial_reused: u64,
    sealed_bytes: u64,
    full_frames: u64,
}

impl LookaheadCase {
    fn interrupted_write(&mut self) {
        let held = LOOKAHEAD_POOL.acquire(&[(Stage::Write, 1)], usize::MAX).unwrap();
        assert!(
            !self
                .worker
                .try_prepare(
                    &lookahead_job(&self.project, self.id, &self.settings, &self.output, &self.path),
                    0,
                    Plan::ahead(2),
                    self.revision.clone(),
                    &LOOKAHEAD_POOL,
                    |_| true
                )
                .unwrap()
        );
        assert_eq!(LOOKAHEAD_POOL.receipt().live, held.bytes(Stage::Write));
        drop(held);

        // Withdraw permission as soon as both entries reach the private index.
        let mut interrupted = false;
        let grant = |_| {
            let cache = SLOT.lock().unwrap().as_ref().and_then(|(owner, _)| owner.upgrade());
            interrupted |= cache.is_some_and(|c| c.keys(effectcraft_render::disk_cache::Kind::Encoded).len() > 1);
            !interrupted
        };
        assert!(
            self.worker
                .try_prepare(
                    &lookahead_job(&self.project, self.id, &self.settings, &self.output, &self.path),
                    0,
                    Plan::ahead(2),
                    self.revision.clone(),
                    &LOOKAHEAD_POOL,
                    grant
                )
                .unwrap()
        );
        assert!(interrupted && !self.path.exists());
        assert_eq!(LOOKAHEAD_POOL.receipt().live, 0);
        let partial = self.worker.export(lookahead_job(&self.project, self.id, &self.settings, &self.output, &self.path), &mut |_| true).unwrap();
        assert_eq!(partial.timing.reused_frames, u64::from(self.output.keyframe_interval));
        assert!(partial.timing.reused_frames < partial.frames);
        self.partial_frames = partial.frames;
        self.partial_reused = partial.timing.reused_frames;
    }

    fn shorter_and_waste_guard(&mut self) {
        // A shorter export consumes just the first group. Only the unused
        // tail should count as waste, even though publication succeeds.
        let waste = self.worker.receipt().wasted_frames;
        assert!(
            self.worker
                .try_prepare(
                    &lookahead_job(&self.project, self.id, &self.settings, &self.output, &self.path),
                    0,
                    Plan::ahead(2),
                    self.revision.clone(),
                    &LOOKAHEAD_POOL,
                    |_| true
                )
                .unwrap()
        );
        let short = RenderSettings { time_span: TimeSpan::Custom { start: self.rate.tick_of(0), end: self.rate.tick_of(3) }, ..self.settings.clone() };
        let clipped = self
            .worker
            .export(Job { settings: &short, ..lookahead_job(&self.project, self.id, &self.settings, &self.output, &self.path) }, &mut |_| true)
            .unwrap();
        assert_eq!(clipped.timing.reused_frames, clipped.frames);
        assert_eq!(self.worker.receipt().wasted_frames - waste, self.partial_frames - clipped.frames);

        // The unused tail limits the next prediction. The rest must still
        // export normally, then a fully consumed ticket restores lookahead.
        let before = self.worker.receipt();
        self.sealed_bytes = before.last_sealed_bytes;
        assert_eq!(before.last_unused_frames, before.last_sealed_frames - clipped.frames);
        assert!(before.last_unused_bytes > before.last_unused_frames && before.last_unused_bytes < before.last_sealed_bytes);
        crate::export(&lookahead_job(&self.project, self.id, &self.settings, &self.output, &self.path), &mut |_| true).unwrap();
        let fresh = std::fs::read(&self.path).unwrap();
        self.worker.set_waste_guard(true);
        assert!(
            self.worker
                .try_prepare(
                    &lookahead_job(&self.project, self.id, &self.settings, &self.output, &self.path),
                    0,
                    Plan::ahead(2),
                    self.revision.clone(),
                    &LOOKAHEAD_POOL,
                    |_| true
                )
                .unwrap()
        );
        assert_eq!(self.worker.receipt().limited_lookaheads, before.limited_lookaheads + 1);
        assert_eq!(self.worker.receipt().prepared, before.prepared + 1);
        let guarded = self.worker.export(lookahead_job(&self.project, self.id, &self.settings, &self.output, &self.path), &mut |_| true).unwrap();
        assert_eq!(guarded.timing.reused_frames, clipped.frames);
        assert_eq!(self.worker.receipt().last_sealed_bytes, before.last_sealed_bytes - before.last_unused_bytes);
        assert_eq!(self.worker.receipt().last_unused_bytes, 0);
        assert_eq!(std::fs::read(&self.path).unwrap(), fresh);
    }

    fn suffix_moved_and_fragment(&mut self) {
        // Trim away the original first group. The complete tail now starts at
        // output zero. Its exact action must still match an independent export.
        let suffix = RenderSettings { time_span: TimeSpan::Custom { start: self.rate.tick_of(3), end: self.rate.tick_of(5) }, ..self.settings.clone() };
        let cold = crate::export(&Job { settings: &suffix, ..lookahead_job(&self.project, self.id, &self.settings, &self.output, &self.path) }, &mut |_| true)
            .unwrap();
        let reference = std::fs::read(&self.path).unwrap();
        let before_tail = self.worker.receipt();
        assert!(
            self.worker
                .try_prepare(
                    &lookahead_job(&self.project, self.id, &self.settings, &self.output, &self.path),
                    0,
                    Plan::ahead(2),
                    self.revision.clone(),
                    &LOOKAHEAD_POOL,
                    |_| true
                )
                .unwrap()
        );
        let linked = self
            .worker
            .export(Job { settings: &suffix, ..lookahead_job(&self.project, self.id, &self.settings, &self.output, &self.path) }, &mut |_| true)
            .unwrap();
        assert_eq!(linked.timing.reused_frames, cold.frames);
        assert_eq!(std::fs::read(&self.path).unwrap(), reference);
        assert_eq!(self.worker.receipt().wasted_frames - before_tail.wasted_frames, self.partial_frames - cold.frames);
        self.worker.set_waste_guard(false);

        // The tail has the same length at output zero, but the moving card
        // occupies different positions. A length match cannot authorize it.
        let head = RenderSettings { time_span: TimeSpan::Custom { start: self.rate.tick_of(0), end: self.rate.tick_of(2) }, ..self.settings.clone() };
        assert!(
            self.worker
                .try_prepare(
                    &lookahead_job(&self.project, self.id, &self.settings, &self.output, &self.path),
                    3,
                    Plan::ONE,
                    self.revision.clone(),
                    &LOOKAHEAD_POOL,
                    |_| true
                )
                .unwrap()
        );
        let moved = self
            .worker
            .export(Job { settings: &head, ..lookahead_job(&self.project, self.id, &self.settings, &self.output, &self.path) }, &mut |_| true)
            .unwrap();
        assert_eq!(moved.timing.reused_frames, 0);

        // A strict subrange cannot borrow a prefix of the same sealed entry.
        let fragment = RenderSettings { time_span: TimeSpan::Custom { start: self.rate.tick_of(3), end: self.rate.tick_of(4) }, ..self.settings.clone() };
        assert!(
            self.worker
                .try_prepare(
                    &lookahead_job(&self.project, self.id, &self.settings, &self.output, &self.path),
                    0,
                    Plan::ahead(2),
                    self.revision.clone(),
                    &LOOKAHEAD_POOL,
                    |_| true
                )
                .unwrap()
        );
        let miss = self
            .worker
            .export(Job { settings: &fragment, ..lookahead_job(&self.project, self.id, &self.settings, &self.output, &self.path) }, &mut |_| true)
            .unwrap();
        assert_eq!(miss.timing.reused_frames, 0);
    }

    fn full_and_replace(&mut self) {
        let prior = self.worker.receipt();
        assert!(
            self.worker
                .try_prepare(
                    &lookahead_job(&self.project, self.id, &self.settings, &self.output, &self.path),
                    0,
                    Plan::ahead(2),
                    self.revision.clone(),
                    &LOOKAHEAD_POOL,
                    |_| true
                )
                .unwrap()
        );
        let full = self.worker.export(lookahead_job(&self.project, self.id, &self.settings, &self.output, &self.path), &mut |_| true).unwrap();
        assert_eq!(full.timing.reused_frames, full.frames);
        assert!(full.timing.reused_frames > self.partial_reused);
        self.full_frames = full.frames;
        assert_eq!(self.worker.receipt().wasted_frames, prior.wasted_frames);
        assert_eq!(LOOKAHEAD_POOL.receipt().live, 0);

        // Replacing an unconsumed prediction must charge it before admission.
        self.worker.set_waste_guard(true);
        assert!(
            self.worker
                .try_prepare(
                    &lookahead_job(&self.project, self.id, &self.settings, &self.output, &self.path),
                    0,
                    Plan::ahead(2),
                    self.revision.clone(),
                    &LOOKAHEAD_POOL,
                    |_| true
                )
                .unwrap()
        );
        let pending = self.worker.receipt();
        self.worker.score_next(IdleForecast { hit_per_mille: 500, saved_ms_on_hit: 1, wasted_ms_on_miss: 1 });
        assert!(
            !self
                .worker
                .prepare(&lookahead_job(&self.project, self.id, &self.settings, &self.output, &self.path), 0, self.revision.clone(), false, || panic!(
                    "refused before sampling"
                ))
                .unwrap()
        );
        assert_eq!(self.worker.receipt().score_refusals, 1);
        assert_eq!(self.worker.receipt().abandoned_tickets, pending.abandoned_tickets);
        assert!(
            self.worker
                .try_prepare(
                    &lookahead_job(&self.project, self.id, &self.settings, &self.output, &self.path),
                    0,
                    Plan::ahead(2),
                    self.revision.clone(),
                    &LOOKAHEAD_POOL,
                    |_| true
                )
                .unwrap()
        );
        assert_eq!(self.worker.receipt().last_unused_frames, self.full_frames);
        assert_eq!(self.worker.receipt().last_unused_bytes, self.sealed_bytes);
        assert_eq!(self.worker.receipt().prepared, pending.prepared + 1);
        assert_eq!(self.worker.receipt().abandoned_tickets, pending.abandoned_tickets + 1);
        assert_eq!(self.worker.receipt().abandoned_groups, pending.abandoned_groups + 2);

        // Discard the one remaining capture. Its payload alone must limit
        // the next request even after the frame guard is switched off.
        self.worker.set_waste_guard(false);
        self.worker.set_payload_guard(true);
        assert_eq!(self.worker.admit(Plan::ahead(2)).groups, 1);
        assert_eq!(self.worker.receipt().last_unused_bytes, self.worker.receipt().last_sealed_bytes);
    }
}

#[test]
fn lookahead_keeps_verified_groups_and_excludes_a_write_interrupted_before_handoff() {
    let _idle = IDLE.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let rate = FrameRate::FPS_25;
    let (project, id) = lookahead_project(rate);
    let mut output = OutputModule::for_format(OutputFormat::Hevc);
    output.codec.rate_control = RateControlMode::Quality;
    output.keyframe_interval = 3;
    output.audio = AudioOutput::Off;
    let mut case = LookaheadCase {
        worker: Speculator::default(),
        project,
        id,
        settings: RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() },
        output,
        path: dir.path().join("groups.mp4"),
        rate,
        revision: Revision { clock: Arc::new(AtomicU64::new(1)), expected: 1 },
        partial_frames: 0,
        partial_reused: 0,
        sealed_bytes: 0,
        full_frames: 0,
    };
    case.interrupted_write();
    case.shorter_and_waste_guard();
    case.suffix_moved_and_fragment();
    case.full_and_replace();
}

#[test]
fn a_short_expensive_tail_can_limit_lookahead_independently_of_frame_waste() {
    let mut worker = Speculator::default();
    let request = || Plan::ahead(4);
    worker.receipt.last_sealed_frames = 10;
    worker.receipt.last_unused_frames = 3;
    worker.receipt.last_sealed_bytes = 100;
    worker.receipt.last_unused_bytes = 21;
    assert_eq!(worker.admit(request()).groups, request().groups);
    worker.set_waste_guard(true);
    assert_eq!(worker.admit(request()).groups, request().groups);

    worker.set_waste_guard(false);
    worker.set_payload_guard(true);
    let limited = worker.admit(request());
    assert_eq!(limited.groups, 1);
    assert_eq!(limited.pixels, request().pixels);
    let count = worker.receipt().limited_lookaheads;
    assert!(count > 0);
    worker.receipt.last_unused_bytes = 20;
    assert_eq!(worker.admit(request()).groups, request().groups);
    assert_eq!(worker.receipt().limited_lookaheads, count);

    // Two reasons for limiting the same request still count only once.
    worker.set_waste_guard(true);
    worker.receipt.last_unused_frames += 1;
    worker.receipt.last_unused_bytes += 1;
    assert_eq!(worker.admit(request()).groups, limited.groups);
    assert_eq!(worker.receipt().limited_lookaheads, count + 1);
}

#[test]
fn a_long_hd_group_fits_idle_work_without_expanding_the_render_window() {
    let rate = FrameRate::FPS_25;
    let output = OutputModule::for_format(OutputFormat::Hevc);
    let interval = u64::from(output.keyint(rate.as_f64()));
    let size = (1920, 1080);
    let start = interval;
    let total = start + 2 * interval;
    let end = start + interval;
    assert!(Plan::ONE.horizon(size, start, total) < end);
    let ahead = Plan::ahead(2);
    let horizon = ahead.horizon(size, start, total);
    assert!(end <= horizon && horizon < total);
    assert!(ahead.horizon((3840, 2160), start, total) < end);
    let mut worker = Speculator::default();
    worker.receipt.last_sealed_frames = interval;
    worker.receipt.last_unused_frames = interval;
    let unguarded = worker.admit(Plan::ahead(2));
    worker.set_waste_guard(true);
    let limited = worker.admit(ahead);
    assert!(limited.groups > 0 && limited.groups < unguarded.groups);
    assert!(limited.horizon(size, start, total) >= end);
    assert!(render_window(size, interval, 4) < render_window((320, 180), interval, 4));
}

#[test]
fn whole_groups_admit_uhd_and_every_hd_group_but_stop_before_the_ticket_expires() {
    let (interval, groups) = (60, 4);
    let total = interval * groups;
    let (ahead, whole) = (Plan::ahead(groups as usize), Plan::whole(groups as usize));
    assert!(ahead.horizon((3840, 2160), 0, total) < interval);
    assert!(ahead.horizon((1920, 1080), 0, total) < 2 * interval);
    for size in [(1920, 1080), (3840, 2160)] {
        assert_eq!(whole.horizon(size, 0, total), total);
        assert_eq!(render_window(size, total, 4), 1);
    }
    assert!(Plan::whole(usize::MAX).groups <= MAX_GROUPS);
    // Losing the ticket to its age would also lose every sealed group.
    assert!(whole.admits_another(Duration::ZERO, whole.until));
    assert!(!whole.admits_another(whole.until, Duration::from_millis(1)));
    assert!(whole.until < MAX_AGE);
}

#[test]
fn unrelated_grade_does_not_block_idle_work_but_a_nested_grade_does() {
    use effectcraft_project::{LayerSource, build};

    let mut project = Project::default();
    let rate = FrameRate::FPS_25;
    let scene = || Comp::new(64, 48, rate, rate.tick_of(5));
    let root = project.add_item("Delivery", Label::Sandstone, None, ItemKind::Comp(scene().into()));
    let mut graded = scene();
    let mut layer = build::layer(&mut project, &graded, "Grade", LayerSource::Shape, (64, 48), None);
    let spec = effectcraft_effects::find("ec.color.tint").unwrap();
    let fx = effectcraft_effects::instantiate(spec, &mut build::Ids(&mut project.next_id), spec.name, [64.0, 48.0]);
    layer.props.sub_mut("effects").unwrap().children.push(fx.into());
    graded.layers.push(layer);
    let item = project.add_item("Separate", Label::Sandstone, None, ItemKind::Comp(graded.into()));
    assert!(effect_free(&project, root));
    assert!(!effect_free(&project, item));

    let mut nested = build::layer(&mut project, &scene(), "Nested", LayerSource::Comp { item }, (64, 48), None);
    nested.switches.video = false;
    project.comp_mut(root).unwrap().layers.push(nested);
    assert!(!effect_free(&project, root));
}

#[test]
fn idle_score_requires_costs_and_valid_probability() {
    let forecast = IdleForecast { hit_per_mille: 750, saved_ms_on_hit: 2, wasted_ms_on_miss: 6 };
    assert_eq!(forecast.score_us(), Some(0));
    assert_eq!(IdleForecast { hit_per_mille: 751, ..forecast }.score_us(), Some(8));
    assert_eq!(IdleForecast { hit_per_mille: 749, ..forecast }.score_us(), Some(-8));
    assert_eq!(IdleForecast { hit_per_mille: 1001, ..forecast }.score_us(), None);
    assert_eq!(IdleForecast { wasted_ms_on_miss: 0, ..forecast }.score_us(), None);
    assert_eq!(IdleForecast { saved_ms_on_hit: u64::MAX, ..forecast }.score_us(), Some(750 * i128::from(u64::MAX) - 1500));
}

#[test]
fn ordinary_export_replays_only_the_unchanged_opening() {
    let _idle = IDLE.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("opening.mp4");
    let mut project = Project::default();
    let rate = FrameRate::FPS_25;
    let comp = Comp::new(64, 48, rate, rate.tick_of(5));
    let id = project.add_item("Opening", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let mut output = OutputModule::for_format(OutputFormat::Hevc);
    output.codec.rate_control = RateControlMode::Quality;
    output.keyframe_interval = 3;
    output.audio = AudioOutput::Off;
    let idle = IdleExport::default();
    let job = Job {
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
        options: JobOptions { idle: Some(&idle), strict_footage: true, ..Default::default() },
    };
    let export = |j: &Job| crate::export(j, &mut |_| true).unwrap().timing.reused_frames;
    assert_eq!(export(&job), 0);
    let cold = std::fs::read(&path).unwrap();
    let revision = Revision { clock: Arc::new(AtomicU64::new(1)), expected: 1 };
    // Isolate grants from unrelated exports in the parallel test runner.
    static POOL: Pool = Pool::new(usize::MAX);
    let prepare = || {
        assert!(
            idle.0
                .prepare::<ExportError>(
                    true,
                    Duration::from_secs(3),
                    || revision.current(),
                    |current| {
                        let mut worker = Speculator::default();
                        worker.try_prepare(&job, 0, Plan::ONE, revision.clone(), &POOL, |_| current())?;
                        Ok(worker.ready.map(|ticket| Opening { comp: id, settings: settings.clone(), output: output.clone(), ticket }))
                    }
                )
                .unwrap()
        );
    };
    prepare();
    let replay = export(&job);
    assert_eq!(std::fs::read(&path).unwrap(), cold);
    if !enabled() {
        assert_eq!(replay, 0);
        assert!(idle.0.take().is_some());
        return;
    }
    assert_eq!(replay, 3);
    assert_eq!(export(&job), 0);
    prepare();
    let mut changed = output.clone();
    changed.codec.quality = if changed.codec.quality == 1 { 100 } else { 1 };
    let options = || JobOptions { idle: Some(&idle), strict_footage: true, ..Default::default() };
    assert_eq!(export(&Job { output: &changed, options: options(), ..job }), 0);
    prepare();
    // Even a missed clock bump must not authorize a different picture.
    use effectcraft_project::{LayerSource, Solid, build};
    let mut painted = project.clone();
    let pixel = Solid { width: 1, height: 1, color: [1.0, 1.0, 1.0], pixel_aspect: 1.0 };
    let item = painted.add_item("Pixel", Label::Red, None, ItemKind::Solid(pixel));
    let layer = build::layer(&mut painted, project.comp(id).unwrap(), "Pixel", LayerSource::Solid { item }, (1, 1), None);
    painted.comp_mut(id).unwrap().layers.push(layer);
    assert_eq!(export(&Job { project: &painted, options: options(), ..job }), 0);
    prepare();
    let trim = RenderSettings { time_span: TimeSpan::Custom { start: rate.tick_of(1), end: rate.tick_of(5) }, ..settings.clone() };
    assert_eq!(export(&Job { settings: &trim, options: options(), ..job }), 0);
    prepare();
    revision.clock.fetch_add(1, Ordering::Release);
    assert_eq!(export(&job), 0);
}

#[test]
fn dirty_preparation_links_only_the_shots_reached_by_the_radius() {
    use effectcraft_project::{LayerSource, Solid, build};

    // Isolate the process flag and foreground activity from other tests.
    if std::env::var("EFFECTCRAFT_CUT_CACHE").as_deref() != Ok("1") {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "speculate::tests::dirty_preparation_links_only_the_shots_reached_by_the_radius"])
            .env("EFFECTCRAFT_CUT_CACHE", "1")
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&child.stdout);
        assert!(child.status.success() && log.contains("1 passed"), "{log}");
        return;
    }

    let _idle = IDLE.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dirty.mp4");
    let mut project = Project::default();
    let rate = FrameRate::FPS_25;
    let mut comp = Comp::new(64, 48, rate, rate.tick_of(10));
    let solid = Solid { width: 8, height: 8, color: [0.0, 1.0, 0.0], pixel_aspect: 1.0 };
    let item = project.add_item("Card", Label::Red, None, ItemKind::Solid(solid));
    let mut card = build::layer(&mut project, &comp, "Card", LayerSource::Solid { item }, (8, 8), None);
    card.in_point = rate.tick_of(3);
    card.out_point = rate.tick_of(8);
    comp.layers.push(card);
    let id = project.add_item("Cuts", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let mut output = OutputModule::for_format(OutputFormat::Hevc);
    output.codec.rate_control = RateControlMode::Quality;
    output.audio = AudioOutput::Off;
    let job = Job {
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
    let idle = || Conditions { idle: true, power: Power::External, spare_memory: 1 << 30, spare_disk: 1 << 30 };
    assert!(worker.prepare_dirty(&job, 3..4, 1, revision, false, idle).unwrap());
    assert!(!path.exists());
    let report = worker.export(job, &mut |_| true).unwrap();
    assert_eq!(report.timing.reused_frames, report.frames - 2);
    assert_eq!(worker.receipt().last_unused_frames, 0);
}
