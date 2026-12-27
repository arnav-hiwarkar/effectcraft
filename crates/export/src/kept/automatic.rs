//! An automatic provider may defer to a complete software movie. A
//! provider explicitly requested by the operator still opens first.
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use effectcraft_project::render_queue::{AudioOutput, EncoderChoice, OutputFormat, OutputModule, RateControlMode, RenderSettings, TimeSpan};
use effectcraft_project::{Comp, ItemKind, Project};
use effectcraft_render::{NoFootage, disk_cache::DiskCache, passes::block_on};
use effectcraft_time::FrameRate;

use crate::{HardwareJob, HardwareRefusal, HardwareRequest, HardwareVideo, Job, JobOptions};

struct Probe {
    automatic: bool,
    opens: AtomicUsize,
}

impl HardwareVideo for Probe {
    fn fallback_history(&self) -> bool {
        true
    }

    fn prefer_complete_history(&self) -> bool {
        self.automatic
    }

    fn open<'a>(&'a self, _: &HardwareRequest, _: Option<&'a AtomicBool>) -> Result<Box<dyn HardwareJob + 'a>, HardwareRefusal> {
        self.opens.fetch_add(1, Ordering::Relaxed);
        Err(HardwareRefusal::Declined("test provider".into()))
    }
}

#[test]
fn only_an_exact_complete_history_bypasses_automatic_provider_startup() {
    let dir = tempfile::tempdir().unwrap();
    let mut project = Project::default();
    let rate = FrameRate::FPS_25;
    let comp = Comp::new(128, 128, rate, rate.tick_of(9));
    let id = project.add_item("Comp", effectcraft_color::Label::Sandstone, None, ItemKind::Comp(comp.into()));
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    for format in [OutputFormat::H264, OutputFormat::Hevc] {
        let cache = DiskCache::open(dir.path().join(format!("{format:?}")), 1 << 26).unwrap();
        let path = dir.path().join("movie.mp4");
        let mut output = OutputModule::for_format(format);
        output.codec.rate_control = RateControlMode::Bitrate;
        output.keyframe_interval = 4;
        output.audio = AudioOutput::Off;
        let run = |project: &Project, hardware: Option<&dyn HardwareVideo>, budget| {
            let job = Job {
                project,
                footage: &NoFootage,
                expr: None,
                accel: None,
                comp: id,
                settings: &settings,
                output: &output,
                path: path.to_str().unwrap(),
                sink: None,
                nested_switches: true,
                options: JobOptions { strict_footage: true, kept: Some(&cache), hardware, cache_budget: budget, ..Default::default() },
            };
            let report = block_on(crate::export_continuous_spill_async(&job, &mut |_| true)).unwrap();
            cache.flush();
            report.timing
        };
        let auto = Probe { automatic: true, opens: AtomicUsize::new(0) };
        let explicit = Probe { automatic: false, opens: AtomicUsize::new(0) };
        assert_eq!(run(&project, None, None).reused_frames, 0);
        let reference = std::fs::read(&path).unwrap();
        for budget in [None, Some(1)] {
            let timing = run(&project, Some(&auto), budget);
            assert_eq!(timing.reused_frames, timing.frames);
            assert_eq!(timing.movie.unwrap().choice, EncoderChoice::CachedVideo);
            assert_eq!(auto.opens.load(Ordering::Relaxed), 0);
            assert!(std::fs::read(&path).unwrap() == reference);
        }
        run(&project, Some(&explicit), None);
        assert_eq!(explicit.opens.load(Ordering::Relaxed), 1);
        let mut edited = project.clone();
        edited.comp_mut(id).unwrap().background = [1.0, 0.0, 0.0];
        assert_eq!(run(&edited, Some(&auto), None).reused_frames, 0);
        assert_eq!(auto.opens.load(Ordering::Relaxed), 1);
        assert!(std::fs::read(&path).unwrap() != reference);
    }
}
