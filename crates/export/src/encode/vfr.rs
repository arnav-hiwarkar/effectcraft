//! Native HEVC with variable sample durations. Prove every source instant
//! before opening the destination. Nothing here reads or writes CFR groups.

mod poses;

use super::{
    Av1Muxes, Broadcast, Channels, Comp, Cx, IndexedParallelIterator, Input, MovieSetup, MovieTracks, OutputFormat, Packet, ParallelIterator, Report, Result,
    SampleEntry, Stage, State, VideoEncoder, Write, WriteSample, Writer, WriterOptions, check_movie_stop, enc, fragment, mux_err, period_packets,
};
use crate::hevc_av1::Hevc;
use effectcraft_project::render_queue::RateControlMode;

pub(super) struct Holds<'a> {
    encoder: Hevc<'a>,
    entry: SampleEntry,
    // One run per contiguous pose, independent of seek spacing.
    lengths: Vec<u32>,
    proof: &'static str,
    returns: Option<poses::Returns>,
    group: u32,
}

pub(super) fn plan<'a>(job: &Cx<'a>, setup: &MovieSetup<'_>) -> Option<Holds<'a>> {
    let MovieTracks { w, h, rate, total, .. } = setup.tracks;
    if job.output.format != OutputFormat::Hevc
        || job.output.codec.rate_control != RateControlMode::Quality
        || setup.channels != Channels::Rgb
        || setup.external.is_some()
        || (job.options.hardware.is_some() && job.hardware_open_refused.get().is_none())
        || job.sink.is_some()
        || job.frame_times.is_some()
        || job.deferred()
        || !(8..=65_536).contains(&total)
    {
        return None;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if job.frontier_pictures.is_some() {
        return None;
    }
    // The track clock has already passed movie_clock. Bound every duration
    // to a u32 and split holds at least once per second of presentation.
    let tick = u32::try_from(rate.den).ok()?;
    // Even an all-intra request remains all-intra. Key intervals bound
    // coded pictures between random access points, and every sample is one.
    let limit = (rate.num / rate.den).min(64) as u32;
    let group = limit.min(u32::MAX / tick);
    if group < 8 {
        return None;
    }
    let (lengths, proof) = match event_runs(job, total, group) {
        Some(lengths) => (lengths, "event boundaries"),
        None => (sampled_runs(job, total, group)?, "sampled frames"),
    };
    if lengths.len() as u64 * 8 > total {
        return None;
    }
    if !job.sound() || check_movie_stop(job).is_err() {
        return None;
    }
    let mut output = job.output.clone();
    output.keyframe_interval = 1;
    // Disable the encoder's GOP dictionary and fixed-reference shortcuts.
    // Every submission must independently reset the decoder.
    let encoder = Hevc::new(w, h, rate, &output, setup.codes, 1, job.options.stop).ok()?;
    let entry = encoder.variable_entry()?;
    let returns = poses::Returns::plan(job, &lengths);
    Some(Holds { encoder, entry, lengths, proof, returns, group })
}

// Only called after ExactBatch has checked the generated layer schema.
// At unit stretch a held segment changes at start_time + the right key's
// time. A key on a covered layer still matters when its cover disappears.
fn hold_edges(layer: &effectcraft_project::Layer, edges: &mut Vec<effectcraft_time::Tick>) -> Option<()> {
    use effectcraft_project::keyframe::Interp;
    use effectcraft_time::Tick;

    let transform = layer.transform()?;
    if layer.stretch != 100.0
        || layer.props.any_prop(&mut |p| {
            p.expr.is_some() || (p.is_animated() && !["position", "opacity"].iter().any(|id| transform.get(id).is_some_and(|v| std::ptr::eq(v, p))))
        })
    {
        return None;
    }
    for name in ["position", "opacity"] {
        let keys = &transform.get(name)?.keys;
        if keys.iter().any(|k| k.muted) {
            return None;
        }
        for pair in keys.windows(2) {
            // Before the first key its value is already in effect. Only
            // later keys can introduce changes. The final out side is unused.
            if pair[0].out_interp != Interp::Hold || pair[0].time >= pair[1].time {
                return None;
            }
            edges.push(Tick(layer.start_time.0.checked_add(pair[1].time.0)?));
        }
    }
    Some(())
}

// A static stack can still flash for a single frame. Inspect the actual
// export clock, including subranges and rate conversion, before collapsing
// any work. Only layer activity and certified step changes are admitted.
fn event_runs(job: &Cx<'_>, total: u64, group: u32) -> Option<Vec<u32>> {
    use effectcraft_project::render_queue::FrameSample;
    use effectcraft_time::Tick;

    let comp = job.comp()?;
    if total <= 2 * u64::from(group) || !(1..=crate::cert::MAX_LAYERS).contains(&comp.layers.len()) {
        return None;
    }
    // Validate the bounded generated-layer schema before traversing any
    // property tree. This also rejects clock-dependent procedural effects.
    let first = crate::cert::ExactBatch::for_durations(job, None, &[0])?;
    let mut edges = Vec::with_capacity(2 * comp.layers.len());
    for layer in &comp.layers {
        hold_edges(layer, &mut edges)?;
        // Every admitted sample lies between these two checked endpoints.
        0_i64.checked_sub(layer.start_time.0)?;
        comp.duration.0.checked_sub(layer.start_time.0)?;
        edges.extend([layer.in_point, layer.out_point]);
    }
    edges.sort_unstable();
    edges.dedup();
    let clock = crate::plan::ExportPlan::compile(job.job).ok()?;
    let mut starts = Vec::with_capacity((edges.len() + 2).min(crate::cert::MAX_FRAMES as usize + 1));
    let mut next = 0;
    let mut last = Tick::ZERO;
    for index in 0..total {
        if index.is_multiple_of(64) && check_movie_stop(job).is_err() {
            return None;
        }
        let FrameSample::Progressive(t) = clock.sample(index)? else { return None };
        if t < last || t >= comp.duration {
            return None;
        }
        last = t;
        if index == 0 || edges.get(next).is_some_and(|edge| *edge <= t) {
            // Never compare slot numbers from independent batches.
            if starts.len() == crate::cert::MAX_FRAMES as usize {
                return None;
            }
            starts.push(index);
            // Several edges may fall between adjacent output samples.
            while edges.get(next).is_some_and(|edge| *edge <= t) {
                next += 1;
            }
        }
    }
    let proof = if starts.len() == 1 { first } else { crate::cert::ExactBatch::for_durations(job, None, &starts)? };
    if proof.slots.len() != starts.len() {
        return None;
    }
    starts.push(total);
    let mut lengths = Vec::with_capacity(proof.slots.len());
    let mut at = 0;
    for run in proof.slots.chunk_by(|a, b| a == b) {
        let end = at + run.len();
        lengths.push(u32::try_from(starts[end] - starts[at]).ok()?);
        at = end;
    }
    Some(lengths)
}

fn sampled_runs(job: &Cx<'_>, total: u64, group: u32) -> Option<Vec<u32>> {
    let mut lengths = Vec::<u32>::new();
    let mut start = 0u64;
    while start < total {
        let end = (start + u64::from(group)).min(total);
        let frames: Vec<_> = (start..end).collect();
        let previous = start.checked_sub(1);
        let proof = crate::cert::ExactBatch::for_durations(job, previous, &frames)?;
        if proof.slots.len() != frames.len() {
            return None;
        }
        // Equal non-neighbours cannot extend a sample past a pulse or cut.
        // Reclassify the preceding instant in this proof. Only the first
        // run can join it, even when another run also maps to slot zero.
        for (i, run) in proof.slots.chunk_by(|a, b| a == b).enumerate() {
            let length = u32::try_from(run.len()).ok()?;
            if i == 0 && previous.is_some() && run.first() == Some(&0) {
                *lengths.last_mut()? += length;
            } else {
                lengths.push(length);
            }
        }
        if lengths.len() as u64 * 8 > total {
            return None;
        }
        start = end;
    }
    Some(lengths)
}

/// Preserve the native grid for readers that estimate it from the median
/// sample duration. Both edges are one frame, including the final sample.
/// The centre carries all the remaining time in one stts delta.
pub(super) fn spans(length: u32) -> [u32; 3] {
    match length {
        0 | 1 => [length, 0, 0],
        2 => [1, 1, 0],
        n => [1, n - 2, 1],
    }
}

// Both the checkpoint and the writer must split long holds at the same
// seek boundaries, even when one proof bridges multiple classification windows.
fn seek_groups(length: u32, group: u32) -> impl Iterator<Item = u32> {
    (0..length).step_by(group as usize).map(move |start| group.min(length - start))
}

fn check_renderer(job: &Cx<'_>) -> Result<()> {
    check_movie_stop(job)?;
    if !job.sound() || job.choice().is_none_or(|c| c.renderer != crate::JobRenderer::Cpu) {
        return Err(enc("Renderer changed during a certified HEVC hold"));
    }
    Ok(())
}

async fn encode_pose(encoder: &mut Hevc<'_>, job: &Cx<'_>, comp: &Comp, index: u64, (w, h): (u32, u32), input: Input) -> Result<Packet> {
    let frames = job.movie_frames(comp, vec![index], &crate::pipeline::Held::new(), (Channels::Rgb, w, h), input).await;
    let [picture] = frames.as_slice() else { return Err(enc("Missing HEVC hold picture")) };
    check_renderer(job)?;
    if let Some(kept) = job.kept.get() {
        let clean = kept.self_contained(index);
        kept.forget(index);
        if !clean {
            return Err(enc("Untracked input to a certified HEVC hold"));
        }
    }
    let packets = job.timed(Stage::Encode, || encoder.encode(picture, index))?;
    let [packet]: [Packet; 1] = packets.try_into().map_err(|_| enc("Expected one HEVC hold access unit"))?;
    if !period_packets::closed_sample(&packet, 0) {
        return Err(enc("HEVC hold requires an independent IDR without reordering"));
    }
    Ok(packet)
}

impl Holds<'_> {
    pub(super) async fn write(mut self, job: &Cx<'_>, comp: &Comp, st: &mut State<'_>, setup: MovieSetup<'_>) -> Result<Report> {
        // Keep the original worker grant and render window alive until finish.
        let MovieSetup { tracks, mut cursor, span_end, samples, window, limits: _limits, .. } = setup;
        let MovieTracks { rate, brand, movie_ts, total, w, h, .. } = tracks;
        let with_audio = tracks.audio.is_some();
        let path = job.place_stream(w, h, total, rate.as_f64(), with_audio);
        check_movie_stop(job)?;
        let first = job.timed(Stage::Write, || job.create(&path))?;
        let mut file = Broadcast { first, copies: Vec::new() };
        let mut options = WriterOptions::new(brand);
        options.movie_timescale = movie_ts;
        // A fragment checkpoint counts coded samples, not presentation
        // ticks. Use precisely the spans that will be handed to the muxer.
        let expected = self.lengths.iter().flat_map(|&n| seek_groups(n, self.group)).flat_map(spans).filter(|&n| n != 0).count() as u64;
        let mut mux: Writer = job.timed(Stage::Write, || fragment::Mux::new(&mut file, options, job.options.fragmented_mp4, expected).map_err(mux_err))?;
        let (video, mut audio) = tracks.add(job, comp, self.entry, None, &mut mux)?;
        let input = self.encoder.input(job.project.settings.bit_depth);
        let mut index = 0;
        let mut heard = 0;
        let mut written = 0;
        let mut encodes = 0;
        for (run, &length) in self.lengths.iter().enumerate() {
            check_renderer(job)?;
            let mut fresh = None;
            let packet = match self.returns.as_ref().and_then(|r| r.packet(run)) {
                Some(saved) => saved,
                None => {
                    encodes += 1;
                    fresh.insert(encode_pose(&mut self.encoder, job, comp, index, (w, h), input).await?)
                }
            };
            for shown in seek_groups(length, self.group) {
                check_renderer(job)?;
                audio.drain(job, &mut mux)?;
                job.timed(Stage::Write, || -> Result<()> {
                    for count in spans(shown).into_iter().filter(|&n| n != 0) {
                        let duration = count.checked_mul(rate.den as u32).ok_or_else(|| enc("HEVC hold duration overflow"))?;
                        let sample = WriteSample { data: &packet.data, duration, composition_offset: 0, is_sync: true };
                        mux.write_sample(video, sample).map_err(mux_err)?;
                        written += 1;
                    }
                    Ok(())
                })?;
                index += u64::from(shown);
                // Preserve the CFR mix boundaries, including a partial last frame.
                while let Some(next) = window.next_end(heard, total).filter(|next| *next <= index) {
                    let until = if next == total { span_end } else { job.settings.frame_time(comp, next) };
                    audio.until(job, &mut mux, until, &mut cursor)?;
                    heard = next;
                }
                st.advance(u64::from(shown))?;
            }
            if let Some(returns) = &mut self.returns {
                returns.finish(run, fresh);
            }
        }
        check_movie_stop(job)?;
        if index != total || !self.encoder.flush()?.is_empty() {
            return Err(enc("Incomplete HEVC hold timeline"));
        }
        audio.until(job, &mut mux, span_end, &mut cursor)?;
        audio.finish(job, &mut mux, samples)?;
        job.timed(Stage::Write, || mux.finish().map_err(mux_err).and_then(|out| out.flush().map_err(mux_err)))?;
        let bytes = job.timed(Stage::Write, || file.first.finish())?;
        if let Some(stats) = &job.hevc_vfr {
            let _ = stats.set((encodes, written, self.proof));
        }
        Ok(Report { path, frames: 0, width: w, height: h, seconds: 0.0, bytes, audio: with_audio, log: None, overflow: vec![], timing: Default::default() })
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;
