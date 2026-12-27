//! Cuts-only delivery from a retained AVC capture against a fresh export.
//! Pass a video-only constant-rate movie, a new directory, speed or balanced,
//! frames per closed group, the number of alternating pairs, then edits as
//! NAME=FROM-TO,FROM-TO in source frames. Keeps every movie, plus a project
//! per edit whose render queue lets a released build deliver the same cut.
//! Prints one JSON object per line. See bench/avc_native.md.
#[cfg(not(target_arch = "wasm32"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::collections::BTreeMap;
    use std::time::Instant;

    use effectcraft_color::Label;
    use effectcraft_export::render_queue::{AudioOutput, H264Preset, OutputFormat, OutputModule, RenderQueueItem, RenderSettings, TimeSpan};
    use effectcraft_export::{AvcEligibility, AvcIntermediate, Job, JobOptions, export_async};
    use effectcraft_media::MediaPool;
    use effectcraft_project::{Comp, Footage, ItemId, ItemKind, LayerSource, Project, build};
    use effectcraft_render::passes::block_on;

    let mut args = std::env::args().skip(1);
    let mut next = |what: &str| args.next().ok_or_else(|| format!("missing {what}"));
    let source = std::fs::canonicalize(next("source movie")?)?;
    let dir = std::path::PathBuf::from(next("new output directory")?);
    let preset = match next("preset")?.as_str() {
        "speed" => H264Preset::Speed,
        "balanced" => H264Preset::Balanced,
        _ => return Err("choose speed or balanced".into()),
    };
    let interval: u32 = next("group length")?.parse()?;
    let pairs: usize = next("pair count")?.parse()?;
    let mut edits = Vec::new();
    for edit in args {
        let (name, shots) = edit.split_once('=').ok_or("expected NAME=FROM-TO,...")?;
        let shots = shots
            .split(',')
            .map(|shot| {
                let (from, to) = shot.split_once('-').ok_or("expected FROM-TO")?;
                Ok((from.parse()?, to.parse()?))
            })
            .collect::<Result<Vec<(i64, i64)>, Box<dyn std::error::Error>>>()?;
        edits.push((name.to_owned(), shots));
    }
    if edits.is_empty() || interval < 2 {
        return Err("supply an edit and at least two frames per group".into());
    }
    std::fs::create_dir(&dir)?;
    let dir = std::fs::canonicalize(dir)?;

    // One plain layer per shot. A single uncut shot also renders the donor.
    let timeline = |footage: &Footage, shots: &[(i64, i64)]| -> (Project, ItemId, ItemId) {
        let rate = footage.frame_rate;
        let mut project = Project::default();
        let total = shots.iter().map(|(from, to)| to - from).sum();
        let mut comp = Comp::new(footage.width, footage.height, rate, rate.tick_of(total));
        let item = project.add_item("Capture", Label::Aqua, None, ItemKind::Footage(footage.clone()));
        let mut at = 0;
        for &(from, to) in shots {
            let mut layer = build::layer(&mut project, &comp, "Shot", LayerSource::Footage { item }, (comp.width, comp.height), None);
            layer.start_time = rate.tick_of(at - from);
            layer.in_point = rate.tick_of(at);
            at += to - from;
            layer.out_point = rate.tick_of(at);
            comp.layers.push(layer);
        }
        let comp = project.add_item("Edit", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        (project, comp, item)
    };
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let output = OutputModule { keyframe_interval: interval, audio: AudioOutput::Off, h264_preset: preset, ..OutputModule::for_format(OutputFormat::H264) };
    fn job<'a>(project: &'a Project, comp: ItemId, pool: &'a MediaPool, settings: &'a RenderSettings, output: &'a OutputModule, path: &'a str) -> Job<'a> {
        Job {
            project,
            footage: pool,
            expr: None,
            accel: None,
            comp,
            settings,
            output,
            path,
            sink: None,
            nested_switches: true,
            options: JobOptions { strict_footage: true, ..Default::default() },
        }
    }

    let master = effectcraft_media::probe(&source)?;
    let rate = master.frame_rate;
    let frames = rate.frame_at(master.duration);
    let (project, comp, _) = timeline(&master, &[(0, frames)]);
    let cuts: Vec<_> = (1..).map(|i| i * i64::from(interval)).take_while(|&i| i < frames).map(|i| rate.tick_of(i)).collect();
    let pool = MediaPool::new();
    let started = Instant::now();
    let clip = block_on(AvcIntermediate::render(job(&project, comp, &pool, &settings, &output, "capture.mp4"), &cuts, 1 << 30, &mut |_| true))?;
    let capture = started.elapsed().as_secs_f64();
    let donor = dir.join("donor.mp4");
    std::fs::write(&donor, clip.bytes())?;
    println!(r#"{{"donor":true,"seconds":{capture},"frames":{frames},"bytes":{}}}"#, clip.bytes().len());

    let footage = effectcraft_media::probe(&donor)?;
    for (name, shots) in edits {
        let (mut project, comp, item) = timeline(&footage, &shots);
        let released = dir.join(format!("{name}-released.mp4"));
        let mut queued = RenderQueueItem::new(1, comp);
        queued.settings = settings.clone();
        queued.output = OutputModule { output: released.to_str().ok_or("non-UTF8 path")?.into(), ..output.clone() };
        project.render_queue.push(queued);
        std::fs::write(dir.join(format!("{name}.ecproj")), project.to_file_json()?)?;
        project.render_queue.clear();

        let sources = BTreeMap::from([(item, clip.clone())]);
        for pair in 0..pairs {
            for copy in [pair % 2 == 1, pair % 2 == 0] {
                // A new pool forgets decoded frames, as a new process would.
                let pool = MediaPool::new();
                let arm = if copy { "copy" } else { "fresh" };
                let path = dir.join(format!("{name}-{arm}.mp4"));
                let target = job(&project, comp, &pool, &settings, &output, path.to_str().ok_or("non-UTF8 path")?);
                let started = Instant::now();
                let report = if copy {
                    block_on(AvcIntermediate::export_bridged(&target, &sources, &mut |_| true))?
                } else {
                    block_on(export_async(&target, &mut |_| true))?
                };
                let seconds = started.elapsed().as_secs_f64();
                let (route, copied) = match (copy, AvcIntermediate::census(&target, &sources)) {
                    (false, _) => ("fresh", 0),
                    (true, AvcEligibility::Eligible { copied, .. }) => ("eligible", copied),
                    (true, AvcEligibility::Bridge { copied, .. }) => ("bridge", copied),
                    (true, AvcEligibility::Unverified) => ("unverified", 0),
                    (true, AvcEligibility::NoWholeGroup) => ("no_group", 0),
                    (true, AvcEligibility::NoLegalJoin) => ("no_join", 0),
                };
                println!(
                    r#"{{"edit":"{name}","pair":{pair},"arm":"{arm}","route":"{route}","seconds":{seconds},"frames":{},"copied":{copied},"bytes":{}}}"#,
                    report.frames, report.bytes
                );
            }
        }
    }
    Ok(())
}

#[cfg(target_arch = "wasm32")]
fn main() {}
