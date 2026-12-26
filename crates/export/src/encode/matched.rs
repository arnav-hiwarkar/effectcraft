//! An independent group can stand for the whole movie only if every
//! display position repeats. No sampled extrapolation or continuous VBR.
use std::collections::VecDeque;
use std::time::Duration;

use craft_video::h264::decode::{Decoder, Picture};
use effectcraft_project::LayerSource;
use effectcraft_render::memory::MemoryHolder;

use super::{
    Arc, Brand, Broadcast, Channels, CodecConfig, Comp, Cx, H264, H264Preset, Input, Instant, MovieSetup, MovieTracks, Mp4Writer, OutputFormat, Packet, Pixels,
    Report, Result, SampleEntry, Stage, State, VideoEncoder, Write, WriteSample, Writer, WriterOptions, Yuv420, check_movie_stop, h264_config, mux_err,
};
use crate::cert::ExactBatch;
use crate::pipeline::Held;
use crate::reuse::Reservation;

const PACKET_LIMIT: usize = 16 << 20;
const MAX_FRAMES: u64 = 4096;

fn repeated(job: &Cx, total: u64, interval: u64) -> Option<ExactBatch> {
    if !(2..=64).contains(&interval) || total > MAX_FRAMES || total / interval < 8 || !total.is_multiple_of(interval) {
        return None;
    }
    let soundtrack = job.comp()?.layers.iter().any(|layer| matches!(layer.source, LayerSource::Footage { .. }));
    let classify = |indices: &[u64]| if soundtrack { ExactBatch::for_splice(job, indices) } else { ExactBatch::for_pass(job, None, indices) };
    let first = classify(&(0..interval).collect::<Vec<_>>())?;
    // Slots from different classifications cannot be compared. Include
    // the seed in each proof, even for a pulse in the final group.
    for start in (interval..total).step_by(interval as usize) {
        for offset in (0..interval).step_by(32) {
            check_movie_stop(job).ok()?;
            let seed = offset..(offset + 32).min(interval);
            let count = (seed.end - seed.start) as usize;
            let indices = seed.clone().chain(seed.map(|i| start + i)).collect::<Vec<_>>();
            let batch = classify(&indices)?;
            let (original, candidate) = batch.slots.split_at_checked(count)?;
            if original != candidate {
                return None;
            }
        }
    }
    Some(first)
}

struct Trial {
    preset: H264Preset,
    packets: Vec<Packet>,
    entry: SampleEntry,
    delay: Option<i64>,
    bytes: usize,
    elapsed: Duration,
}

impl Trial {
    fn encode(job: &Cx, setup: &MovieSetup, frames: &[Arc<Pixels>], preset: H264Preset) -> Option<Self> {
        let MovieTracks { w, h, rate, .. } = setup.tracks;
        let start = Instant::now();
        let mut cfg = h264_config(w, h, rate, job.output, setup.codes, setup.limits.h264, preset);
        cfg.scenecut = false;
        let mut encoder = H264::open(cfg, rate, setup.codes).ok()?;
        let mut packets = Vec::with_capacity(frames.len());
        let mut remaining = PACKET_LIMIT;
        let mut bytes = 0;
        for i in 0..=frames.len() {
            check_movie_stop(job).ok()?;
            let batch = match frames.get(i) {
                Some(frame) => encoder.encode(frame, i as u64),
                None => encoder.flush(),
            };
            for packet in batch.ok()? {
                if packet.data.is_empty() || packet.key != packets.is_empty() || packets.len() >= frames.len() {
                    return None;
                }
                remaining = remaining.checked_sub(packet.data.capacity())?;
                bytes += packet.data.len();
                packets.push(packet);
            }
        }
        if packets.len() != frames.len() {
            return None;
        }
        let entry = encoder.sample_entry();
        let delay = encoder.media_start();
        drop(encoder);
        // Even when Speed is rejected without decoding, repeating the
        // baseline must give each display position exactly one sample.
        let mut seen = vec![false; packets.len()];
        for (i, packet) in packets.iter().enumerate() {
            let pts = i as i64 * rate.den + i64::from(packet.cto) - delay.unwrap_or(0);
            let slot = usize::try_from(pts / rate.den).ok()?;
            if pts % rate.den != 0 || std::mem::replace(seen.get_mut(slot)?, true) || packet.key != (slot == 0) {
                return None;
            }
        }
        Some(Self { preset, packets, entry, delay, bytes, elapsed: start.elapsed() })
    }
}

// Compare the active display area, never stride padding or a pooled score.
fn plane_equal(a: (&[u8], usize), b: (&[u8], usize), w: usize, h: usize) -> bool {
    if a.1 < w || b.1 < w || w == 0 || h == 0 {
        return false;
    }
    let rows = |(data, stride): (&[u8], usize)| data.len() >= (h - 1).saturating_mul(stride).saturating_add(w);
    rows(a) && rows(b) && a.0.chunks(a.1).zip(b.0.chunks(b.1)).take(h).all(|(x, y)| x.get(..w) == y.get(..w))
}

struct Readback<'a> {
    trial: &'a Trial,
    decoder: Decoder,
    pending: VecDeque<Picture>,
    sent: usize,
}

impl<'a> Readback<'a> {
    fn new(trial: &'a Trial, tracks: &MovieTracks) -> Option<Self> {
        let mut decoder = Decoder::with_threads(1);
        let pixels = u64::from(tracks.w) * u64::from(tracks.h);
        decoder.set_memory_budget(if pixels <= 512 * 512 { 16 << 20 } else if pixels <= 1920 * 1080 { 64 << 20 } else { 128 << 20 });
        decoder.set_max_picture_luma_samples(u64::from(tracks.w.div_ceil(16)) * u64::from(tracks.h.div_ceil(16)) * 256);
        let CodecConfig::Avc(config) = &trial.entry.codec else { return None };
        decoder.configure_avcc(&config.to_bytes()).ok()?;
        Some(Self { trial, decoder, pending: VecDeque::new(), sent: 0 })
    }

    // Decode a second copy without resetting. This exercises the IDR
    // boundary, including the delayed last picture of the first copy.
    fn next(&mut self, step: i64) -> Option<Picture> {
        let k = self.trial.packets.len();
        while self.pending.is_empty() {
            let i = self.sent;
            self.sent += 1;
            if i == 2 * k {
                self.pending.extend(self.decoder.flush());
            } else if i < 2 * k {
                let packet = self.trial.packets.get(i % k)?;
                let pts = i as i64 * step + i64::from(packet.cto) - self.trial.delay.unwrap_or(0);
                self.pending.extend(self.decoder.decode(&packet.data, pts).ok()?);
            } else {
                return None;
            }
        }
        self.pending.pop_front()
    }

    fn complete(mut self) -> bool {
        let end = self.trial.packets.len() * 2;
        self.pending.is_empty()
            && (self.sent == end + 1 || (self.sent == end && self.decoder.flush().is_empty()))
            && self.decoder.take_error().is_none()
    }
}

fn identical(job: &Cx, setup: &MovieSetup, balanced: &Trial, speed: &Trial) -> Option<bool> {
    let MovieTracks { w, h, rate, .. } = setup.tracks;
    let mut a = Readback::new(balanced, &setup.tracks)?;
    let mut b = Readback::new(speed, &setup.tracks)?;
    let codes = setup.codes;
    let k = i64::from(setup.keyint);
    let valid = |p: &Picture, i: i64| {
        !p.draft
            && p.pts == i * rate.den
            && p.key == (i % k == 0)
            && (p.width, p.height) == (w, h)
            && (p.chroma_width, p.chroma_height) == (w / 2, h / 2)
            && !p.color.full_range
            && (p.color.primaries, p.color.transfer, p.color.matrix) == (codes.primaries, codes.transfer, codes.matrix)
    };
    let (w, h) = (w as usize, h as usize);
    for i in 0..2 * k {
        check_movie_stop(job).ok()?;
        let x = a.next(rate.den)?;
        let y = b.next(rate.den)?;
        if !valid(&x, i) || !valid(&y, i) {
            return None;
        }
        if !plane_equal((&x.y, x.y_stride), (&y.y, y.y_stride), w, h)
            || !plane_equal((&x.u, x.uv_stride), (&y.u, y.uv_stride), w / 2, h / 2)
            || !plane_equal((&x.v, x.uv_stride), (&y.v, y.uv_stride), w / 2, h / 2)
        {
            return Some(false);
        }
    }
    Some(a.complete() && b.complete())
}

fn worth_it(base: (usize, Duration), fast: (usize, Duration)) -> bool {
    let (bytes, time) = base;
    let (candidate, elapsed) = fast;
    !elapsed.is_zero() && elapsed <= time && candidate <= bytes && (candidate * 10 <= bytes * 9 || elapsed.as_nanos() * 13 <= time.as_nanos() * 10)
}

// Bound the extra search against a serial estimate, never a claimed
// wall saving. Concurrent group encoding can make the real saving smaller.
fn search_fits(baseline: Duration, extra: Duration, skipped: u64) -> bool {
    extra.as_nanos() * 20 <= baseline.as_nanos() * 3 * u128::from(skipped)
}

fn compare(job: &Cx, setup: &MovieSetup, base: &Trial, fast: &Trial, proof: Duration, skipped: u64) -> (bool, &'static str) {
    if !worth_it((base.bytes, base.elapsed), (fast.bytes, fast.elapsed)) {
        return (false, "Speed missed the time or payload threshold");
    }
    let extra = proof + fast.elapsed;
    let over_budget = (false, "search exceeded 15% of estimated skipped serial encode time");
    if !search_fits(base.elapsed, extra, skipped) {
        return over_budget;
    }
    let start = Instant::now();
    match job.timed(Stage::Encode, || identical(job, setup, base, fast)) {
        Some(true) if !search_fits(base.elapsed, extra + start.elapsed(), skipped) => over_budget,
        Some(true) => (true, "identical decoded YUV including the IDR seam"),
        Some(false) => (false, "decoded pictures differ"),
        None => (false, "could not verify the decoded match"),
    }
}

pub(super) struct Winner {
    trial: Trial,
    _charge: Arc<dyn MemoryHolder>,
}

fn reserve(job: &Cx, tracks: &MovieTracks, distinct: usize) -> Option<Arc<dyn MemoryHolder>> {
    let pixels = (tracks.w as usize).checked_mul(tracks.h as usize)?;
    if pixels > 3840 * 2160 {
        return None;
    }
    // Trials run sequentially and release all source planes before
    // comparing decoders. The movie grant already covers one encoder.
    let inputs = pixels.checked_mul(4)?.checked_mul(distinct)?;
    let decode = if pixels <= 512 * 512 { 32 << 20 } else if pixels <= 1920 * 1080 { 128 << 20 } else { 256 << 20 };
    let bytes = inputs.max(decode + pixels * 8).checked_add(2 * PACKET_LIMIT + (1 << 20))?;
    if bytes > 384 << 20 || job.free_memory().is_some_and(|free| bytes as u64 > free / 4) {
        return None;
    }
    Reservation::admit(bytes, job.options.cache_budget)
}

async fn pictures(job: &Cx<'_>, comp: &Comp, setup: &MovieSetup<'_>, proof: ExactBatch) -> Option<Vec<Arc<Pixels>>> {
    let MovieTracks { w, h, .. } = setup.tracks;
    let input = Input::Yuv420(Yuv420::default());
    let mut unique = Vec::with_capacity(proof.draw.len());
    for indices in proof.draw.chunks(setup.window.frames.max(1) as usize) {
        check_movie_stop(job).ok()?;
        let batch = job.movie_frames(comp, indices.to_vec(), &Held::new(), (Channels::Rgb, w, h), input).await;
        if batch.len() != indices.len() || !job.sound() {
            return None;
        }
        unique.extend(batch);
    }
    proof.slots.into_iter().map(|slot| unique.get(slot).cloned()).collect()
}

pub(super) async fn select(job: &Cx<'_>, comp: &Comp, setup: &MovieSetup<'_>) -> Option<Winner> {
    let MovieTracks { total, rate, .. } = setup.tracks;
    if !setup.even
        || job.output.format != OutputFormat::H264
        || job.output.h264_preset != H264Preset::Auto
        || job.output.resize.enabled
        || (setup.tracks.w, setup.tracks.h) != (comp.width, comp.height)
        || job.frame_times.is_some()
        || job.frontier_pictures.is_some()
        || job.deferred()
        || !(1..=i64::from(u32::MAX)).contains(&rate.num)
        || !(1..=i64::from(i32::MAX)).contains(&rate.den)
    {
        return None;
    }
    let start = Instant::now();
    let k = u64::from(setup.keyint);
    let proof = job.timed(Stage::Render, || repeated(job, total, k))?;
    let proof_time = start.elapsed();
    let class = if comp.layers.iter().any(|layer| matches!(layer.source, LayerSource::Text)) {
        "title loop"
    } else if proof.draw.len() > 1 {
        "moving graphics loop"
    } else {
        "held graphics"
    };
    let charge = reserve(job, &setup.tracks, proof.draw.len())?;
    let frames = pictures(job, comp, setup, proof).await?;
    let balanced = job.timed(Stage::Encode, || Trial::encode(job, setup, &frames, H264Preset::Balanced))?;
    let speed = job.timed(Stage::Encode, || Trial::encode(job, setup, &frames, H264Preset::Speed));
    drop(frames);
    check_movie_stop(job).ok()?;
    let groups = total / k;
    let workers = crate::preset::slices(setup.tracks.h).min(setup.limits.h264.unwrap_or(usize::MAX)).max(1);
    let detail = format!(
        "{class}, {groups} groups of {k}, slice worker limit {workers}, Balanced {} bytes/{:.2} ms",
        balanced.bytes,
        balanced.elapsed.as_secs_f64() * 1000.0,
    );
    let (trial, result) = if let Some(speed) = speed {
        let (promote, reason) = compare(job, setup, &balanced, &speed, proof_time, groups - 1);
        let result = format!("Speed {} bytes/{:.2} ms, {reason}", speed.bytes, speed.elapsed.as_secs_f64() * 1000.0);
        (if promote { speed } else { balanced }, result)
    } else {
        (balanced, "Speed trial unavailable or over limit".to_owned())
    };
    check_movie_stop(job).ok()?;
    let detail = format!("{detail}, {result}, selection including render {:.2} ms", start.elapsed().as_secs_f64() * 1000.0);
    job.h264_auto.set(crate::preset::Decision { preset: trial.preset, detail }).ok()?;
    job.plan_replay(total - k);
    Some(Winner { trial, _charge: charge })
}

impl Winner {
    pub(super) fn write(self, job: &Cx, comp: &Comp, st: &mut State<'_>, setup: MovieSetup<'_>) -> Result<Report> {
        let MovieSetup { tracks, window, span_end, mut cursor, samples, .. } = setup;
        let MovieTracks { rate, movie_ts, total, w, h, .. } = tracks;
        let with_audio = tracks.audio.is_some();
        let Trial { packets, entry, delay, .. } = self.trial;
        check_movie_stop(job)?;
        let path = job.place_stream(w, h, total, rate.as_f64(), with_audio);
        let first = job.timed(Stage::Write, || job.create(&path))?;
        let mut file = Broadcast { first, copies: Vec::new() };
        let mut opts = WriterOptions::new(Brand::Mp4);
        opts.movie_timescale = movie_ts;
        let t = Instant::now();
        let mux = Mp4Writer::new(&mut file, opts).map_err(mux_err);
        job.add_time(Stage::Write, t);
        let mut mux: Writer = mux?;
        let (video, mut audio) = tracks.add(job, comp, entry, delay, &mut mux)?;
        let mut at = 0;
        while let Some(end) = window.next_end(at, total) {
            audio.drain(job, &mut mux)?;
            job.timed(Stage::Write, || -> Result<()> {
                for index in at..end {
                    check_movie_stop(job)?;
                    let packet = packets.get(index as usize % packets.len()).ok_or_else(|| super::enc("missing H.264 loop sample"))?;
                    let sample = WriteSample { data: &packet.data, duration: rate.den as u32, composition_offset: packet.cto, is_sync: packet.key };
                    mux.write_sample(video, sample).map_err(mux_err)?;
                    if index >= packets.len() as u64 {
                        job.wrote_replay(1);
                    }
                }
                Ok(())
            })?;
            let until = if end == total { span_end } else { job.settings.frame_time(comp, end) };
            audio.until(job, &mut mux, until, &mut cursor)?;
            st.advance(end - at)?;
            at = end;
        }
        check_movie_stop(job)?;
        audio.finish(job, &mut mux, samples)?;
        job.timed(Stage::Write, || mux.finish().map_err(mux_err).and_then(|out| out.flush().map_err(mux_err)))?;
        let bytes = job.timed(Stage::Write, || file.first.finish())?;
        Ok(Report { path, frames: 0, width: w, height: h, seconds: 0.0, bytes, audio: with_audio, log: None, overflow: vec![], timing: Default::default() })
    }
}

#[cfg(test)]
mod tests;
