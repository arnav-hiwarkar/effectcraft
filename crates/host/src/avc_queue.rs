//! Session-local software export for hosts that retained independent AVC captures.
use std::collections::BTreeMap;
use std::sync::Arc;

use effectcraft_engine::render_queue::LocalFuture;
use effectcraft_engine::{ExportJob, ExportResult, Exporter};
use effectcraft_export::AvcIntermediate;
use effectcraft_media::MediaPool;
use effectcraft_project::ItemId;
use effectcraft_project::render_queue::{OutputFormat, RenderSettings};

use super::{FileExporter, export_error, export_result};

/// Native file exporter for repeat jobs. Import each capture's bytes into
/// the session's MediaPool and key the original handles by footage item.
/// Install this exporter on that session in place of FileExporter. Drop it
/// to release the retained handles. No path lookup can mint a capture.
///
/// Each output is checked independently, including repeated queue items.
/// The normal software exporter handles a declined plan. This exporter
/// intentionally runs individual modules, without hardware or fanout.
pub struct AvcQueue {
    files: FileExporter,
    pool: Arc<MediaPool>,
    sources: BTreeMap<ItemId, AvcIntermediate>,
    bridge: bool,
}

impl AvcQueue {
    /// An item ID is only a lookup hint. Reprove the bytes, interpretation,
    /// composition and recipe against the current job before every delivery.
    pub fn new(pool: Arc<MediaPool>, sources: BTreeMap<ItemId, AvcIntermediate>) -> Self {
        Self { files: FileExporter::default(), pool, sources, bridge: false }
    }

    /// Permit fresh boundaries at otherwise unjoinable trims. This can
    /// change rate control and picture quality around the cut.
    pub fn with_bridge(mut self) -> Self {
        self.bridge = true;
        self
    }
}

impl Exporter for AvcQueue {
    fn formats(&self) -> Vec<OutputFormat> {
        self.files.formats()
    }

    fn supports_skip_existing(&self, settings: &RenderSettings) -> bool {
        self.files.supports_skip_existing(settings)
    }

    fn export(&self, job: &ExportJob, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<ExportResult, String> {
        effectcraft_engine::render::passes::block_on(self.export_async(job, progress))
    }

    fn export_async<'a>(&'a self, job: &'a ExportJob<'a>, progress: &'a mut dyn FnMut(u64, u64) -> bool) -> LocalFuture<'a, Result<ExportResult, String>> {
        Box::pin(async move {
            if job.strict_footage
                && !job.staged_timeline
                && job.item.output.format == OutputFormat::H264
                && !self.sources.is_empty()
                && std::ptr::addr_eq(job.footage, self.pool.as_ref())
                && !std::env::var("EFFECTCRAFT_TESSERA_EVEN_GROUPS").is_ok_and(|v| v == "1")
            {
                let mut file = self.files.file_job(job, None, None);
                file.footage = self.pool.as_ref();
                let mut report = |p: &effectcraft_export::Progress| progress(p.done, p.total);
                if let Some(result) = AvcIntermediate::try_export_assembly(&file, &self.sources, self.bridge, &mut report).await {
                    return result.map(export_result).map_err(export_error);
                }
            }
            self.files.export_async(job, progress).await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_engine::Session;
    use effectcraft_engine::keyframe::Value;
    use effectcraft_engine::render::passes::block_on;
    use effectcraft_engine::time::FrameRate;
    use effectcraft_export::Job;
    use effectcraft_project::render_queue::{AudioOutput, H264Preset, OutputModule, RenderQueueItem, RenderStatus, TimeSpan};
    use effectcraft_project::{Comp, ItemKind, LayerSource, Project, build};

    #[test]
    fn repeat_queue_revalidates_the_registered_movie_for_each_delivery() {
        let dir = tempfile::tempdir().unwrap();
        let pool = Arc::new(MediaPool::new());
        let mut session = Session { footage: pool.clone(), ..Default::default() };
        let rate = FrameRate::new(10, 1);
        let output = OutputModule { audio: AudioOutput::Off, h264_preset: H264Preset::Balanced, keyframe_interval: 4, ..Default::default() };
        let nested_switches = session.prefs.general.switches_affect_nested_comps;
        let capture = |interval: i64| {
            let mut project = Project::default();
            let comp = Comp::new(32, 32, rate, rate.tick_of(12));
            let comp = project.add_item("Capture", Default::default(), None, ItemKind::Comp(comp.into()));
            let job = Job {
                project: &project,
                footage: pool.as_ref(),
                expr: None,
                accel: None,
                comp,
                settings: &RenderSettings::default(),
                output: &output,
                path: "capture.mp4",
                sink: None,
                options: Default::default(),
                nested_switches,
            };
            let cuts: Vec<_> = (1..12).filter(|i| i % interval == 0).map(|i| rate.tick_of(i)).collect();
            block_on(AvcIntermediate::render(job, &cuts, 1 << 20, &mut |_| true)).unwrap()
        };
        let clip = capture(4);
        let original = clip.bytes();
        let path = dir.path().join("source.mp4");
        std::fs::write(&path, &original).unwrap();
        let footage = effectcraft_media::probe(path.to_str().unwrap()).unwrap();
        let project = Arc::make_mut(&mut session.project);
        let item = project.add_item("Source", Default::default(), None, ItemKind::Footage(footage));
        let mut comp = Comp::new(32, 32, rate, rate.tick_of(12));
        comp.layers.push(build::layer(project, &comp, "Shot", LayerSource::Footage { item }, (32, 32), None));
        let comp = project.add_item("Edit", Default::default(), None, ItemKind::Comp(comp.into()));
        let sources = BTreeMap::from([(item, clip)]);
        session.exporter = Some(Arc::new(AvcQueue::new(pool.clone(), sources.clone())));
        let run = |session: &mut Session, name: &str, start: i64| {
            let dest = dir.path().join(name);
            let project = Arc::make_mut(&mut session.project);
            let mut row = RenderQueueItem::new(project.alloc(), comp);
            row.output = output.clone();
            row.output.output = dest.to_str().unwrap().into();
            if start > 0 {
                row.settings.time_span = TimeSpan::Custom { start: rate.tick_of(start), end: rate.tick_of(12) };
            }
            project.render_queue.push(row);
            session.start_render_with(true, false).unwrap();
            let done = session.project.render_queue.last().unwrap();
            assert_eq!(done.status, RenderStatus::Done);
            (done.last_timing.as_ref().unwrap().encoder.clone(), std::fs::read(dest).unwrap())
        };
        for name in ["first.mp4", "repeat.mp4"] {
            let (receipt, bytes) = run(&mut session, name, 0);
            assert!(receipt.contains("12 samples copied, 0 re-encoded"), "{receipt}");
            assert_eq!(bytes.as_slice(), original.as_ref());
        }
        assert!(!run(&mut session, "ordinary.mp4", 3).0.contains("samples copied"));
        session.exporter = Some(Arc::new(AvcQueue::new(pool.clone(), sources).with_bridge()));
        assert!(run(&mut session, "bridge.mp4", 3).0.contains("4 samples copied, 5 re-encoded"));

        let opacity = |s: &mut Session, value| {
            let layer = &mut Arc::make_mut(&mut s.project).comp_mut(comp).unwrap().layers[0];
            layer.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(value);
        };
        opacity(&mut session, 90.0);
        assert!(!run(&mut session, "edited.mp4", 0).0.contains("samples copied"));
        opacity(&mut session, 100.0);
        session.footage = Arc::new(MediaPool::new());
        assert!(!run(&mut session, "other-pool.mp4", 0).0.contains("samples copied"));
        session.footage = pool.clone();
        // Same picture content and timing, different IDR grid. A path,
        // metadata or decoded-picture match cannot authorize these packets.
        let replacement = capture(3).bytes();
        assert_ne!(replacement, original);
        std::fs::write(&path, replacement).unwrap();
        assert!(!run(&mut session, "replaced.mp4", 0).0.contains("samples copied"));
    }
}
