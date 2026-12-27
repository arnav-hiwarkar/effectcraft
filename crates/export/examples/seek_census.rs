//! One real software export per process. Run the same file on 0.27.1 and HEAD.
//! Arguments: input movie, new output directory, then source start:length
//! pairs in presentation frames. Example: source.mp4 result 45:15 5:12 80:30.
//! For two simultaneous positions on the same source use 0+180:120.
//! After the directory, --scene NAME composites translucent footage over
//! a benchmark scene. --control NAME exports the same artwork without video.
//! Decoder counters are process-wide. Probe before the snapshot and keep the
//! entire render, encoder flush, mux and file publication inside the interval.

#[cfg(not(target_arch = "wasm32"))]
#[path = "../../../bench/export-pair/src/scenes.rs"]
mod scenes;

#[cfg(not(target_arch = "wasm32"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use effectcraft_color::Label;
    use effectcraft_export::render_queue::{AudioOutput, Channels, OutputFormat, OutputModule, RenderSettings, TimeSpan};
    use effectcraft_export::{Job, JobOptions, export};
    use effectcraft_media::{MediaPool, gop_stats};
    use effectcraft_project::{Comp, ItemKind, LayerSource, Project, build};
    use effectcraft_time::Tick;

    let mut args = std::env::args().skip(1);
    let input = std::path::PathBuf::from(args.next().ok_or("missing movie")?);
    let dir = std::path::PathBuf::from(args.next().ok_or("missing new output directory")?);
    let mut args = args.peekable();
    let control = args.peek().is_some_and(|a| a == "--control");
    let scene = if control || args.peek().is_some_and(|a| a == "--scene") {
        let _ = args.next();
        Some(args.next().ok_or("missing scene")?)
    } else {
        None
    };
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
    let duration = rate.tick_of(total);
    let (mut project, mut comp, original) = if let Some(name) = scene.as_deref() {
        let (kind, geometry) = match name {
            "demo" | "title" | "moving" | "alpha" => (name, (640, 360)),
            "heavy" => ("matte-blur", (640, 360)),
            "odd" => ("moving", (641, 359)),
            _ => return Err("unknown scene".into()),
        };
        let (project, id) = scenes::scene(kind, geometry);
        let mut comp = project.comp(id).ok_or("missing benchmark comp")?.clone();
        if duration > comp.duration {
            return Err("scene shorter than requested span".into());
        }
        // Keep artwork in seconds and demand one source position per layer
        // per output. No frame-rate conversion in the measured video path.
        comp.frame_rate = rate;
        comp.duration = duration;
        (project, comp, Some(id))
    } else {
        (Project::default(), Comp::new(size.0, size.1, rate, duration), None)
    };
    let item = (!control).then(|| project.add_item("Source", Label::Aqua, None, ItemKind::Footage(footage)));
    for (i, (at, end, start, offset)) in spans.into_iter().enumerate() {
        let Some(item) = item else { break };
        let mut layer = build::layer(&mut project, &comp, "Edit", LayerSource::Footage { item }, size, None);
        layer.in_point = rate.tick_of(at);
        layer.out_point = rate.tick_of(end);
        layer.start_time = layer.in_point - rate.tick_of(start);
        if offset {
            layer.props.prop_mut("transform/position").ok_or("missing position")?.value =
                effectcraft_keyframe::Value::Vec3([f64::from(size.0), f64::from(size.1) / 2.0, 0.0]);
        }
        if scene.is_some() {
            layer.props.prop_mut("transform/opacity").ok_or("missing opacity")?.value = effectcraft_keyframe::Value::Scalar(35.0);
        }
        comp.layers.insert(i, layer);
    }
    let comp = if let Some(id) = original {
        *project.comp_mut(id).ok_or("missing benchmark comp")? = comp;
        id
    } else {
        project.add_item("Timeline", Label::Sandstone, None, ItemKind::Comp(comp.into()))
    };
    std::fs::create_dir(&dir)?;
    let (file, format) = if scene.is_some() { ("export.mov", OutputFormat::Uncompressed) } else { ("export.mp4", OutputFormat::H264) };
    let mut output = OutputModule::for_format(format);
    output.audio = AudioOutput::Off;
    if scene.as_deref() == Some("alpha") {
        output.channels = Channels::Rgba;
    }
    let path = dir.join(file);
    let job = Job {
        project: &project,
        footage: &MediaPool::new(),
        expr: None,
        accel: None,
        comp,
        settings: &RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() },
        output: &output,
        path: path.to_str().ok_or("invalid output path")?,
        sink: None,
        nested_switches: true,
        options: JobOptions { strict_footage: true, ..Default::default() },
    };
    let before = gop_stats();
    let report = export(&job, &mut |_| true)?;
    let after = gop_stats();
    let delta = |a: u64, b: u64| b.checked_sub(a).ok_or("decoder counter reset");
    let pictures = delta(before.frames, after.frames)?;
    let packets = delta(before.decoded, after.decoded)?;
    let decode_ns = delta(before.decode_ns, after.decode_ns)?;
    let seeks = delta(before.seeks, after.seeks)?;
    let hits = delta(before.hits, after.hits)?;
    let misses = delta(before.misses, after.misses)?;
    let evictions = delta(before.evicted, after.evicted)?;
    let invalid = if control { pictures != 0 || packets != 0 || seeks != 0 } else { pictures == 0 || (scene.is_some() && packets == 0) };
    if report.frames != total as u64 || invalid || after.draft != before.draft {
        return Err("incomplete export, unexpected decoder counters or draft pictures".into());
    }
    let mode = if control { "generated" } else if scene.is_some() { "overlay" } else { "timeline" };
    let name = scene.as_deref().unwrap_or("footage");
    println!("output,pictures,packets,seeks,hits,misses,evictions,pictures_per_output,packets_per_output,wall_seconds,decode_ns,scene,mode");
    println!(
        "{},{pictures},{packets},{seeks},{hits},{misses},{evictions},{:.6},{:.6},{:.9},{decode_ns},{name},{mode}",
        report.frames,
        pictures as f64 / report.frames as f64,
        packets as f64 / report.frames as f64,
        report.timing.wall_seconds
    );
    Ok(())
}

#[cfg(target_arch = "wasm32")]
fn main() {}
