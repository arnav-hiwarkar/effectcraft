//! Closed GOPs can advance side by side. Only compressed packets wait for
//! their turn at the muxer, apart from a short probe and one render ahead.

#[cfg(test)]
mod quality;
mod rate;

use std::collections::{BTreeMap, VecDeque};
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use effectcraft_project::render_queue::{Channels, OutputFormat, OutputModule, RateControlMode, WebmVideoCodec};
use rayon::prelude::*;

use crate::pipeline::{Beside, Stage, catch_encode};
use crate::{Cx, ExportError, Result};
use rate::{Plan, Rate, Stats};

// Audio chunks and WebM cluster boundaries must not depend on the render pool.
const MUX_BATCH: u64 = 2;
const DELAY: usize = 4;
const PROBE: u64 = 3;
const QUEUE: usize = 64 << 20;

fn bitrate(om: &OutputModule) -> bool {
    match om.format {
        OutputFormat::WebM if om.webm_codec == WebmVideoCodec::Vp9 => om.webm_bitrate,
        OutputFormat::Hevc | OutputFormat::Av1 | OutputFormat::WebM => om.codec.rate_control == RateControlMode::Bitrate,
        _ => false,
    }
}

// Short jobs retain the continuous encoder even on a one-thread machine.
fn controlled(om: &OutputModule, keyint: u64, total: u64) -> bool {
    bitrate(om) && keyint > 0 && total.div_ceil(keyint) >= DELAY as u64
}

fn lane_bytes(om: &OutputModule, w: u32, h: u32) -> u64 {
    let (w, h) = (u64::from(w).next_multiple_of(64), u64::from(h).next_multiple_of(64));
    let planes = |border: u64, bytes: u64| (w + border).saturating_mul(h + border).saturating_mul(bytes);
    // Three RGBA probe frames and one rendering ahead. Include packet and
    // block scratch in addition to the large plane allocations.
    let rgba = planes(0, if bitrate(om) { 16 } else { 8 });
    let codec = match om.format {
        // Six u16 4:2:0 sets (input, padded, reference, rec, two crops)
        // and four half-pel luma planes with 80 samples on each edge.
        OutputFormat::Hevc => planes(0, 6 * 3 + 10).saturating_add(planes(160, 8)),
        OutputFormat::WebM if om.webm_codec == WebmVideoCodec::Vp9 => {
            // Five u8 4:2:0 sets, 16 phases, four horizontal passes and two sources.
            let one = planes(0, 8 + 6).saturating_add(planes(104, 22));
            one.saturating_mul(if om.channels == Channels::Rgba { 2 } else { 1 })
        }
        // Four u16 4:2:0 sets, three half-pel planes and filter luma.
        _ => planes(0, 4 * 3 + 8 + 10),
    };
    rgba.saturating_add(codec).saturating_add(1 << 20)
}

fn workers(om: &OutputModule, w: u32, h: u32, keyint: u64, total: u64, threads: usize, free: Option<u64>) -> usize {
    if keyint == 0 || total <= keyint || !matches!(om.format, OutputFormat::Hevc | OutputFormat::Av1 | OutputFormat::WebM) {
        return 1;
    }
    if bitrate(om) && !controlled(om, keyint, total) {
        return 1;
    }
    let limit = if bitrate(om) { DELAY } else { 16 };
    let fit = free.map_or(768 << 20, |b| b / 4) / lane_bytes(om, w, h);
    (threads.min(limit) as u64).min(fit).min(total.div_ceil(keyint)).max(1) as usize
}

pub(crate) trait Restart {
    fn restart(&mut self, q: u8) -> Result<()>;
}

struct Lane<E, P> {
    encoder: E,
    ready: VecDeque<(P, usize)>,
    probe: Vec<Arc<Vec<u8>>>,
    stats: Stats,
}

pub(crate) fn check_stop(job: &Cx<'_>) -> Result<()> {
    if job.options.stop.is_some_and(|s| s.load(Ordering::Relaxed)) { Err(ExportError::Cancelled) } else { Ok(()) }
}

impl<E: Restart, P> Lane<E, P> {
    fn encode(
        &mut self,
        job: &Cx<'_>,
        frame: Arc<Vec<u8>>,
        index: u64,
        probe: Option<(Plan, u64)>,
        encode: &impl Fn(&mut E, &[u8], u64) -> Result<(P, usize)>,
    ) -> Result<usize> {
        let code = |lane: &mut Self, px: &[u8], k| {
            check_stop(job)?;
            let (packet, size) = encode(&mut lane.encoder, px, k)?;
            lane.stats.bits += size as f64 * 8.;
            // Leave room for spare packet capacity as well as the payload.
            let charge = 2 * size + size_of::<(P, usize)>();
            lane.ready.push_back((packet, charge));
            Ok(charge)
        };
        let Some((plan, len)) = probe else { return code(self, &frame, index) };

        // Encode the first trial as its frames arrive. Keep the source only
        // until we know whether we can use its packets and reference.
        if self.probe.is_empty() {
            self.encoder.restart(plan.q)?;
            self.stats = Stats { q: plan.q, ..Stats::default() };
        }
        code(self, &frame, index)?;
        if self.probe.is_empty() {
            self.stats.key = self.stats.bits;
        }
        self.probe.push(frame);
        if self.probe.len() < len.min(PROBE) as usize {
            return Ok(0);
        }
        let frames = std::mem::take(&mut self.probe);
        let start = index - (frames.len() - 1) as u64;
        let mut trials = Vec::new();
        let mut final_pass = false;
        loop {
            self.stats.inter = (self.stats.bits - self.stats.key) / (frames.len() - 1).max(1) as f64;
            if final_pass {
                break;
            }
            trials.push(self.stats);
            let q = if let Some(q) = plan.refine(len, &trials) {
                q
            } else {
                let best = plan.best(len, &trials);
                if best == self.stats.q {
                    break;
                }
                final_pass = true;
                best
            };
            self.ready.clear();
            self.encoder.restart(q)?;
            self.stats = Stats { q, ..Stats::default() };
            for (j, px) in frames.iter().enumerate() {
                code(self, px, start + j as u64)?;
                if j == 0 {
                    self.stats.key = self.stats.bits;
                }
            }
        }
        Ok(self.ready.iter().map(|p| p.1).sum())
    }
}

struct Schedule {
    work: Vec<(Range<u64>, Option<(Plan, u64)>)>,
    missing: Vec<u64>,
    next: Vec<u64>,
}

pub(crate) struct Gops<E, P> {
    lanes: Vec<Lane<E, P>>,
    keyint: u64,
    total: u64,
    ahead: BTreeMap<u64, Arc<Vec<u8>>>,
    buffered: usize,
    rate: Option<Rate>,
}

impl<E: Restart + Send, P: Send> Gops<E, P> {
    pub fn new(job: &Cx, keyint: u32, w: u32, h: u32, total: u64, make: impl Fn() -> Result<E>) -> Result<Self> {
        check_stop(job)?;
        let keyint = u64::from(keyint);
        let threads = if job.deferred() { 1 } else { rayon::current_num_threads() };
        let can_split = threads > 1 && total > keyint && (!bitrate(job.output) || controlled(job.output, keyint, total));
        let free = if can_split { job.options.free_memory.and_then(|read| read()) } else { None };
        let n = workers(job.output, w, h, keyint, total, threads, free);
        let rate = if controlled(job.output, keyint, total) {
            let fps = job.settings.rate(job.comp().ok_or(ExportError::NoComp)?).as_f64();
            let vp9 = job.output.format == OutputFormat::WebM && job.output.webm_codec == WebmVideoCodec::Vp9;
            Some(Rate::new(job.output, if vp9 { fps.max(1.) } else { fps }, w, h))
        } else {
            None
        };
        let lanes = catch_encode(|| {
            (0..n).map(|_| Ok(Lane { encoder: make()?, ready: VecDeque::new(), probe: Vec::new(), stats: Stats::default() })).collect::<Result<_>>()
        })??;
        Ok(Self { lanes, keyint: keyint.max(1), total, ahead: BTreeMap::new(), buffered: 0, rate })
    }

    pub fn active(&self) -> bool {
        self.lanes.len() > 1 || self.rate.is_some()
    }

    /// Frames to take at a time: one after the other they render side by side, one per core.
    pub fn mux_batch(&self) -> u64 {
        if self.active() { MUX_BATCH } else { crate::batch_size() }
    }

    /// The places in the movie that advance side by side.
    pub fn places(&self) -> usize {
        self.lanes.len()
    }

    pub fn first(&self) -> &E {
        &self.lanes[0].encoder
    }

    // A later lane hasn't muxed any of this GOP yet, so its packet count
    // gives the next frame even if the queue limit suspended it.
    fn schedule(&self, k: u64, i: usize) -> Schedule {
        let count = self.lanes.len() as u64;
        let active = self.active();
        let chunk = if active { 1 } else { crate::batch_size() };
        let g = k / self.keyint;
        let mut work = Vec::new();
        let mut missing = Vec::new();
        let mut next = Vec::new();
        for (j, lane) in self.lanes[i..].iter().enumerate() {
            if j > 0 && self.buffered >= QUEUE {
                break;
            }
            let group = g + j as u64;
            let base = group.saturating_mul(self.keyint);
            if base >= self.total {
                break;
            }
            let start = if j == 0 { k + lane.probe.len() as u64 } else { base + lane.ready.len() as u64 };
            let end = if active { base.saturating_add(self.keyint).min(self.total) } else { self.total };
            if start == end {
                break;
            }
            let probe = self.rate.as_ref().filter(|_| start - base < PROBE).map(|r| (r.plan(group), end - base));
            let stop = start.saturating_add(chunk).min(end);
            missing.extend((start..stop).filter(|k| !self.ahead.contains_key(k)));
            // At the boundary the same lane will take the next independent GOP.
            let ahead = if stop == end { group.saturating_add(count).saturating_mul(self.keyint) } else { stop };
            if stop < self.total {
                next.extend((ahead..ahead.saturating_add(chunk).min(self.total)).filter(|k| !self.ahead.contains_key(k)));
            }
            work.push((start..stop, probe));
        }

        Schedule { work, missing, next }
    }

    async fn advance(
        &mut self,
        job: &Cx<'_>,
        k: u64,
        i: usize,
        render: &impl AsyncFn(Vec<u64>) -> Vec<Arc<Vec<u8>>>,
        encode: &(impl Fn(&mut E, &[u8], u64) -> Result<(P, usize)> + Sync),
    ) -> Result<()> {
        let Schedule { work, missing, next } = self.schedule(k, i);
        if !missing.is_empty() {
            let pixels = render(missing.clone()).await;
            self.ahead.extend(missing.into_iter().zip(pixels));
            check_stop(job)?;
        }
        let mut inputs = Vec::with_capacity(work.len());
        for (range, probe) in work {
            let start = range.start;
            let frames = range.map(|k| self.ahead.remove(&k).ok_or_else(|| ExportError::Encode("missing GOP input".into()))).collect::<Result<Vec<_>>>()?;
            inputs.push((start, frames, probe));
        }
        let lanes = &mut self.lanes[i..];
        let (charges, pixels) = job
            .beside(Beside::shared(), render(next.clone()), || {
                job.timed(Stage::Encode, || {
                    lanes
                        .par_iter_mut()
                        .zip(inputs)
                        .map(|(lane, (start, frames, probe))| {
                            let mut bytes = 0;
                            for (j, frame) in frames.into_iter().enumerate() {
                                bytes += lane.encode(job, frame, start + j as u64, probe, encode)?;
                            }
                            Ok(bytes)
                        })
                        .collect::<Result<Vec<usize>>>()
                })
            })
            .await?;
        self.buffered += charges?.into_iter().sum::<usize>();
        check_stop(job)?;
        self.ahead.extend(next.into_iter().zip(pixels));

        Ok(())
    }

    /// Mux in display order. In bitrate mode the lane count is at most
    /// DELAY, so every GOP has its budget before its first frame.
    pub async fn batch(
        &mut self,
        job: &Cx<'_>,
        range: Range<u64>,
        render: impl AsyncFn(Vec<u64>) -> Vec<Arc<Vec<u8>>>,
        encode: impl Fn(&mut E, &[u8], u64) -> Result<(P, usize)> + Sync,
    ) -> Result<Vec<P>> {
        let count = self.lanes.len() as u64;
        let mut out = Vec::new();
        // Give Auto the same contiguous sample whichever lanes will use it.
        if job.choice().is_none() && range.start == 0 {
            check_stop(job)?;
            let ks = 0..self.total.min(5);
            let pixels = render(ks.clone().collect()).await;
            self.ahead.extend(ks.zip(pixels));
        }
        for k in range {
            check_stop(job)?;
            let g = k / self.keyint;
            let i = (g % count) as usize;
            while self.lanes[i].ready.is_empty() || !self.lanes[i].probe.is_empty() {
                check_stop(job)?;
                self.advance(job, k, i, &render, &encode).await?;
            }
            let (packet, bytes) = self.lanes[i].ready.pop_front().ok_or_else(|| ExportError::Encode("missing GOP packet".into()))?;
            self.buffered -= bytes;
            out.push(packet);
            if (k + 1).is_multiple_of(self.keyint)
                && let Some(rate) = &mut self.rate
            {
                let future = g.saturating_add(DELAY as u64).saturating_mul(self.keyint);
                rate.finish(g, self.keyint, self.total.saturating_sub(future), self.lanes[i].stats);
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Restart for Vec<u64> {
        fn restart(&mut self, _: u8) -> Result<()> {
            unreachable!()
        }
    }

    #[test]
    fn only_independent_gops_that_fit_can_run_together() {
        let mut om = OutputModule::for_format(OutputFormat::Hevc);
        let count = |om: &OutputModule| workers(om, 1920, 1080, 60, 180, 4, None);
        om.codec.rate_control = RateControlMode::Quality;
        assert!(count(&om) > 1);
        assert_eq!(workers(&om, u32::MAX, u32::MAX, 1, u64::MAX, usize::MAX, None), 1);
        assert_eq!(workers(&om, 32, 32, u32::MAX.into(), 180, 4, None), 1);
        om.format = OutputFormat::H264;
        assert_eq!(count(&om), 1);
        om.format = OutputFormat::WebM;
        om.webm_codec = WebmVideoCodec::Vp9;
        om.webm_bitrate = true;
        assert_eq!(count(&om), 1);
        assert!(workers(&om, 1920, 1080, 60, 300, 4, None) > 1);
        let free = Some(4 << 30);
        let colour = workers(&om, 3840, 2160, 60, 300, 4, free);
        om.channels = Channels::Rgba;
        assert!(workers(&om, 3840, 2160, 60, 300, 4, free) < colour);
        om.webm_bitrate = false;
        om.codec.rate_control = RateControlMode::Bitrate;
        assert!(count(&om) > 1);
        om.webm_codec = WebmVideoCodec::Av1;
        assert_eq!(count(&om), 1);
        for format in [OutputFormat::Hevc, OutputFormat::Av1] {
            om.format = format;
            assert_eq!(count(&om), 1);
            assert!(workers(&om, 1920, 1080, 60, 300, 4, None) > 1);
        }
    }

    fn with_job(mode: RateControlMode, run: impl FnOnce(&Cx<'_>, &std::sync::atomic::AtomicBool)) {
        use effectcraft_project::{Comp, ItemKind, Project, render_queue::RenderSettings};
        use effectcraft_render::NoFootage;
        use effectcraft_time::{FrameRate, Tick};

        let mut project = Project::default();
        let comp = Comp::new(16, 16, FrameRate::FPS_25, Tick::from_seconds_f64(2.0));
        let id = project.add_item("Comp", effectcraft_color::Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let mut output = OutputModule::for_format(OutputFormat::Hevc);
        output.codec.rate_control = mode;
        output.bitrate_kbps = 50;
        let stop = std::sync::atomic::AtomicBool::new(false);
        let job = crate::Job {
            project: &project,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp: id,
            settings: &RenderSettings::default(),
            output: &output,
            path: "movie.mp4",
            sink: None,
            nested_switches: true,
            options: crate::JobOptions { stop: Some(&stop), ..Default::default() },
        };
        let cx = Cx::new(&job);
        run(&cx, &stop);
    }

    #[test]
    fn large_packets_pause_lookahead_and_worker_errors_reach_the_caller() {
        use effectcraft_render::passes::block_on;
        with_job(RateControlMode::Quality, |cx, _| {
            let pool = rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap();
            let mut gops = pool.install(|| Gops::new(cx, 4, 16, 16, 13, || Ok(Vec::new()))).unwrap();
            let encode = |seen: &mut Vec<u64>, _: &[u8], k| {
                if k == 12 {
                    return Err(crate::ExportError::Encode("last GOP failed".into()));
                }
                seen.push(k);
                Ok((k, 128 << 20)) // Charge a large packet without allocating it.
            };
            let render = async |ks: Vec<u64>| ks.iter().map(|_| Arc::default()).collect();
            assert_eq!(block_on(gops.batch(cx, 0..4, render, encode)).unwrap(), [0, 1, 2, 3]);
            assert_eq!(gops.lanes[1].encoder, [4], "stop after the first oversized packet");
            assert_eq!(block_on(gops.batch(cx, 4..8, render, encode)).unwrap(), [4, 5, 6, 7]);
            let err = block_on(gops.batch(cx, 8..9, render, encode));
            assert!(matches!(err, Err(crate::ExportError::Encode(e)) if e == "last GOP failed"));
        });
    }

    #[test]
    fn late_complexity_is_paid_back_in_the_same_gops_on_every_pool() {
        use effectcraft_render::passes::block_on;
        struct Mock(u8);
        impl Restart for Mock {
            fn restart(&mut self, q: u8) -> Result<()> {
                self.0 = q;
                Ok(())
            }
        }
        with_job(RateControlMode::Bitrate, |cx, stop| {
            // The first probe is on budget. The next two pictures cost
            // more, so a later GOP should get a coarser quantiser.
            let encode = |enc: &mut Mock, px: &[u8], k| {
                assert_eq!(px, [k as u8]);
                let scale = if k == 3 || k == 4 { 2. } else { 1. };
                let bytes = 250. * scale * ((10. - f64::from(enc.0)) / 6.).exp2();
                Ok(((k, enc.0), bytes.round() as usize))
            };
            let render = async |ks: Vec<u64>| ks.iter().map(|k| Arc::new(vec![*k as u8])).collect();
            let run = |n| {
                let pool = rayon::ThreadPoolBuilder::new().num_threads(n).build().unwrap();
                pool.install(|| {
                    let mut gops = Gops::new(cx, 5, 16, 16, 37, || Ok(Mock(0))).unwrap();
                    block_on(gops.batch(cx, 0..37, render, encode)).unwrap()
                })
            };
            let one = run(1);
            assert_eq!(one, run(2));
            assert_eq!(one, run(8));
            assert!(one.iter().take(20).all(|p| p.1 == one[0].1));
            assert!(one[20].1 > one[0].1);
            let mut gops = Gops::new(cx, 5, 16, 16, 37, || Ok(Mock(0))).unwrap();
            let result = block_on(gops.batch(cx, 0..1, render, |_, _, k| {
                stop.store(true, Ordering::Relaxed);
                Ok((k, 100))
            }));
            assert!(matches!(result, Err(ExportError::Cancelled)));
        });
    }
}
