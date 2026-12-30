//! Closed GOPs have no cross-keyframe references. Encode one frame of each at a
//! time, retaining compressed packets instead of whole GOPs of rendered frames.
//! Frames are then asked for a GOP apart, so a comp that draws movie footage keeps
//! one stream: a movie's one decoder would restart at a keyframe on each jump.

mod budget;
#[cfg(not(target_arch = "wasm32"))]
mod dispatch;
#[cfg(not(target_arch = "wasm32"))]
mod shards;

use std::collections::VecDeque;
use std::ops::Range;

use effectcraft_project::render_queue::{Channels, OutputFormat, OutputModule, RateControlMode, WebmVideoCodec};
use rayon::prelude::*;

use crate::pipeline::{Stage, catch_encode};
use crate::{Cx, Result};

fn workers(om: &OutputModule, w: u32, h: u32, keyint: u64, total: u64, threads: usize) -> usize {
    // Bitrate controllers carry debt across keyframes, even for a closed GOP.
    // (an encoder for each group has none to carry: [`Cx::even_groups`])
    let quality = match om.format {
        OutputFormat::WebM => match om.webm_codec {
            WebmVideoCodec::Vp9 => !om.webm_bitrate,
            WebmVideoCodec::Av1 => om.codec.rate_control == RateControlMode::Quality,
        },
        OutputFormat::Hevc | OutputFormat::Av1 => om.codec.rate_control == RateControlMode::Quality,
        _ => false,
    };
    if quality { lanes(om, w, h, keyint, total, threads) } else { 1 }
}

/// How many of a stream's independent groups to encode at once.
fn lanes(om: &OutputModule, w: u32, h: u32, keyint: u64, total: u64, threads: usize) -> usize {
    if keyint == 0 || total <= keyint {
        return 1;
    }
    lane_limit(om, w, h, total.div_ceil(keyint), threads)
}

fn lane_limit(om: &OutputModule, w: u32, h: u32, groups: u64, threads: usize) -> usize {
    // Estimate the encoder working sets (RGBA, planes, references and motion
    // search scratch). Allow for padding on thin frames and the second VP9
    // encoder for alpha. `threads` comes already held to the CPU frame cap.
    let alpha = om.format == OutputFormat::WebM && om.webm_codec == WebmVideoCodec::Vp9 && om.channels == Channels::Rgba;
    let pixels = u64::from(w.max(128)) * u64::from(h.max(128));
    let fit = (320 << 20) / if alpha { 80 } else { 40 } / pixels;
    (threads as u64).min(16).min(fit).min(groups).max(1) as usize
}

pub(crate) struct Gops<E, P> {
    encoders: Vec<E>,
    /// Packets each encoder has made ahead of the muxer, by encoder.
    ready: Vec<VecDeque<(P, usize)>>,
    keyint: u64,
    /// The stream's first group, in the output.
    start: u64,
    total: u64,
    buffered: budget::Queued,
    /// Whether the encoders take whole closed GOPs ([`Gops::batch`]).
    closed: bool,
    #[cfg(not(target_arch = "wasm32"))]
    shards: Option<shards::Shards<P>>,
}

/// The first error ends the stream. Discard future packets and their charges even if the
/// caller holds on to the scheduler after an error or drops a suspended batch.
struct Batch<'a, T> {
    ready: &'a mut [VecDeque<T>],
    buffered: &'a mut budget::Queued,
    complete: bool,
}

impl<P> Drop for Batch<'_, P> {
    fn drop(&mut self) {
        if !self.complete {
            for lane in self.ready.iter_mut() {
                lane.clear();
            }
            self.buffered.clear();
        }
    }
}

/// Only the first encoder is required for the stream description. Freeze
/// the lane count before replay planning can settle the renderer choice.
pub(crate) struct Opening<E> {
    encoders: Vec<E>,
    lanes: usize,
    frames: Range<u64>,
    keyint: u64,
    #[cfg(not(target_arch = "wasm32"))]
    size: (u32, u32),
    #[cfg(not(target_arch = "wasm32"))]
    cuts: Option<crate::cuts::Cuts>,
}

impl<E: Send> Opening<E> {
    pub fn new(job: &Cx, keyint: u32, w: u32, h: u32, frames: Range<u64>, make: impl FnOnce() -> Result<E>) -> Result<Self> {
        Self::movie(job, keyint, (w, h), frames, false, |_| make())
    }

    /// Only the MP4 caller can certify that it will create a fresh AVC
    /// controller per interval. Signal parallelism before opening the first
    /// encoder so the private slice pools don't multiply across lanes.
    pub fn movie(job: &Cx, keyint: u32, (w, h): (u32, u32), frames: Range<u64>, independent_avc: bool, make: impl FnOnce(bool) -> Result<E>) -> Result<Self> {
        let keyint = u64::from(keyint);
        // Each lane holds a frame while it encodes, so the CPU frames-in-flight cap (#1615)
        // bounds the lanes too.
        let threads = rayon::current_num_threads().min(job.cpu_cap().unwrap_or(usize::MAX));
        let n = if job.deferred() || job.draws_movies() || keyint == 0 || !frames.start.is_multiple_of(keyint) {
            1
        } else if independent_avc && let Some(cuts) = &job.cut_groups {
            lane_limit(job.output, w, h, cuts.groups() as u64, threads)
        } else {
            let count = if independent_avc || (job.even_groups && job.output.format == OutputFormat::Av1) { lanes } else { workers };
            count(job.output, w, h, keyint, frames.end.saturating_sub(frames.start), threads)
        };
        let mut encoders = Vec::with_capacity(n);
        encoders.push(make(n > 1)?);
        Ok(Self {
            encoders,
            lanes: n,
            frames,
            keyint,
            #[cfg(not(target_arch = "wasm32"))]
            size: (w, h),
            #[cfg(not(target_arch = "wasm32"))]
            cuts: job.cut_groups.clone(),
        })
    }

    /// Already open, caller-scheduled encoders (MOV or a single stream).
    pub fn serial(encoders: Vec<E>) -> Self {
        Self {
            lanes: encoders.len(),
            encoders,
            frames: 0..0,
            keyint: 0,
            #[cfg(not(target_arch = "wasm32"))]
            size: (0, 0),
            #[cfg(not(target_arch = "wasm32"))]
            cuts: None,
        }
    }

    pub fn first(&self) -> Result<&E> {
        self.encoders.first().ok_or_else(|| crate::ExportError::Encode("missing initial movie encoder".into()))
    }

    /// Consume the description before any lane has received a picture.
    pub fn into_first(self) -> Option<E> {
        self.encoders.into_iter().next()
    }

    pub fn lanes(&self) -> usize {
        self.lanes
    }

    pub fn parallel(&self) -> bool {
        self.keyint != 0 && self.lanes > 1
    }

    /// A replay prefix needs only the track description. Any later miss
    /// gets a new scheduler for the actual fresh range.
    pub fn finish<P: Send>(self, fresh: bool, mut make: impl FnMut() -> Result<E>) -> Result<Gops<E, P>> {
        if !fresh || !self.parallel() {
            log::debug!(target: "effectcraft_export", "gop_open lanes={} shards=false fresh={fresh}", self.encoders.len());
            return Ok(Gops::serial(self.encoders));
        }
        #[cfg(not(target_arch = "wasm32"))]
        let ((w, h), cuts) = (self.size, self.cuts);
        let Self { mut encoders, lanes: n, keyint, frames, .. } = self;
        while encoders.len() < n {
            encoders.push(make()?);
        }
        let groups = Gops {
            ready: encoders.iter().map(|_| VecDeque::new()).collect(),
            encoders,
            keyint,
            start: frames.start / keyint,
            total: frames.end,
            buffered: budget::Queued::new(true),
            closed: true,
            #[cfg(not(target_arch = "wasm32"))]
            // Only the lease scheduler can dispatch unequal shot lengths.
            shards: (cuts.is_some() || std::env::var("EFFECTCRAFT_GOP_SHARDS").is_ok_and(|v| v == "1"))
                .then(|| shards::Shards::new(frames, keyint, n, w, h, cuts)),
        };
        #[cfg(not(target_arch = "wasm32"))]
        log::debug!(target: "effectcraft_export", "gop_open lanes={n} shards={} fresh={fresh}", groups.shards.is_some());
        Ok(groups)
    }
}

impl<E: Send, P: Send> Gops<E, P> {
    /// For a stream of the output `frames`, which start with a key frame.
    pub fn new(job: &Cx, keyint: u32, w: u32, h: u32, frames: Range<u64>, make: impl Fn() -> Result<E>) -> Result<Self> {
        Opening::new(job, keyint, w, h, frames, &make)?.finish(true, make)
    }

    /// Encoders that frames reach by a caller's own scheme (not [`Gops::batch`]).
    pub fn serial(encoders: Vec<E>) -> Self {
        Self {
            ready: encoders.iter().map(|_| VecDeque::new()).collect(),
            encoders,
            keyint: 1,
            start: 0,
            total: 0,
            buffered: budget::Queued::default(),
            closed: false,
            #[cfg(not(target_arch = "wasm32"))]
            shards: None,
        }
    }

    pub fn parallel(&self) -> bool {
        self.closed
    }

    pub fn first(&mut self) -> &mut E {
        &mut self.encoders[0]
    }

    pub fn encoders(&mut self) -> &mut [E] {
        &mut self.encoders
    }

    /// Return the original mux batch, even when it cuts across GOPs. All calls
    /// consume consecutive ranges from the stream's first frame. An encoder is reused only
    /// after a full GOP, so its next frame is naturally a keyframe.
    ///
    /// `progress` is told how many more frames are encoded, those kept for later calls
    /// included: after each pass, and once more (with none) before the batch is returned,
    /// so a batch served from the queues can still be stopped. Its error ends the batch.
    /// The renderer receives the exact indices assigned to these encoders, which can be a
    /// keyframe interval apart. Its result must be in that same order.
    pub async fn batch<F: Send, R: Future<Output = Vec<F>>>(
        &mut self,
        job: &Cx<'_>,
        range: Range<u64>,
        render: impl Fn(Vec<u64>) -> R,
        encode: impl Fn(&mut E, &F, u64) -> Result<(P, usize)> + Sync,
        mut progress: impl FnMut(u64) -> Result<()>,
    ) -> Result<Vec<P>> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(shards) = &mut self.shards {
            return shards.batch(&mut self.encoders, job, range, render, encode, progress).await;
        }
        let count = if self.closed { self.encoders.len() as u64 } else { 1 };
        let lane = |k: u64| ((k / self.keyint).saturating_sub(self.start) % count) as usize;
        // Auto measures CPU and GPU on the first contiguous batch. Keep its
        // sample frames and assign each to the encoder that will continue it.
        if !self.parallel() || job.choice().is_none() {
            let frames = render(range.clone().collect()).await;
            let encoded = range.end.saturating_sub(range.start);
            let out: Result<Vec<P>> = job.timed(Stage::Encode, || {
                catch_encode(|| frames.iter().zip(range).map(|(px, k)| encode(&mut self.encoders[lane(k)], px, k).map(|p| p.0)).collect())
            })?;
            let out = out?;
            progress(encoded)?;
            return Ok(out);
        }
        let mut batch = Batch { ready: &mut self.ready, buffered: &mut self.buffered, complete: false };
        let mut out = Vec::new();
        for k in range {
            let i = lane(k);
            if let Some((packet, bytes)) = batch.ready[i].pop_front() {
                batch.buffered.consume(bytes);
                out.push(packet);
                continue;
            }
            let (encoders, ready) = (&mut self.encoders[i..], &mut batch.ready[i..]);
            let mut indices = vec![k];
            if !batch.buffered.full() {
                // Auto's CPU cap can settle, and a lost GPU bring one in, after the
                // lanes were made: it bounds the frames rendered and encoded at once.
                let ahead = job.cpu_cap().map_or(usize::MAX, |cap| cap.saturating_sub(1));
                let mut start = k - k % self.keyint;
                for lane in ready.iter().skip(1).take(ahead) {
                    start = start.saturating_add(self.keyint);
                    let next = start.saturating_add(lane.len() as u64);
                    if next >= self.total {
                        break;
                    }
                    indices.push(next);
                }
            }
            // Reserve only when there is work ahead. A competing export can make progress
            // (including a nested Rayon export) without waiting for our queues to drain.
            let growth = if indices.len() > 1 { batch.buffered.reserve() } else { None };
            if growth.is_none() {
                indices.truncate(1);
            }
            let encoded = indices.len() as u64;
            let frames = render(indices.clone()).await;
            let packets = job.timed(Stage::Encode, || {
                catch_encode(|| encoders.par_iter_mut().zip(frames).zip(indices).map(|((encoder, px), index)| encode(encoder, &px, index)).collect::<Vec<_>>())
            })?;
            for (j, result) in packets.into_iter().enumerate() {
                let (packet, size) = result?;
                if j == 0 {
                    out.push(packet);
                } else {
                    let bytes = size.saturating_add(size_of::<(P, usize)>());
                    ready[j].push_back((packet, bytes));
                    batch.buffered.add(bytes);
                }
            }
            drop(growth);
            progress(encoded)?;
        }
        progress(0)?;
        batch.complete = true;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_render::passes::block_on;

    #[test]
    fn only_independent_gops_that_fit_can_run_together() {
        let mut om = OutputModule::for_format(OutputFormat::Hevc);
        let count = |om: &OutputModule| workers(om, 1920, 1080, 60, 180, 4);
        om.codec.rate_control = RateControlMode::Quality;
        assert!(count(&om) > 1);
        assert_eq!(workers(&om, u32::MAX, u32::MAX, 1, u64::MAX, usize::MAX), 1);
        assert_eq!(workers(&om, 32, 32, u32::MAX.into(), 180, 4), 1);
        om.format = OutputFormat::H264;
        assert_eq!(count(&om), 1);
        om.format = OutputFormat::WebM;
        om.webm_codec = WebmVideoCodec::Vp9;
        om.webm_bitrate = true;
        assert_eq!(count(&om), 1);
        om.webm_bitrate = false;
        om.codec.rate_control = RateControlMode::Bitrate;
        assert!(count(&om) > 1);
        om.webm_codec = WebmVideoCodec::Av1;
        assert_eq!(count(&om), 1);
        for format in [OutputFormat::Hevc, OutputFormat::Av1] {
            om.format = format;
            assert_eq!(count(&om), 1);
        }
    }

    pub(super) fn with_job(f: impl FnOnce(Cx<'_>)) {
        use effectcraft_project::{Comp, ItemKind, Project, render_queue::RenderSettings};
        use effectcraft_render::NoFootage;
        use effectcraft_time::{FrameRate, Tick};

        let mut project = Project::default();
        let comp = Comp::new(16, 16, FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let id = project.add_item("Comp", effectcraft_color::Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let mut output = OutputModule::for_format(OutputFormat::Hevc);
        output.codec.rate_control = RateControlMode::Quality;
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
            options: Default::default(),
        };
        f(Cx::new(&job));
    }

    #[test]
    fn replay_uses_only_the_description_and_a_fresh_run_keeps_that_encoder() {
        with_job(|cx| {
            let pool = rayon::ThreadPoolBuilder::new().num_threads(3).build().unwrap();
            let open = || pool.install(|| Opening::new(&cx, 4, 16, 16, 0..13, || Ok(0usize))).unwrap();
            let opening = open();
            let lanes = opening.lanes();
            assert!(lanes > 1);
            let replay = opening.finish::<()>(false, || panic!("unused lane opened")).unwrap();
            assert!(replay.encoders.len() < lanes);
            let mut opened = 0;
            let fresh = open()
                .finish::<()>(true, || {
                    opened += 1;
                    Ok(opened)
                })
                .unwrap();
            assert_eq!(fresh.encoders.len(), lanes);
            assert_eq!(opened + 1, lanes);
            assert_eq!(fresh.encoders, (0..lanes).collect::<Vec<_>>());
        });
    }

    #[test]
    fn large_packets_pause_lookahead_and_worker_errors_reach_the_caller() {
        with_job(|cx| {
            let comp = cx.comp().unwrap();
            let pool = rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap();
            let mut gops = pool.install(|| Gops::new(&cx, 4, 16, 16, 0..13, || Ok(Vec::new()))).unwrap();
            let encode = |seen: &mut Vec<u64>, _: &Vec<u8>, k| {
                if k == 12 {
                    return Err(crate::ExportError::Encode("last GOP failed".into()));
                }
                seen.push(k);
                Ok((k, 128 << 20)) // Charge a large packet without allocating it.
            };
            let render = |ks| cx.frames(comp, ks, |_, _| vec![]);
            assert_eq!(block_on(gops.batch(&cx, 0..4, render, encode, |_| Ok(()))).unwrap(), [0, 1, 2, 3]);
            assert_eq!(gops.encoders[1], [4], "stop after the first oversized packet");
            assert_eq!(block_on(gops.batch(&cx, 4..8, render, encode, |_| Ok(()))).unwrap(), [4, 5, 6, 7]);
            let err = block_on(gops.batch(&cx, 8..9, render, encode, |_| Ok(())));
            assert!(matches!(err, Err(crate::ExportError::Encode(e)) if e == "last GOP failed"));
        });
    }

    fn scheduler(pool: &'static budget::Budget) -> Gops<(), u64> {
        Gops {
            encoders: vec![(); 3],
            ready: vec![VecDeque::new(); 3],
            keyint: 4,
            start: 0,
            total: 10,
            buffered: pool.queue(),
            closed: true,
            #[cfg(not(target_arch = "wasm32"))]
            shards: None,
        }
    }

    #[test]
    fn suspended_export_cannot_block_another_or_lose_its_reservation() {
        use std::future::{pending, ready};
        use std::task::{Context, Waker};

        static POOL: budget::Budget = budget::Budget::new();
        with_job(|cx| {
            let encode = |_: &mut (), frame: &u64, k| {
                assert_eq!(*frame, k);
                Ok((k, 1))
            };
            let mut first = scheduler(&POOL);
            let mut second = scheduler(&POOL);
            assert_eq!(block_on(first.batch(&cx, 0..1, ready, encode, |_| Ok(()))).unwrap(), [0]);
            assert!(!POOL.idle());
            let mut paused = Box::pin(first.batch(&cx, 1..2, |_| pending::<Vec<u64>>(), encode, |_| Ok(())));
            assert!(paused.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_pending());
            let mut encoded = 0_u64;
            let mut count = |n| {
                encoded += n;
                Ok(())
            };
            let out = block_on(second.batch(&cx, 0..2, ready, encode, &mut count)).unwrap();
            assert_eq!(out, [0, 1]);
            assert!(second.ready.iter().all(VecDeque::is_empty));
            assert!(POOL.queue().reserve().is_none());
            drop(paused);
            assert!(POOL.idle());
            let out = block_on(second.batch(&cx, 2..10, ready, encode, &mut count)).unwrap();
            assert_eq!(out, (2..10).collect::<Vec<_>>());
            assert_eq!(encoded, 10);
            assert!(POOL.idle());
        });
    }

    #[test]
    fn abandoned_batches_return_charges_while_scheduler_is_alive() {
        use std::future::ready;
        use std::panic::{AssertUnwindSafe, catch_unwind};

        static POOL: budget::Budget = budget::Budget::new();
        with_job(|cx| {
            let encode = |_: &mut (), _: &u64, k| Ok((k, 128 << 20));
            let mut cancelled = scheduler(&POOL);
            let result = block_on(cancelled.batch(&cx, 0..1, ready, encode, |_| Err(crate::ExportError::Cancelled)));
            assert!(matches!(result, Err(crate::ExportError::Cancelled)));
            assert!(cancelled.ready.iter().all(VecDeque::is_empty));
            assert!(POOL.idle());

            let mut failed = scheduler(&POOL);
            let fail_late = |_: &mut (), _: &u64, k| {
                if k == 5 {
                    return Err(crate::ExportError::Encode("future packet".into()));
                }
                Ok((k, 1))
            };
            let result = block_on(failed.batch(&cx, 0..2, ready, fail_late, |_| Ok(())));
            assert!(matches!(result, Err(crate::ExportError::Encode(_))));
            assert!(failed.ready.iter().all(VecDeque::is_empty));
            assert!(POOL.idle());

            let mut interrupted = scheduler(&POOL);
            let render = |_| -> std::future::Ready<Vec<u64>> { panic!("render") };
            let result = catch_unwind(AssertUnwindSafe(|| block_on(interrupted.batch(&cx, 0..1, render, encode, |_| Ok(())))));
            assert!(result.is_err());
            assert!(POOL.idle());

            let mut panicked = scheduler(&POOL);
            let result = catch_unwind(AssertUnwindSafe(|| block_on(panicked.batch(&cx, 0..1, ready, encode, |_| panic!("progress")))));
            assert!(result.is_err());
            assert!(panicked.ready.iter().all(VecDeque::is_empty));
            assert!(POOL.idle());
        });
    }
}
