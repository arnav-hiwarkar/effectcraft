//! Closed HEVC GOPs can advance side by side: the encoder codes a picture on one core at a time,
//! unlike those of the other codecs. Only compressed packets wait for
//! their turn at the muxer, apart from a short probe and one render ahead.

#[cfg(test)]
mod quality;
mod rate;

use std::collections::{BTreeMap, VecDeque};
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use effectcraft_project::render_queue::{OutputFormat, OutputModule, RateControlMode};
use rayon::prelude::*;

use crate::pipeline::{Beside, Stage, catch_encode};
use crate::{Cx, ExportError, Result};
use rate::{Budget, Plan, Rate, Stats};

// Audio chunks and WebM cluster boundaries must not depend on the render pool.
const MUX_BATCH: u64 = 2;
const DELAY: usize = 4;
const PROBE: u64 = 3;
const QUEUE: usize = 64 << 20;

fn bitrate(om: &OutputModule) -> bool {
    om.codec.rate_control == RateControlMode::Bitrate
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
    // Six u16 4:2:0 sets (input, padded, reference, rec, two crops)
    // and four half-pel luma planes with 80 samples on each edge.
    let codec = planes(0, 6 * 3 + 10).saturating_add(planes(160, 8));
    rgba.saturating_add(codec).saturating_add(1 << 20)
}

fn workers(om: &OutputModule, w: u32, h: u32, keyint: u64, total: u64, threads: usize, free: Option<u64>) -> usize {
    if keyint == 0 || total <= keyint || om.format != OutputFormat::Hevc {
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
    /// Start a group afresh, at quantiser `q`.
    fn restart(&mut self, q: u8) -> Result<()>;
    /// Go on at quantiser `q`.
    fn requantise(&mut self, q: u8) -> Result<()>;
}

struct Lane<E, P> {
    encoder: E,
    ready: VecDeque<(P, usize)>,
    probe: Vec<Arc<Vec<u8>>>,
    stats: Stats,
    /// What the group may take, once its probe is over.
    budget: Option<Budget>,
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
        let Some((plan, len)) = probe else {
            let before = self.stats.bits;
            let charge = code(self, &frame, index)?;
            if let Some(q) = self.budget.as_mut().and_then(|b| b.spend(self.stats.bits - before, self.stats.q)) {
                self.encoder.requantise(q)?;
                self.stats.q = q;
            }
            return Ok(charge);
        };

        // Encode the first trial as its frames arrive. Keep the source only
        // until we know whether we can use its packets and reference.
        if self.probe.is_empty() {
            self.budget = None;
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
        self.budget = Some(Budget::new(plan, len, frames.len() as u64, self.stats));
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
        let free = if can_split { job.free_memory() } else { None };
        let n = workers(job.output, w, h, keyint, total, threads, free);
        let rate = if controlled(job.output, keyint, total) {
            let fps = job.settings.rate(job.comp().ok_or(ExportError::NoComp)?).as_f64();
            Some(Rate::new(job.output, fps, w, h))
        } else {
            None
        };
        let lanes = catch_encode(|| {
            (0..n)
                .map(|_| Ok(Lane { encoder: make()?, ready: VecDeque::new(), probe: Vec::new(), stats: Stats::default(), budget: None }))
                .collect::<Result<_>>()
        })??;
        Ok(Self { lanes, keyint: keyint.max(1), total, ahead: BTreeMap::new(), buffered: 0, rate })
    }

    pub fn active(&self) -> bool {
        self.lanes.len() > 1 || self.rate.is_some()
    }

    /// Frames to take at a time. As for other movies, unless the rate is controlled here: then the
    /// same number on every machine, so that the file is too.
    pub fn mux_batch(&self) -> u64 {
        if self.rate.is_some() { MUX_BATCH } else { crate::batch_size() }
    }

    /// The places in the movie that advance side by side.
    pub fn places(&self) -> usize {
        self.lanes.len()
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
        // Auto chooses by the frames it would have for any other movie: the first batch.
        if job.choice().is_none() && range.start == 0 {
            check_stop(job)?;
            let ks = 0..self.total.min(crate::batch_size());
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
            Err(ExportError::Encode("no rate control here".into()))
        }
        fn requantise(&mut self, q: u8) -> Result<()> {
            self.restart(q)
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
        om.format = OutputFormat::Hevc;
        let free = Some(4 << 30);
        assert!(workers(&om, 3840, 2160, 60, 300, 4, free) < workers(&om, 1920, 1080, 60, 300, 4, free));
        // Rate control needs a few groups to settle in.
        om.codec.rate_control = RateControlMode::Bitrate;
        assert_eq!(count(&om), 1);
        assert!(workers(&om, 1920, 1080, 60, 300, 4, None) > 1);
    }

    fn bitrate_module() -> OutputModule {
        let mut om = OutputModule::for_format(OutputFormat::Hevc);
        om.codec.rate_control = RateControlMode::Bitrate;
        om.bitrate_kbps = 50;
        om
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

    /// A group is planned by its first pictures. When the others are far busier it has to get coarser
    /// on the way: no later group may be there to make up for it.
    #[test]
    fn a_group_that_gets_busy_keeps_to_its_budget() {
        let (plan, per_frame) = (Rate::new(&bitrate_module(), 25., 16, 16).plan(0), 50_000. / 25.);
        for len in [12, 60] {
            for busy in [1., 8., 20.] {
                let cost = |q: u8| per_frame * 0.8 * ((f64::from(plan.q) - f64::from(q)) / 6.).exp2();
                let stats = Stats { q: plan.q, bits: per_frame * 4., key: per_frame * 2.4, inter: per_frame * 0.8 };
                let (mut budget, mut q, mut bits) = (Budget::new(plan, len, PROBE, stats), plan.q, stats.bits);
                for _ in PROBE..len {
                    let used = busy * cost(q);
                    bits += used;
                    q = budget.spend(used, q).unwrap_or(q);
                }
                let share = bits / (per_frame * len as f64);
                // (what the first busy picture took is spread over what is left)
                let most = 1.3 + 1.5 * busy / len as f64;
                assert!((0.7..most).contains(&share), "{len} pictures, {busy} times busier: {share} of the budget");
            }
        }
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
            fn requantise(&mut self, q: u8) -> Result<()> {
                self.restart(q)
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
            // (six steps halve the bits; a little more pays back the picture that was too large)
            assert!(one[..20].iter().all(|p| p.1.abs_diff(one[0].1) < 12), "pictures twice as costly get less than four times coarser");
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
