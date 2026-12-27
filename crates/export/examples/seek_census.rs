//! One real software export per process. Run the same file on 0.27.1 and HEAD.
//! Arguments: input movie, new output directory, then source start:length
//! pairs in presentation frames. Example: source.mp4 result 45:15 5:12 80:30.
//! For two simultaneous positions on the same source use 0+180:120.
//! Decoder counters are process-wide. Probe before the snapshot and keep the
//! entire render, encoder flush, mux and file publication inside the interval.

#[cfg(not(target_arch = "wasm32"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use effectcraft_color::Label;
    use effectcraft_export::render_queue::{AudioOutput, OutputFormat, OutputModule, RenderSettings, TimeSpan};
    use effectcraft_export::{Job, JobOptions, export};
    use effectcraft_media::{MediaPool, gop_stats};
    use effectcraft_project::{Comp, ItemKind, LayerSource, Project, build};
    use effectcraft_time::Tick;

    let mut args = std::env::args().skip(1);
    let input = std::path::PathBuf::from(args.next().ok_or("missing movie")?);
    let dir = std::path::PathBuf::from(args.next().ok_or("missing new output directory")?);
    let footage = effectcraft_media::probe(&input)?;
    if !footage.has_video || footage.kind != effectcraft_project::FootageKind::Video || footage.duration <= Tick::ZERO {
        return Err("expected indexed video with a positive duration".into());
    }
    let rate = footage.frame_rate;
    let size = (footage.width, footage.height);
    let mut spans = Vec::new();
    let mut total = 0i64;
    for arg in args {
        let (start, len) = arg.split_once(':').ok_or("expected start:length")?;
        let len = len.parse::<i64>()?;
        let next = total.checked_add(len).ok_or("timeline overflow")?;
        let (base, inset) = start.split_once('+').map_or((start, None), |(a, b)| (a, Some(b)));
        // Top layer first. Keep half of the underlying picture visible.
        for (position, offset) in [(inset, true), (Some(base), false)] {
            let Some(source) = position else { continue };
            let start = source.parse::<i64>()?;
            let end = start.checked_add(len).ok_or("source range overflow")?;
            if start < 0 || len <= 0 || rate.tick_of(end - 1) >= footage.duration {
                return Err("range outside input movie".into());
            }
            spans.push((total, next, start, offset));
        }
        total = next;
    }
    if spans.is_empty() {
        return Err("supply at least one start:length pair".into());
    }
    let mut project = Project::default();
    let mut comp = Comp::new(size.0, size.1, rate, rate.tick_of(total));
    let item = project.add_item("Source", Label::Aqua, None, ItemKind::Footage(footage));
    for (at, end, start, offset) in spans {
        let mut layer = build::layer(&mut project, &comp, "Edit", LayerSource::Footage { item }, size, None);
        layer.in_point = rate.tick_of(at);
        layer.out_point = rate.tick_of(end);
        layer.start_time = layer.in_point - rate.tick_of(start);
        if offset {
            layer.props.prop_mut("transform/position").ok_or("missing position")?.value =
                effectcraft_keyframe::Value::Vec3([f64::from(size.0), f64::from(size.1) / 2.0, 0.0]);
        }
        comp.layers.push(layer);
    }
    let comp = project.add_item("Timeline", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    std::fs::create_dir(&dir)?;
    let path = dir.join("export.mp4");
    let job = Job {
        project: &project,
        footage: &MediaPool::new(),
        expr: None,
        accel: None,
        comp,
        settings: &RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() },
        output: &OutputModule { audio: AudioOutput::Off, ..OutputModule::for_format(OutputFormat::H264) },
        path: path.to_str().ok_or("invalid output path")?,
        sink: None,
        nested_switches: true,
        options: JobOptions { strict_footage: true, ..Default::default() },
    };
    let before = gop_stats();
    let report = export(&job, &mut |_| true)?;
    let after = gop_stats();
    let pictures = after.frames - before.frames;
    let packets = after.decoded - before.decoded;
    let decode_ns = after.decode_ns.checked_sub(before.decode_ns).ok_or("decoder clock reset")?;
    if report.frames != total as u64 || pictures == 0 || after.draft != before.draft {
        return Err("incomplete export, uninstrumented decoder or draft pictures".into());
    }
    println!("output,pictures,packets,seeks,hits,misses,evictions,pictures_per_output,packets_per_output,wall_seconds,decode_ns");
    println!(
        "{},{pictures},{packets},{},{},{},{},{:.6},{:.6},{:.9},{decode_ns}",
        report.frames,
        after.seeks - before.seeks,
        after.hits - before.hits,
        after.misses - before.misses,
        after.evicted - before.evicted,
        pictures as f64 / report.frames as f64,
        packets as f64 / report.frames as f64,
        report.timing.wall_seconds
    );
    Ok(())
}

#[cfg(target_arch = "wasm32")]
fn main() {}
