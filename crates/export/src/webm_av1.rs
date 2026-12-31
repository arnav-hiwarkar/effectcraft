//! WebM with AV1 video (`V_AV1`, CodecPrivate = the `av1C` record, per the AV1-in-Matroska
//! codec mapping) and Opus audio. Frames render in batches limited by thread count and memory, and are encoded in GOP order
//! (AV1 inter frames reference the previous frame); each group becomes one or more Clusters whose
//! SimpleBlocks carry the key-frame flag only on AV1 key frames (the Cues-less layout of the
//! VP9 writer: players seek by scanning clusters).

#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod fanout;

use std::io::Write;
use std::sync::Arc;

use effectcraft_project::Comp;
use effectcraft_render::reads::ReadFiles;
use effectcraft_time::Tick;

use crate::encode::{Input, Packet, Pixels, VideoEncoder, priors};
use crate::kept::{Runs, Stream, StreamPlan};
use crate::pipeline::{Beside, Stage};
use crate::webm::cluster::{Packet as WebmPacket, write_clusters};
use crate::webm::{OpusMix, OpusTrack, finish_segment, frame_ms, video_track, webm_head};
use crate::{Cx, Report, Result, State, io};

pub(crate) struct Block {
    ms: i64,
    track: u64,
    key: bool,
    data: Vec<u8>,
    discard_ns: u32,
}

impl Block {
    fn packet(&self) -> WebmPacket<'_> {
        WebmPacket { ms: self.ms, track: self.track, key: self.key, prev_ms: None, data: &self.data, alpha: None, discard_ns: self.discard_ns }
    }
}

/// Keep the next frame for a later export.
fn keep(stream: &Option<Stream<'_, '_>>, p: &Packet) {
    if let Some(stream) = stream {
        stream.add(&p.data, None, p.key, 0, 0);
    }
}

/// A native ladder borrows each source image only until the next picture.
/// Packet sharing in the MP4 path is separate and never sees these pixels.
pub(crate) trait Renditions: Send {
    fn open(&mut self, job: &Cx, video_track: &[u8], live: bool);
    fn needs_image(&self) -> bool;
    fn prepare(&mut self, job: &Cx, comp: &Comp, first: u64, input: Input, size: (u32, u32)) -> Result<Arc<Pixels>>;
    fn picture(&mut self, job: &Cx, index: u64, encoder: &crate::hevc_av1::Av1, pixels: &Pixels, packets: &[Packet]);
    fn drain(&mut self, job: &Cx, until: Tick, end: u64, leader: &[Block], mix: &mut OpusMix);
}

pub(crate) async fn webm_av1(job: &Cx<'_>, comp: &Comp, w: u32, h: u32, st: &mut State<'_>, mut ladder: Option<&mut dyn Renditions>) -> Result<Report> {
    let rate = job.settings.rate(comp);
    let codes = crate::encode::output_codes(&job.project.settings, job.output.channels);
    let keyint = job.output.keyint(rate.as_f64());
    let make = || crate::hevc_av1::Av1::for_job(job, w, h, rate, codes);
    let opening = crate::gop::Opening::new(job, keyint, w, h, 0..st.total, make)?;
    let private = opening.first()?.av1c();
    let (span_start, span_end) = job.settings.span(comp);
    let mut audio = OpusTrack::new(job, span_start, span_end)?;
    let with_audio = audio.enabled();
    let total = st.total;
    let frame_ms = |k: u64| frame_ms(rate, k);
    let duration_ms = audio.duration_ms(rate, total);

    let path = job.place_stream(w, h, total, rate.as_f64(), with_audio);
    // Each write is timed before its error is passed on: a failed export's line keeps the time.
    let mut file = job.timed(Stage::Write, || job.create(&path))?;
    // The codes the encoder is configured with and writes in its sequence header (`hevc_av1::Av1`).
    // Its pixel conversion, `Yuv420::convert`, is BT.709 whatever the codes, matching their
    // matrix 1; a change to either has to keep the two in step.
    let v = video_track("V_AV1", Some(&private), rate, w, h, false, codes);
    let (head, size_pos, seg_start) = webm_head(duration_ms, &v, &audio);
    job.timed(Stage::Write, || file.write_all(&head).map_err(io))?;
    let mut seg_len = head.len() as u64 - seg_start;

    let mut audio_until = |until: Tick, blocks: &mut Vec<Block>, finish: bool, mix: Option<&mut OpusMix>| {
        audio.until_mixed(job, until, finish, mix, |ms, data, discard_ns| blocks.push(Block { ms, track: 2, key: true, data, discard_ns }))
    };

    let window = crate::admission::admit(job, comp, st.total)?;
    let flush_blocks = |blocks: &mut Vec<Block>, file: &mut crate::out::Out, seg_len: &mut u64| -> Result<()> {
        if !blocks.is_empty() {
            write_clusters(file, seg_len, blocks, Block::packet)?;
        }
        Ok(())
    };
    let mut blocks = vec![];
    // RGB, or the alpha matte alone (Channels: Alpha); AV1 in WebM carries no alpha track.
    let channels = job.output.channels;
    let input = opening.first()?.input(job.project.settings.bit_depth);
    let producer = priors::Producer::new(job, comp, (w, h));
    let packed = opening.parallel() && job.gpu_gop_planes();
    let render = |ks| job.gop_frames(comp, ks, (channels, w, h), input, packed);
    let held = crate::pipeline::Held::new();
    let batch_frames = |ks| job.movie_frames(comp, ks, &held, (channels, w, h), input);
    let beside = Beside::shared();
    let plan = StreamPlan::closed(job.output.codec.rate_control, keyint, total);
    let stream = Stream::new(job, comp, plan, || format!("{codes:?}{private:?}"));
    let mut runs = Runs::new(stream.as_ref(), total, 1);
    runs.repeat(opening.lanes());
    // Freeze the packing and repeat plan above. A hit needs only the track
    // description. Never allocate the other lanes until a fresh range starts.
    let mut initial = Some(opening);
    let mut active = None;
    let mut i = 0;
    let mut pixels = Vec::new();
    let mut previous: Option<(u64, Arc<Pixels>, Option<ReadFiles>)> = None;
    while i < total {
        let part = runs.next(i);
        if i == 0
            && let Some(rungs) = &mut ladder
        {
            // A cache handle does not tell us whether this run will replay.
            // New controllers require one uninterrupted live range from zero.
            rungs.open(job, &v, part.fresh && part.start == 0 && part.end == total);
        }
        let end = window.movie_end(i, part.end);
        let advanced = if let Some(unit) = part.unit {
            // Neither the track encoder nor a completed range is needed
            // while replaying. A later miss opens its own closed groups.
            initial = None;
            active = None;
            for (k, p) in (i..end).zip(unit.packets.iter_mut().skip((i - part.start) as usize)) {
                blocks.push(Block { ms: frame_ms(k), track: 1, key: p.key, discard_ns: 0, data: std::mem::take(&mut p.data) });
            }
            st.advance(end - i)?;
            true
        } else {
            if part.fresh {
                // A failed repeat lookup can also join two fresh ranges.
                drop(active.take());
                let opening = match initial.take() {
                    Some(all) if part.end == total => all,
                    Some(all) => {
                        let first = all.into_first().ok_or_else(|| io("missing AV1 track encoder"))?;
                        crate::gop::Opening::new(job, keyint, w, h, 0..part.end, || Ok(first))?
                    }
                    None => crate::gop::Opening::new(job, keyint, w, h, part.start..part.end, make)?,
                };
                let mut gops = opening.finish(true, make)?;
                crate::encode::trim_av1_caches(gops.encoders(), part.start..part.end, keyint, |encoder| encoder.single_gop(u64::from(keyint)));
                active = Some(gops);
            }
            let gops = active.as_mut().ok_or_else(|| io("missing AV1 encoder for fresh range"))?;
            // Parallel GOPs render their own frames. A single stream renders one batch ahead.
            let parallel = gops.parallel();
            if let Some(rungs) = ladder.as_deref_mut().filter(|r| r.needs_image()) {
                // Use the same adjacent holds as movie_frames. Cache the packed
                // inputs across windows, never a float image or a coded packet.
                for (key, run) in job.runs(comp, &(i..end).collect::<Vec<_>>()) {
                    let Some(&first) = run.first() else { continue };
                    let held = previous.take().filter(|(last, _, _)| Some(*last) == key);
                    let carried = held.is_some();
                    let (px, files) = if let Some((_, px, files)) = held {
                        (px, files)
                    } else {
                        if job.options.stop.is_some_and(|stop| stop.load(std::sync::atomic::Ordering::Relaxed)) {
                            return Err(crate::ExportError::Cancelled);
                        }
                        let px = rungs.prepare(job, comp, first, input, (w, h))?;
                        // Stream::add consumes the record for each submitted
                        // tick. Carry the original record through held windows.
                        (px, key.and_then(|_| job.kept.get()?.files(first)))
                    };
                    // Every presentation tick still advances every bitrate history.
                    for k in run {
                        if job.options.stop.is_some_and(|stop| stop.load(std::sync::atomic::Ordering::Relaxed)) {
                            return Err(crate::ExportError::Cancelled);
                        }
                        if (carried || k != first)
                            && let Some(kept) = job.kept.get()
                        {
                            match &files {
                                Some(files) => kept.note(k, files.clone()),
                                None => kept.forget(k),
                            }
                        }
                        let packets = job.timed(Stage::Encode, || priors::submit_av1(producer.as_ref(), gops.first(), &px, k))?;
                        rungs.picture(job, k, gops.first(), &px, &packets);
                        for p in packets {
                            keep(&stream, &p);
                            blocks.push(Block { ms: frame_ms(k), track: 1, key: p.key, discard_ns: 0, data: p.data });
                        }
                    }
                    previous = key.map(|key| (key, px, files));
                }
            } else if parallel {
                let packets = gops.batch(job, i..end, render, |enc, px, k| priors::submit_av1_gop(producer.as_ref(), enc, px, k), |n| st.advance(n)).await?;
                for (k, ps) in (i..end).zip(packets) {
                    for p in ps {
                        keep(&stream, &p);
                        blocks.push(Block { ms: frame_ms(k), track: 1, key: p.key, discard_ns: 0, data: p.data });
                    }
                }
            } else {
                // A failed scaled suffix may have left a rate-only prefix.
                previous = None;
                // Keep the inter-frame encoder in order while rendering one batch ahead.
                let next_end = window.movie_end(end, part.end);
                if pixels.is_empty() {
                    pixels = batch_frames((i..end).collect()).await;
                }
                let venc = gops.first();
                let ready = std::mem::take(&mut pixels);
                let encode = || -> Result<()> {
                    for (j, px) in ready.into_iter().enumerate() {
                        let k = i + j as u64;
                        let packets = job.timed(Stage::Encode, || priors::submit_av1_shared(producer.as_ref(), venc, &px, k))?;
                        // Rate-only ladders keep the ordinary held-picture and
                        // render-ahead paths. No second conversion or image copy.
                        if let Some(rungs) = &mut ladder {
                            rungs.picture(job, k, venc, &px, &packets);
                        }
                        for p in packets {
                            keep(&stream, &p);
                            blocks.push(Block { ms: frame_ms(k), track: 1, key: p.key, discard_ns: 0, data: p.data });
                        }
                    }
                    Ok(())
                };
                let (encoded, next) = job.beside(beside, batch_frames((end..next_end).collect()), encode).await?;
                encoded?;
                pixels = next;
            }
            parallel
        };
        if end == part.end
            && let Some(stream) = &stream
        {
            stream.finish();
        }
        if window.ends_group(end, total) {
            let t_end = if end >= total { span_end } else { job.settings.frame_time(comp, end) };
            let mut mix = OpusMix::default();
            let shared = ladder.as_ref().map(|_| &mut mix);
            job.timed_if(with_audio, Stage::Audio, || audio_until(t_end, &mut blocks, end >= total, shared))?;
            job.timed(Stage::Write, || flush_blocks(&mut blocks, &mut file, &mut seg_len))?;
            if let Some(rungs) = &mut ladder {
                rungs.drain(job, t_end, end, &blocks, &mut mix);
            }
            blocks.clear();
        }
        if !advanced {
            st.advance(end - i)?;
        }
        i = end;
    }
    if total == 0 {
        job.timed_if(with_audio, Stage::Audio, || audio_until(span_end, &mut blocks, true, None))?;
        job.timed(Stage::Write, || flush_blocks(&mut blocks, &mut file, &mut seg_len))?;
    }
    let bytes = finish_segment(job, file, size_pos, seg_len)?;
    Ok(Report { path, frames: 0, width: w, height: h, seconds: 0.0, bytes, audio: with_audio, log: None, overflow: vec![], timing: Default::default() })
}
