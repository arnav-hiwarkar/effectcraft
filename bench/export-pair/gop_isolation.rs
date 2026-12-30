//! Linux H75 driver. In a disposable source archive only, copy this file to
//! crates/export/examples/gop_isolation.rs and build the effectcraft-export
//! example with these three probes. Keep one binary for all four arms.
//!
//! * media/craft_source.rs, open_isobmff_with_workers, before TrackDecoder::with_options
//!   shadow workers with 1 if ONE_WORKER is set, then eprintln!("decoder_workers={workers}").
//! * export/pipeline.rs, Cx::beside, add && std::env::var_os("NO_OVERLAP").is_none()
//!   to the Some(pools) guard. Print schedule=beside there and schedule=serial
//!   in the existing fallback arm.
//! * export/gop.rs, Gops::batch, immediately after render(indices.clone()).await
//!   add eprintln!("lane_batch={encoded}").
//!
//! Run gop_isolation.py with the executable and a moving all-intra clip.

use effectcraft_color::Label;
use effectcraft_export::{Job, JobOptions, export};
use effectcraft_media::{MediaPool, gop_stats, probe};
use effectcraft_project::{Comp, ItemKind, LayerSource, Project, build, render_queue::*};

struct Log;

impl log::Log for Log {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        if record.target().contains("export") || record.target().ends_with("packet_decode") {
            eprintln!("{}", record.args());
        }
    }

    fn flush(&self) {}
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    log::set_logger(&Log).map_err(|_| "logger unavailable")?;
    log::set_max_level(if std::env::var_os("TRACE_PACKET").is_some() { log::LevelFilter::Trace } else { log::LevelFilter::Debug });
    let mut args = std::env::args().skip(1);
    let footage = probe(args.next().ok_or("missing input")?)?;
    let path = args.next().ok_or("missing output")?;
    let mut project = Project::default();
    let size = (footage.width, footage.height);
    let mut scene = Comp::new(size.0, size.1, footage.frame_rate, footage.duration);
    let item = project.add_item("clip", Label::Red, None, ItemKind::Footage(footage));
    scene.layers.push(build::layer(&mut project, &scene, "clip", LayerSource::Footage { item }, size, None));
    let comp = project.add_item("comp", Label::Red, None, ItemKind::Comp(scene.into()));
    let mut output = OutputModule::for_format(OutputFormat::WebM);
    output.audio = AudioOutput::Off;
    output.webm_codec = WebmVideoCodec::Vp9;
    output.webm_bitrate = false;
    output.keyframe_interval = std::env::var("INTERVAL")?.parse()?;
    let free = std::fs::read_to_string("/proc/meminfo")?
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))
        .and_then(|line| line.split_whitespace().next())
        .ok_or("missing MemAvailable")?
        .parse::<u64>()?
        * 1024;
    let sample = || Some(free);
    let job = Job {
        project: &project,
        comp,
        output: &output,
        settings: &RenderSettings::default(),
        path: &path,
        sink: None,
        expr: None,
        accel: None,
        nested_switches: true,
        footage: &MediaPool::new(),
        options: JobOptions { strict_footage: true, free_memory: Some(&sample), ..Default::default() },
    };
    let before = gop_stats();
    let report = export(&job, &mut |_| true)?;
    println!("decoded={} free={free}", gop_stats().decoded - before.decoded);
    println!("frames {} bytes {} wall {}", report.frames, report.bytes, report.timing.wall_seconds);
    Ok(())
}
