//! `EFFECTCRAFT_CLASSIC3D_CENSUS=1`: where the time of a CPU Classic 3D run goes. It only
//! measures. One stderr line per drawn run splits it into camera, transforms, projection, depth
//! of field, layer sources and compositing, and counts the shutter work that is still repeated.
//! `docs/classic3d-census.md` explains the fields.

use std::io::Write;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::Duration;

use super::resident::{PlaneFacts, plan};
use super::{Item, Repeat};

/// Elapsed time and calls of one stage, summed over the threads that ran it.
#[derive(Default)]
pub(crate) struct Stage {
    ns: AtomicU64,
    calls: AtomicUsize,
}

impl Stage {
    fn add(&self, took: Duration) {
        self.ns.fetch_add(u64::try_from(took.as_nanos()).unwrap_or(u64::MAX), Relaxed);
        self.calls.fetch_add(1, Relaxed);
    }

    fn read(&self) -> (u64, usize) {
        (self.ns.load(Relaxed), self.calls.load(Relaxed))
    }
}

/// The preparation stages of one run.
#[derive(Default)]
pub(crate) struct Stages {
    /// Camera evaluations. A run that shares one fixed camera has none.
    pub camera: Stage,
    pub world: Stage,
    pub project: Stage,
    pub dof: Stage,
    /// Sources, masks, effects and plug-ins, including any 3D run nested in them.
    pub source: Stage,
    /// Distinct times a plane of this run needs a camera at.
    camera_times: AtomicUsize,
}

impl Stages {
    /// A plane with `samples` sub-samples reads the camera at the frame time and at each sample.
    pub(crate) fn needs_cameras(&self, samples: usize) {
        self.camera_times.fetch_max(if samples > 1 { samples + 1 } else { 1 }, Relaxed);
    }

    /// Camera evaluations beyond one per distinct time.
    pub(super) fn camera_repeats(&self) -> usize {
        self.camera.read().1.saturating_sub(self.camera_times.load(Relaxed))
    }
}

/// Run `f`, timed as `stage` when a census is on.
#[inline]
pub(crate) fn timed<T>(stages: Option<&Stages>, stage: impl Fn(&Stages) -> &Stage, f: impl FnOnce() -> T) -> T {
    let Some(stages) = stages else { return f() };
    let t0 = web_time::Instant::now();
    let out = f();
    stage(stages).add(t0.elapsed());
    out
}

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("EFFECTCRAFT_CLASSIC3D_CENSUS").is_some_and(|v| v == "1"))
}

/// Shutter work of the drawn planes of a run.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Shutter {
    pub planes: usize,
    /// Planes with more than one sub-sample.
    pub blurred: usize,
    /// Blurred planes the compositor already draws from a single lookup and shading.
    pub still: usize,
    pub samples: usize,
    /// Texture lookups per covered pixel, after the compositor's own folding.
    pub lookups: usize,
    /// The same two, weighted by each plane's output bounds.
    pub sample_px: u64,
    pub lookup_px: u64,
}

impl Shutter {
    pub(super) fn of(items: &[Item]) -> Self {
        let mut s = Self::default();
        for it in items.iter().filter(|it| it.draw) {
            let lookups = match it.repeat {
                Repeat::Never => it.geos.len(),
                Repeat::Texel { .. } | Repeat::Shaded => 1,
                Repeat::Runs { ends, .. } => ends.count_ones() as usize,
                Repeat::Pair { .. } => 2,
            };
            let side = |a: i64, b: i64| u64::try_from(b.saturating_sub(a)).unwrap_or(0);
            let px = side(it.bbox[0], it.bbox[2]).saturating_mul(side(it.bbox[1], it.bbox[3]));
            s.planes += 1;
            s.blurred += usize::from(it.samples > 1);
            s.still += usize::from(it.samples > 1 && matches!(it.repeat, Repeat::Shaded));
            s.samples += it.samples;
            s.lookups += lookups;
            s.sample_px = s.sample_px.saturating_add(px.saturating_mul(it.samples as u64));
            s.lookup_px = s.lookup_px.saturating_add(px.saturating_mul(lookups as u64));
        }
        s
    }
}

/// The residency plan of the drawn planes: how many could keep their effect stack on the
/// GPU, and the transfers that would not move. An upper bound (see `resident`).
fn residency(items: &[Item]) -> super::resident::Plan {
    let matte_sources: Vec<_> = items.iter().filter_map(|it| it.layer.track_matte.as_ref().map(|m| m.layer)).collect();
    let facts: Vec<PlaneFacts> = items
        .iter()
        .filter(|it| it.draw)
        .map(|it| PlaneFacts {
            has_effects: it.layer.switches.effects && it.layer.effects().is_some_and(|fx| fx.groups().any(|g| g.enabled)),
            collapsed_precomp: it.layer.switches.collapse,
            matte_source: matte_sources.contains(&it.layer.id),
            pixels: u64::from(it.buf.img.width) * u64::from(it.buf.img.height),
            ..PlaneFacts::default()
        })
        .collect();
    plan(&facts)
}

/// Write the line of one finished run.
pub(super) fn emit(stages: &Stages, items: &[Item], casters: usize, lights: usize, gather: Duration, composite: Duration) {
    let residency = residency(items);
    let Shutter { planes, blurred, still, samples, lookups, sample_px, lookup_px } = Shutter::of(items);
    let [(camera_ns, camera), (world_ns, world), (project_ns, project), (dof_ns, dof), (source_ns, source)] =
        [&stages.camera, &stages.world, &stages.project, &stages.dof, &stages.source].map(Stage::read);
    // A closed stderr must not fail the render.
    let _ = writeln!(
        std::io::stderr().lock(),
        "classic3d_census planes={planes} blurred={blurred} still={still} samples={samples} lookups={lookups} sample_px={sample_px} \
         lookup_px={lookup_px} casters={casters} lights={lights} camera={camera} camera_repeats={} world={world} project={project} dof={dof} \
         source={source} camera_ns={camera_ns} world_ns={world_ns} project_ns={project_ns} dof_ns={dof_ns} source_ns={source_ns} \
         gather_wall_ns={} composite_wall_ns={} resident_planes={} resident_cpu_no_effects={} resident_cpu_excluded={} \
         transfers=modelled uploads_now={} readbacks_now={} uploads_resident={} readbacks_resident={} bytes_avoided_modelled={}",
        stages.camera_repeats(),
        gather.as_nanos(),
        composite.as_nanos(),
        residency.resident,
        residency.cpu_no_effects,
        residency.cpu_excluded,
        residency.uploads_now,
        residency.readbacks_now,
        residency.uploads_resident,
        residency.readbacks_resident,
        residency.bytes_avoided_modelled,
    );
    debug_assert_eq!(residency.planes, planes);
}
