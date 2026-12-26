//! Native HEVC with variable sample durations. Prove every source instant
//! before opening the destination. Nothing here reads or writes CFR groups.

mod poses;

use super::*;
use crate::hevc_av1::Hevc;
use effectcraft_project::render_queue::RateControlMode;

pub(super) struct Holds<'a> {
    encoder: Hevc<'a>,
    entry: SampleEntry,
    // One run per contiguous pose, independent of seek spacing.
    lengths: Vec<u32>,
    returns: Option<poses::Returns>,
    group: u32,
}

pub(super) fn plan<'a>(job: &Cx<'a>, setup: &MovieSetup<'_>) -> Option<Holds<'a>> {
    let MovieTracks { w, h, rate, total, .. } = setup.tracks;
    if job.output.format != OutputFormat::Hevc
        || job.output.codec.rate_control != RateControlMode::Quality
        || setup.channels != Channels::Rgb
        || setup.external.is_some()
        || job.options.hardware.is_some()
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
    Some(Holds { encoder, entry, lengths, returns, group })
}

/// Preserve the native grid for readers that estimate it from the median
/// sample duration. Both edges are one frame, including the final sample.
/// The centre carries all the remaining time in one stts delta.
pub(super) fn spans(length: u8) -> [u8; 3] {
    match length {
        0 | 1 => [length, 0, 0],
        2 => [1, 1, 0],
        n => [1, n - 2, 1],
    }
}

// Shared by the fragmented writer's announced sample count and emission.
// The planner limits each interval to 8..=64 frames, except a short tail.
fn intervals(length: u32, group: u32) -> impl Iterator<Item = u8> {
    (0..length).step_by(group as usize).map(move |start| (length - start).min(group) as u8)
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
        let expected = self.lengths.iter().flat_map(|&n| intervals(n, self.group)).flat_map(spans).filter(|&n| n != 0).count() as u64;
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
            for shown in intervals(length, self.group) {
                check_renderer(job)?;
                audio.drain(job, &mut mux)?;
                job.timed(Stage::Write, || -> Result<()> {
                    for count in spans(shown).into_iter().filter(|&n| n != 0) {
                        let duration = u32::from(count).checked_mul(rate.den as u32).ok_or_else(|| enc("HEVC hold duration overflow"))?;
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
            let _ = stats.set((encodes, written));
        }
        Ok(Report { path, frames: 0, width: w, height: h, seconds: 0.0, bytes, audio: with_audio, log: None, overflow: vec![], timing: Default::default() })
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;
