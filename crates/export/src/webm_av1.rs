//! WebM with AV1 video (`V_AV1`, CodecPrivate = the `av1C` record, per the AV1-in-Matroska
//! codec mapping) and Opus audio. Frames render in batches limited by thread count and memory, and are encoded in GOP order
//! (AV1 inter frames reference the previous frame); each group of frames becomes one Cluster whose
//! SimpleBlocks carry the key-frame flag only on AV1 key frames (the Cues-less layout of the
//! VP9 writer: players seek by scanning clusters).

use std::io::Write;

use effectcraft_project::Comp;
use effectcraft_project::render_queue::{Channels, RateControlMode};
use effectcraft_render::disk_cache::EncodedPacket;
use effectcraft_time::Tick;

use crate::encode::{Packet, VideoEncoder, encode_gop_frame};
use crate::kept::{Grid, Runs, Stream};
use crate::pipeline::{Beside, Stage};
use crate::webm::{CLUSTER, OpusTrack, el, el_uint, finish_segment, frame_ms, video_track, vint, webm_head};
use crate::{Cx, Report, Result, State, io, wants_audio};

struct Block {
    ms: i64,
    track: u64,
    key: bool,
    data: Vec<u8>,
}

fn cluster(blocks: &mut [Block]) -> Vec<u8> {
    blocks.sort_by_key(|b| (b.ms, b.track));
    let base = blocks.first().map_or(0, |b| b.ms);
    let mut body = vec![];
    el_uint(&mut body, 0xE7, base.max(0) as u64);
    for b in blocks.iter() {
        let rel = (b.ms - base).clamp(i16::MIN as i64, i16::MAX as i64) as i16;
        let mut p = vint(b.track);
        p.extend_from_slice(&rel.to_be_bytes());
        p.push(if b.key { 0x80 } else { 0x00 });
        p.extend_from_slice(&b.data);
        el(&mut body, 0xA3, &p);
    }
    let mut out = vec![];
    el(&mut out, CLUSTER, &body);
    out
}

/// Keep the next frame for a later export.
fn keep(stream: &Option<Stream<'_, '_>>, p: &Packet) {
    if let Some(stream) = stream {
        stream.add(&[EncodedPacket { data: p.data.clone(), key: p.key, offset: 0, after: 0 }], 0);
    }
}

pub(crate) async fn webm_av1(job: &Cx<'_>, comp: &Comp, w: u32, h: u32, st: &mut State<'_>) -> Result<Report> {
    let rate = job.settings.rate(comp);
    let codes = crate::encode::output_codes(&job.project.settings, job.output.channels);
    let keyint = job.output.keyint(rate.as_f64());
    let new_gops = |frames| crate::gop::Gops::new(job, keyint, w, h, frames, || crate::hevc_av1::Av1::new(w, h, rate, job.output, codes));
    let mut gops = new_gops(0..st.total)?;
    let with_audio = wants_audio(job);
    let (span_start, span_end) = job.settings.span(comp);
    let mut audio = OpusTrack::new(job, with_audio, span_start)?;
    let total = st.total;
    let frame_ms = |k: u64| frame_ms(rate, k);
    let duration_ms = frame_ms(total) as f64;

    let path = job.place_stream(w, h, total, rate.as_f64(), with_audio);
    // Each write is timed before its error is passed on: a failed export's line keeps the time.
    let mut file = job.timed(Stage::Write, || job.create(&path))?;
    // The codes the encoder is configured with and writes in its sequence header (`hevc_av1::Av1`).
    // Its pixel conversion, `Yuv420::convert`, is BT.709 whatever the codes, matching their
    // matrix 1; a change to either has to keep the two in step.
    let v = video_track("V_AV1", Some(&gops.first().av1c()), rate, w, h, false, codes);
    let (head, size_pos, seg_start) = webm_head(duration_ms, &v, &audio);
    job.timed(Stage::Write, || file.write_all(&head).map_err(io))?;
    let mut seg_len = head.len() as u64 - seg_start;

    let mut audio_until =
        |until: Tick, blocks: &mut Vec<Block>, finish: bool| audio.until(job, until, finish, |ms, data| blocks.push(Block { ms, track: 2, key: true, data }));

    let window = crate::admission::admit(job, comp, st.total);
    let flush_blocks = |blocks: &mut Vec<Block>, file: &mut crate::out::Out, seg_len: &mut u64| -> Result<()> {
        if !blocks.is_empty() {
            let c = cluster(blocks);
            file.write_all(&c).map_err(io)?;
            *seg_len += c.len() as u64;
            blocks.clear();
        }
        Ok(())
    };
    let mut blocks = vec![];
    // RGB, or the alpha matte alone (Channels: Alpha); AV1 in WebM carries no alpha track.
    let channels = if job.output.channels == Channels::Alpha { Channels::Alpha } else { Channels::Rgb };
    let input = gops.first().input(job.project.settings.bit_depth);
    let render = |_: u64, img: effectcraft_raster::Image| input.pack(job, comp, &img, channels, w, h);
    let held = crate::pipeline::Held::new();
    let batch_frames = |ks| job.movie_frames(comp, ks, &held, (channels, w, h), input);
    let beside = Beside::shared();
    let placed = job.output.codec.rate_control == RateControlMode::Bitrate;
    let stream = Stream::new(job, comp, Grid::Every(keyint.into()), placed, 1, total, &format!("{codes:?}{:?}", gops.first().av1c()));
    let mut runs = Runs::new(stream.as_ref(), total, 1);
    let mut i = 0;
    let mut pixels = Vec::new();
    while i < total {
        let part = runs.next(i);
        let end = window.movie_end(i, part.end);
        if part.fresh && (part.start, part.end) != (0, total) {
            gops = new_gops(part.start..part.end)?;
        }
        // Parallel GOPs render their own frames; a single stream renders one batch ahead.
        let parallel = gops.parallel() || part.unit.is_some();
        if let Some(unit) = part.unit {
            for (k, p) in (i..end).zip(unit.packets.iter().skip((i - part.start) as usize)) {
                blocks.push(Block { ms: frame_ms(k), track: 1, key: p.key, data: p.data.clone() });
            }
            st.advance(end - i)?;
        } else if parallel {
            let packets = gops.batch(job, comp, i..end, render, |enc, px, k| encode_gop_frame(enc, px, k), |n| st.advance(n)).await?;
            for (k, ps) in (i..end).zip(packets) {
                for p in ps {
                    keep(&stream, &p);
                    blocks.push(Block { ms: frame_ms(k), track: 1, key: p.key, data: p.data });
                }
            }
        } else {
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
                    for p in job.timed(Stage::Encode, || venc.encode(&px, k))? {
                        keep(&stream, &p);
                        blocks.push(Block { ms: frame_ms(k), track: 1, key: p.key, data: p.data });
                    }
                }
                Ok(())
            };
            let (encoded, next) = job.beside(beside, batch_frames((end..next_end).collect()), encode).await?;
            encoded?;
            pixels = next;
        }
        if end == part.end
            && let Some(stream) = &stream
        {
            stream.finish();
        }
        if window.ends_group(end, total) {
            let t_end = if end >= total { span_end } else { job.settings.frame_time(comp, end) };
            job.timed_if(with_audio, Stage::Audio, || audio_until(t_end, &mut blocks, end >= total))?;
            job.timed(Stage::Write, || flush_blocks(&mut blocks, &mut file, &mut seg_len))?;
        }
        if !parallel {
            st.advance(end - i)?;
        }
        i = end;
    }
    if total == 0 {
        job.timed_if(with_audio, Stage::Audio, || audio_until(span_end, &mut blocks, true))?;
        job.timed(Stage::Write, || flush_blocks(&mut blocks, &mut file, &mut seg_len))?;
    }
    let bytes = finish_segment(job, file, size_pos, seg_len)?;
    Ok(Report { path, frames: 0, width: w, height: h, seconds: 0.0, bytes, audio: with_audio, log: None, overflow: vec![], timing: Default::default() })
}
