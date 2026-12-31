//! Native idle spool differential probe. Pass a new directory, hevc or av1,
//! and 2, 3 or 4 seconds per closed group. Keep both movies for decode checks.
//! Add "ahead" to exercise the default 720p budget (one 2-second group,
//! cold fallback for 3 or 4 seconds), or "whole" to replay the entire movie.
//! The moving card and synthetic idle grants are local to this experiment.
#[cfg(not(target_arch = "wasm32"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::sync::Arc;
    use std::sync::atomic::AtomicU64;
    use std::time::Instant;

    use effectcraft_color::Label;
    use effectcraft_export::render_queue::{AudioOutput, OutputFormat, OutputModule, RateControlMode, RenderSettings, TimeSpan};
    use effectcraft_export::speculate::{Conditions, IdleExport, Power, Revision, Speculator};
    use effectcraft_export::{Job, JobOptions, export};
    use effectcraft_project::{Comp, ItemKind, Keyframe, LayerSource, Project, Solid, Value, build};
    use effectcraft_render::NoFootage;
    use effectcraft_time::FrameRate;

    let mut args = std::env::args().skip(1);
    let dir = std::path::PathBuf::from(args.next().ok_or("provide a new output directory")?);
    let format = match args.next().as_deref() {
        Some("hevc") => OutputFormat::Hevc,
        Some("av1") => OutputFormat::Av1,
        _ => return Err("choose hevc or av1".into()),
    };
    let seconds: u32 = args.next().ok_or("provide group length in seconds")?.parse()?;
    let whole = match args.next().as_deref() {
        None => None,
        Some("ahead") => Some(false),
        Some("whole") => Some(true),
        Some(_) => return Err("choose ahead or whole".into()),
    };
    if !(2..=4).contains(&seconds) || args.next().is_some() {
        return Err("choose a group length from 2 to 4 seconds".into());
    }
    std::fs::create_dir(&dir)?;
    let reference = dir.join("fresh.mp4");
    let joined = dir.join("joined.mp4");

    // Make the middle group a distinct action between a cold prefix and
    // a cold short tail. Fractional cadence exercises the original time grid.
    let rate = FrameRate::new(60_000, 1001);
    let interval = 60 * seconds;
    let count = i64::from(interval) * 2 + 17;
    let (width, height) = if whole.is_some() { (1280, 720) } else { (320, 180) };
    let mut project = Project::default();
    let mut comp = Comp::new(width, height, rate, rate.tick_of(count));
    let solid = Solid { width: 32, height: 48, color: [0.9, 0.2, 0.1], pixel_aspect: 1.0 };
    let item = project.add_item("Card", Label::Red, None, ItemKind::Solid(solid));
    let mut card = build::layer(&mut project, &comp, "Card", LayerSource::Solid { item }, (32, 48), None);
    card.props.prop_mut("transform/position").ok_or("missing position")?.keys =
        [(0, 20.0), (count, 300.0)].into_iter().map(|(k, x)| Keyframe::new(rate.tick_of(k), Value::Vec3([x, 90.0, 0.0]))).collect();
    comp.layers.push(card);
    let id = project.add_item("Motion", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let mut output = OutputModule::for_format(format);
    output.codec.rate_control = RateControlMode::Quality;
    output.keyframe_interval = interval;
    output.audio = AudioOutput::On;
    let job = |path| Job {
        project: &project,
        footage: &NoFootage,
        expr: None,
        accel: None,
        comp: id,
        settings: &settings,
        output: &output,
        path,
        sink: None,
        nested_switches: true,
        options: JobOptions { strict_footage: true, ..Default::default() },
    };
    let cold = job(reference.to_str().ok_or("non-UTF8 path")?);
    let candidate = job(joined.to_str().ok_or("non-UTF8 path")?);
    let started = Instant::now();
    let fresh = export(&cold, &mut |_| true)?;
    let cold_time = started.elapsed();
    let sample = || Conditions { idle: true, power: Power::External, spare_memory: 512 << 20, spare_disk: 64 << 20 };
    if std::env::args_os().len() == 4 && std::env::var_os("EFFECTCRAFT_PRERENDER").is_some_and(|v| v == "1") {
        let revision = Revision { clock: Arc::new(AtomicU64::new(1)), expected: 1 };
        let idle = IdleExport::default();
        let mut candidate = candidate;
        candidate.options.idle = Some(&idle);
        let prep = Instant::now();
        let ready = idle.tick(&candidate, std::time::Duration::from_secs(3), revision, sample)?;
        let idle_time = prep.elapsed();
        let clicked = Instant::now();
        let movie = export(&candidate, &mut |_| true)?;
        let click_time = clicked.elapsed();
        let reused = movie.timing.reused_frames;
        let identical = std::fs::read(reference)? == std::fs::read(joined)?;
        println!(
            "format={format:?} interval={interval} cold={cold_time:?} idle={idle_time:?} click={click_time:?} ready={ready} reused={reused} identical={identical}"
        );
        if !ready || reused != u64::from(interval) || !identical || !movie.audio || !fresh.audio || movie.frames != count as u64 {
            return Err("expected one opening group and identical movies including audio".into());
        }
        return Ok(());
    }
    let mut worker = Speculator::default();
    let revision = Revision { clock: Arc::new(AtomicU64::new(1)), expected: 1 };
    worker.set_whole_groups(whole == Some(true));
    let (start, groups) = if whole.is_some() { (0, 3) } else { (u64::from(interval), 1) };
    let ready = worker.prepare_ahead(&candidate, start, groups, revision, false, || Conditions {
        idle: true,
        power: Power::External,
        spare_memory: 512 << 20,
        spare_disk: 64 << 20,
    })?;
    let clicked = Instant::now();
    let movie = worker.export(candidate, &mut |_| true)?;
    let click_time = clicked.elapsed();
    let receipt = worker.receipt();
    let identical = std::fs::read(reference)? == std::fs::read(joined)?;
    println!("format={format:?} interval={interval} cold={cold_time:?} click={click_time:?} ready={ready} identical={identical} {receipt:?}");
    let frames = count as u64;
    if !identical || !movie.audio || !fresh.audio || movie.frames != frames || fresh.frames != frames {
        return Err("expected identical full movies including audio".into());
    }
    check_replay(whole, interval, frames, ready, receipt.replayed_frames)?;
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn check_replay(whole: Option<bool>, interval: u32, frames: u64, ready: bool, replayed: u64) -> Result<(), String> {
    // The default allowance fits 145 frames at 720p. A partial first group
    // cannot produce a ticket, even if a later short tail would fit.
    let expected = match whole {
        Some(true) => frames,
        Some(false) if interval > 145 => 0,
        _ => u64::from(interval),
    };
    let expected_ready = expected != 0;
    if ready != expected_ready || replayed != expected {
        return Err(format!("expected ready={expected_ready} replayed={expected}, got ready={ready} replayed={replayed}"));
    }
    Ok(())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::check_replay;

    #[test]
    fn ahead_requires_both_the_ticket_state_and_exact_replay() {
        for interval in [120, 180, 240] {
            let frames = 2 * u64::from(interval) + 17;
            let fits = interval == 120;
            let replay = if fits { u64::from(interval) } else { 0 };
            let check = |ready, n| check_replay(Some(false), interval, frames, ready, n);
            assert!(check(fits, replay).is_ok());
            assert!(check(!fits, replay).is_err());
            assert!(check(fits, replay + 1).is_err());
            assert!(check(!fits, if fits { 0 } else { u64::from(interval) }).is_err());
        }
    }

    #[test]
    fn whole_includes_the_tail_and_middle_replays_only_one_group() {
        for interval in [120, 180, 240] {
            let group = u64::from(interval);
            let frames = 2 * group + 17;
            assert!(check_replay(Some(true), interval, frames, true, frames).is_ok());
            assert!(check_replay(Some(true), interval, frames, true, 2 * group).is_err());
            assert!(check_replay(None, interval, frames, true, group).is_ok());
            assert!(check_replay(None, interval, frames, false, 0).is_err());
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn main() {}
