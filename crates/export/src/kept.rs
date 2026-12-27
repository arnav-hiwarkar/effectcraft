//! What an export encoded, kept in the disk cache for the next one: files of a sequence and
//! frames of a codec whose samples stand alone one by one, other movies in closed groups, which
//! start at a key frame and need nothing before it.
//!
//! A piece is found by what it is made of: the pictures of its frames
//! ([`effectcraft_render::Renderer::frame_key`]), the output module and the stream it is part of.
//! Its entry lists the source files the pictures were drawn from, looked at before it is used.
//! What isn't known for sure is neither kept nor looked for, and rendered as ever.
//!
//! A closed group's key does not say where in the movie it is, so a group that shows what an
//! earlier one of the same movie does can be read back too ([`Runs::repeat`]).

use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::SystemTime;

use effectcraft_project::Comp;
use effectcraft_project::render_queue::{FrameSample, GroupMiss, GroupMissStage, H264Preset, OutputFormat, OutputModule, RateControlMode};
use effectcraft_render::cache::FrameKeys;
#[cfg(not(target_arch = "wasm32"))]
use effectcraft_render::disk_cache::history;
#[cfg(not(target_arch = "wasm32"))]
use effectcraft_render::disk_cache::history_read::{HistoryReader, Sources};
use effectcraft_render::disk_cache::{DiskCache, EncodedPacket, EncodedUnit, Hash128, Kind};
use effectcraft_render::reads::{ReadFiles, ReadLog};
use rayon::prelude::*;

use crate::{Cx, Job, JobRenderer};

pub(crate) mod anchors;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod automatic;
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) mod identity;

#[cfg(not(target_arch = "wasm32"))]
mod inputs;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use inputs::Inputs;
mod merkle;
#[cfg(not(target_arch = "wasm32"))]
mod segment;
#[cfg(not(target_arch = "wasm32"))]
mod sequence;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use sequence::RepeatFile;

/// Changes with how pieces are cut and put together.
const VERSION: &str = "export-3";
/// The most frames looked up before an export starts.
const MAX_FRAMES: u64 = 1 << 20;
/// The largest piece kept.
const MAX_PIECE: usize = 64 << 20;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn hash(write: impl FnOnce(&mut Hash128)) -> u128 {
    let mut h = Hash128::default();
    write(&mut h);
    h.finish()
}

/// This build of the program: another one's encoders may write other bytes, or a fault mended
/// since.
fn build() -> Option<u128> {
    static BUILD: OnceLock<Option<u128>> = OnceLock::new();
    *BUILD.get_or_init(|| {
        // An updater can replace the path while this process keeps running.
        #[cfg(target_os = "linux")]
        let path = std::path::Path::new("/proc/self/exe");
        #[cfg(not(target_os = "linux"))]
        let path = &std::env::current_exe().ok()?;
        build_at(path)
    })
}

/// Package versions, sizes and modification times can all survive a
/// rebuild. Require the native change identity used for packet sources
/// or read the complete image once on platforms without that identity.
fn build_at(path: &std::path::Path) -> Option<u128> {
    let file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let made = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
    let mut h = Hash128::default();
    h.write(VERSION.as_bytes());
    h.write(env!("CARGO_PKG_VERSION").as_bytes());
    h.write(&made.as_nanos().to_le_bytes());
    h.write_u64(meta.len());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        h.write(b"native");
        h.write_u64(meta.dev());
        h.write_u64(meta.ino());
        h.write(&meta.ctime().to_le_bytes());
        h.write(&meta.ctime_nsec().to_le_bytes());
    }
    #[cfg(not(unix))]
    {
        use std::io::Read;

        h.write(b"content");
        let mut buf = [0; 8192];
        let mut read = 0u64;
        let mut input = &file;
        loop {
            let n = input.read(&mut buf).ok()?;
            if n == 0 {
                break;
            }
            read = read.checked_add(n as u64)?;
            if read > meta.len() {
                return None;
            }
            h.write(&buf[..n]);
        }
        if read != meta.len() || file.metadata().ok()?.modified().ok()? != meta.modified().ok()? {
            return None;
        }
    }
    Some(h.finish())
}

fn eligible_history(cx: &Cx<'_>) -> bool {
    use effectcraft_project::render_queue::RenderLog;

    !cfg!(target_arch = "wasm32")
        && crate::hardware::takes(cx.output.format)
        && cx.options.strict_footage
        && !cx.even_groups
        && cx.sink.is_none()
        && !cx.options.staged_timeline
        && cx.options.log != RenderLog::PlusPerFrameInfo
        && !effectcraft_render::passes::is_deferred(cx.job.accel)
}

/// Keep the candidate private until the entire packet history is validated.
/// A miss must leave the hardware attempt with no packet reader or writer.
pub(crate) fn before_hardware<'a>(cx: &Cx<'a>, total: u64) -> Option<Kept<'a>> {
    if !cx.options.hardware.is_some_and(|provider| provider.prefer_complete_history() && provider.fallback_history())
        || !eligible_history(cx)
        || cx.rate_reuse == RateReuse::Groups
        || cx.cut_groups.is_some()
        || cx.source_link.is_some()
        || cx.intermediate.is_some()
        || cx.kept.get().is_some()
        || cx.frame_times.is_some()
        || !(1..=MAX_HISTORY_PACKETS).contains(&total)
        || !(cx.output.format == OutputFormat::H264 || (cx.output.format == OutputFormat::Hevc && cx.output.codec.rate_control == RateControlMode::Bitrate))
        || !cx.options.kept?.has_encoded()
    {
        return None;
    }
    Kept::new(cx.job)
}

/// Only a pre-input refusal can arm a writer or partial software replay.
pub(crate) fn enable_fallback_history(cx: &Cx<'_>) -> bool {
    if !eligible_history(cx) {
        return false;
    }
    // A configured store keeps its own admission and spill policy. If it
    // declines, don't use diskless replay to bypass that decision.
    if cx.options.kept.is_some() {
        let Some(kept) = Kept::new(cx.job) else { return false };
        let _ = cx.kept.set(kept);
    }
    true
}

/// A job's side of the cache: the source files its frames were drawn from, and counts.
pub(crate) struct Kept<'a> {
    #[cfg(not(target_arch = "wasm32"))]
    idle: Option<crate::speculate::Session>,
    #[cfg(not(target_arch = "wasm32"))]
    replay_sources: OnceLock<Sources>,
    #[cfg(not(target_arch = "wasm32"))]
    epoch: history::Epoch,
    #[cfg(not(target_arch = "wasm32"))]
    segments: Mutex<segment::Proofs>,
    cache: &'a DiskCache,
    build: u128,
    started: SystemTime,
    /// The bytes this job may still add: a long export must not push out everything else.
    room: AtomicU64,
    /// Frames taken from an earlier export.
    pub reused: AtomicU64,
    /// Rendered inputs only. Each still passes through the encoder.
    #[cfg(not(target_arch = "wasm32"))]
    pub input_hits: AtomicU64,
    /// By output frame, until its piece is put away.
    reads: Mutex<HashMap<u64, ReadFiles>>,
    /// The keys of what this job put away.
    done: Mutex<HashSet<u128>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RateReuse {
    Groups,
    Whole,
    #[cfg(not(target_arch = "wasm32"))]
    Spill,
}

// Bound packet descriptors and the frame-key walk independently of payload size.
const MAX_HISTORY_PACKETS: u64 = 1 << 16;

impl<'a> Kept<'a> {
    pub fn new(job: &Job<'a>) -> Option<Kept<'a>> {
        let cache = job.options.kept.filter(|_| !cfg!(target_arch = "wasm32"))?;
        let om = job.output;
        // (uncompressed frames are large and quickly made; a GIF is one stream)
        let fits = match om.format {
            OutputFormat::H264 | OutputFormat::Hevc | OutputFormat::Av1 | OutputFormat::WebM | OutputFormat::ProRes => true,
            f => f.is_sequence(),
        };
        // (a read may fail unnoticed when missing footage is allowed)
        if !fits || !job.options.strict_footage || effectcraft_render::passes::is_deferred(job.accel) {
            return None;
        }
        // Only the idle writer's private, bounded sink may capture packets.
        // Its foreground reader must never populate the spool with misses.
        #[cfg(not(target_arch = "wasm32"))]
        let idle = crate::speculate::session(cache);
        #[cfg(not(target_arch = "wasm32"))]
        let private = idle.is_some();
        #[cfg(target_arch = "wasm32")]
        let private = false;
        if job.sink.is_some() && !private {
            return None;
        }
        Some(Kept {
            #[cfg(not(target_arch = "wasm32"))]
            idle,
            #[cfg(not(target_arch = "wasm32"))]
            replay_sources: OnceLock::new(),
            #[cfg(not(target_arch = "wasm32"))]
            epoch: cache.history_epoch(),
            #[cfg(not(target_arch = "wasm32"))]
            segments: Mutex::default(),
            cache,
            build: build()?,
            started: SystemTime::now(),
            room: AtomicU64::new(if private && job.sink.is_none() { 0 } else { cache.limit_bytes() / 4 }),
            reused: AtomicU64::new(0),
            #[cfg(not(target_arch = "wasm32"))]
            input_hits: AtomicU64::new(0),
            reads: Mutex::default(),
            done: Mutex::default(),
        })
    }

    /// Set only after the cursor consumed every packet and verified EOF.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn streamed_history(&self) -> bool {
        self.replay_sources.get().is_some()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn replay_valid_revision(&self) -> bool {
        self.idle.as_ref().is_none_or(crate::speculate::Session::current)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn replay_valid(&self) -> bool {
        self.replay_sources.get().is_none_or(|sources| sources.unchanged(self.cache)) && lock(&self.segments).valid(self.cache) && self.replay_valid_revision()
    }

    /// An accepted write alone cannot authorize replay. Avoid waiting for
    /// the writer or opening a payload when no usable proof was retained.
    fn repeatable(&self, key: u128) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            lock(&self.segments).remembers(key)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = key;
            false
        }
    }

    /// Where a frame notes the files it reads.
    pub fn log(&self) -> ReadLog {
        ReadLog::starting_at(self.cache.drop_generation())
    }

    /// Frame `k` was drawn from `files`.
    pub fn note(&self, k: u64, files: ReadFiles) {
        lock(&self.reads).insert(k, files);
    }

    /// Auto can render the same frame on two compositors and retain either
    /// result. Keep each observation beside its pixels until selection. A
    /// probe may also revisit a previous frame in a memory-limited window.
    pub(crate) fn probe_draw<T>(&self, k: u64, draw: impl FnOnce() -> T) -> (T, Option<ReadFiles>) {
        let prior = lock(&self.reads).remove(&k);
        let picture = draw();
        let mut reads = lock(&self.reads);
        let observed = match prior {
            Some(files) => reads.insert(k, files),
            None => reads.remove(&k),
        };
        (picture, observed)
    }

    /// It isn't known what frame `k` was drawn from.
    pub fn forget(&self, k: u64) {
        lock(&self.reads).remove(&k);
    }

    /// What frame `k` was drawn from, if it was.
    pub fn files(&self, k: u64) -> Option<ReadFiles> {
        lock(&self.reads).get(&k).cloned()
    }

    /// A held buffer carries no source stamps of its own. Only a known
    /// self-contained draw can safely cross a progress callback this way.
    pub fn self_contained(&self, k: u64) -> bool {
        lock(&self.reads).get(&k).is_some_and(|files| files.is_complete() && files.is_empty() && !files.is_partial() && !files.is_unkeyed())
    }

    /// The files of all `frames`, no longer needed here. `None`: not known of one.
    fn take_files(&self, frames: impl Iterator<Item = u64>) -> Option<ReadFiles> {
        let mut reads = lock(&self.reads);
        let mut all = Some(ReadFiles::default());
        for k in frames {
            match (reads.remove(&k), &mut all) {
                (Some(files), Some(all)) => all.extend(&files),
                _ => all = None,
            }
        }
        all
    }
}

/// Sequence frames can finish in parallel. Reserve the bytes before handing the
/// piece to the writer, without holding the set lock while it checks source files.
fn try_keep(room: &AtomicU64, done: &Mutex<HashSet<u128>>, key: u128, bytes: u64, enqueue: impl FnOnce() -> bool) {
    if room.try_update(Ordering::Relaxed, Ordering::Relaxed, |left| left.checked_sub(bytes)).is_err() {
        return;
    }
    let first = lock(done).insert(key);
    if first {
        if enqueue() {
            return;
        }
        lock(done).remove(&key);
    }
    room.fetch_add(bytes, Ordering::Relaxed);
}

#[test]
fn a_pending_piece_counts_toward_the_budget_until_refused() {
    let room = AtomicU64::new(10);
    let done = Mutex::new(HashSet::new());
    let put = |key, bytes| try_keep(&room, &done, key, bytes, || true);
    // A second worker finishes while the first checks its files. Only one fits.
    try_keep(&room, &done, 1, 6, || {
        std::thread::scope(|s| {
            s.spawn(|| put(2, 6));
        });
        assert!(!lock(&done).contains(&2));
        false
    });
    put(1, 6);
    put(1, 4); // A duplicate cannot spend the remaining room.
    put(2, 4);
    put(3, 1);
    assert_eq!(*lock(&done), HashSet::from([1, 2]));
}

/// Where a stream's pieces start.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Grid {
    /// At every frame.
    Each,
    /// At a key frame every so many frames.
    Every(u64),
    /// Where H.264 has them: after so many frames at most, sooner where the picture changes. Two
    /// IDR pictures in a row must differ in a number that counts them in one stream, so only the
    /// last piece may be a single frame.
    Cuts(u64),
}

/// The MP4 track has one edit for all its groups, including a singleton tail.
#[derive(Clone, Copy)]
struct TrackClock {
    step: i64,
    delay: i64,
}

/// How this encoder divides the output. The muxer's final track description can still change
/// after encoding the first picture. This plan only describes the units we can try to reuse.
#[derive(Clone, Copy)]
pub(crate) struct StreamPlan {
    grid: Grid,
    placed: bool,
    per_frame: usize,
    total: u64,
    /// Each group has its own encoder and rate control ([`StreamPlan::even`]): the length of a
    /// frame in the track's timescale, to check the order of pictures by.
    even: Option<TrackClock>,
}

impl StreamPlan {
    pub fn independent(total: u64) -> Self {
        Self { grid: Grid::Each, placed: false, per_frame: 1, total, even: None }
    }

    /// AVC always uses rate control and may insert an early IDR.
    pub fn mp4(output: &OutputModule, keyint: u32, total: u64) -> Self {
        if output.format == OutputFormat::H264 {
            Self { grid: Grid::Cuts(keyint.into()), placed: true, per_frame: 1, total, even: None }
        } else {
            Self::closed(output.codec.rate_control, keyint, total)
        }
    }

    /// HEVC and AV1, including AV1 in WebM.
    pub fn closed(rate: RateControlMode, keyint: u32, total: u64) -> Self {
        Self { grid: Grid::Every(keyint.into()), placed: rate == RateControlMode::Bitrate, per_frame: 1, total, even: None }
    }

    pub fn vp9(cfg: &craft_video::vp9::EncoderConfig, alpha: bool, total: u64) -> Self {
        Self { grid: Grid::Every(cfg.keyframe_interval.into()), placed: cfg.target_kbps.is_some(), per_frame: 1 + usize::from(alpha), total, even: None }
    }

    /// A bitrate movie whose groups each start their own rate control. What came before a group
    /// does not show in it, though it may hold reordered pictures.
    pub fn even(keyint: u32, total: u64, step: i64, delay: i64) -> Self {
        Self { grid: Grid::Every(keyint.into()), placed: false, per_frame: 1, total, even: Some(TrackClock { step, delay }) }
    }

    fn reusable(self, whole: bool) -> bool {
        match self.grid {
            Grid::Every(0) | Grid::Cuts(0) => false,
            // Adjacent IDRs from different encoders can repeat an ID. A
            // complete capture keeps the encoder's own order and rate state.
            Grid::Cuts(1) => whole,
            _ => true,
        }
    }

    /// Read a batch of independent samples together, but only one group at a time.
    pub fn ahead(self, frames: u64) -> usize {
        if self.grid == Grid::Each { frames as usize } else { 1 }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn only_reusable_streams_request_a_description_and_rate_control_binds_the_piece_to_its_start() {
    use effectcraft_project::{ItemKind, Project, render_queue::RenderSettings};
    use effectcraft_time::{FrameRate, Tick};

    let dir = tempfile::tempdir().unwrap();
    let cache = DiskCache::open(dir.path(), 1 << 30).unwrap();
    let mut project = Project::default();
    let comp = Comp::new(16, 16, FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
    let id = project.add_item("Comp", effectcraft_color::Label::Sandstone, None, ItemKind::Comp(comp.into()));
    // Even when quality is requested, AVC uses bitrate control. An interval of one makes
    // consecutive IDRs unsafe to splice. HEVC can keep single-picture groups.
    for (format, mode, interval, enabled, placed) in [
        (OutputFormat::H264, RateControlMode::Quality, 6, false, None),
        (OutputFormat::H264, RateControlMode::Quality, 1, true, None),
        (OutputFormat::H264, RateControlMode::Quality, 6, true, Some(true)),
        (OutputFormat::Hevc, RateControlMode::Quality, 1, true, Some(false)),
        (OutputFormat::Hevc, RateControlMode::Bitrate, 6, true, Some(true)),
    ] {
        let mut output = OutputModule::for_format(format);
        output.codec.rate_control = mode;
        output.keyframe_interval = interval;
        let job = Job {
            project: &project,
            footage: &effectcraft_render::NoFootage,
            expr: None,
            accel: None,
            comp: id,
            settings: &RenderSettings::default(),
            output: &output,
            path: "movie.mp4",
            sink: None,
            nested_switches: true,
            options: crate::JobOptions { strict_footage: true, kept: enabled.then_some(&*cache), ..Default::default() },
        };
        let mut cx = Cx::new(&job);
        if format == OutputFormat::H264 && interval == 1 {
            // Exercise the consecutive-IDR veto specifically in splice mode.
            cx.rate_reuse = RateReuse::Groups;
        }
        let comp = cx.comp().unwrap();
        let plan = StreamPlan::mp4(&output, output.keyint(25.0), 25);
        let mut described = false;
        let stream = Stream::new(&cx, comp, plan, || {
            described = true;
            String::from("first configuration")
        });
        assert_eq!(described, placed.is_some());
        assert_eq!(stream.is_some(), placed.is_some());
        if let Some(stream) = stream {
            let shifted = stream.started(0).finish() != stream.started(interval.into()).finish();
            assert_eq!(Some(shifted), placed);
            let changed = Stream::new(&cx, comp, plan, || String::from("changed configuration")).unwrap();
            assert_ne!(stream.key, changed.key);
        }
    }
}

/// How long to wait for the cache to store a group that this movie shows again.
const WRITE_WAIT: std::time::Duration = std::time::Duration::from_millis(250);

/// A part of the output, in order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Piece {
    Make {
        start: u64,
        end: u64,
    },
    Kept {
        start: u64,
        end: u64,
        key: u128,
    },
    /// A group that shows what an earlier one of this output does. It has no key yet: that goes by
    /// the compositor, which the job may still have to choose.
    Again {
        start: u64,
        end: u64,
    },
}

impl Piece {
    pub fn range(&self) -> Range<u64> {
        match *self {
            Piece::Make { start, end } | Piece::Kept { start, end, .. } | Piece::Again { start, end } => start..end,
        }
    }
}

#[test]
fn cut_misses_reserve_entire_windows_even_for_unknown_frames() {
    let grid = Grid::Cuts(u32::MAX.into());
    for frames in [[Some(7); 6], [None; 6]] {
        let mut starts = Vec::new();
        let pieces = Stream::cut_with_budget(grid, &frames, &|key| key == 0, 6 + 5, |start| {
            starts.push(start);
            Hash128::default()
        });
        assert_eq!(starts, [0, 1]);
        assert_eq!(pieces, [Piece::Make { start: 0, end: 6 }]);
    }
}

#[test]
fn cut_search_keeps_the_longest_hits_and_makes_the_entire_unsearched_suffix() {
    let started = |start| {
        let mut h = Hash128::default();
        h.write_u64(start);
        h
    };
    let key = |start, end| {
        let mut h = started(start);
        for _ in start..end {
            h.write(&7_u128.to_le_bytes());
        }
        Stream::ended(h, end - start)
    };
    let kept = |start, end| Piece::Kept { start, end, key: key(start, end) };
    let keys = HashSet::from([key(0, 2), key(0, 3), key(5, 8), key(8, 9)]);
    let have = |key| keys.contains(&key);
    let mut frames = [Some(7); 9];
    let grid = Grid::Cuts(9);
    let plan = |grid, budget| Stream::cut_with_budget(grid, &frames, &have, budget, started);
    // The first hit costs nine visits. Two misses then leave three visits, enough to
    // see 5..8 but not to finish that window. The gap starts at three, not five.
    assert_eq!(plan(grid, 9 + 6 + 5 + 3), [kept(0, 3), Piece::Make { start: 3, end: 9 }]);
    let gap = Piece::Make { start: 3, end: 5 };
    assert_eq!(plan(grid, 9 + 6 + 5 + 4), [kept(0, 3), gap, kept(5, 8), Piece::Make { start: 8, end: 9 }]);
    assert_eq!(plan(grid, 9 + 6 + 5 + 4 + 1), [kept(0, 3), gap, kept(5, 8), kept(8, 9)]);
    let first = [kept(0, 3), Piece::Make { start: 3, end: 9 }];
    assert_eq!(plan(Grid::Cuts(3), 3), first);
    assert_eq!(plan(Grid::Every(3), 0), first);
    assert_eq!(plan(Grid::Each, 0), [Piece::Make { start: 0, end: 8 }, kept(8, 9)]);
    // An unknown stops the search but leaves an earlier complete match valid.
    frames[2] = None;
    assert_eq!(Stream::cut_with_budget(grid, &frames, &have, 9, started), [kept(0, 2), Piece::Make { start: 2, end: 9 }]);
}

#[test]
fn repeat_preflight_preserves_every_position_across_holds_misses_and_cuts() {
    // Exhaust 5-run histories of fresh frames, stale entries and two hit
    // keys. Rebuild the expected timeline without using the run partition.
    for mut code in 0..4usize.pow(5) {
        let mut timeline = Vec::new();
        for width in [1, 32, 2, 19, 1] {
            timeline.extend(std::iter::repeat_n(code % 4, width));
            code /= 4;
        }
        let pieces = timeline
            .iter()
            .enumerate()
            .map(|(i, &key)| {
                let start = i as u64;
                if key == 0 { Piece::Make { start, end: start + 1 } } else { Piece::Kept { start, end: start + 1, key: key as u128 } }
            })
            .collect();
        let probes = AtomicU64::default();
        let plan = Stream::checked(pieces, |key| {
            probes.fetch_add(1, Ordering::Relaxed);
            key != 1
        });
        let mut cursor = 0;
        for piece in plan {
            let range = piece.range();
            assert_eq!(range.start, cursor);
            for frame in range.clone() {
                let key = timeline[frame as usize];
                let hit = match piece {
                    Piece::Make { .. } => None,
                    Piece::Kept { key, .. } => Some(key),
                    Piece::Again { .. } => panic!("repeat before in-movie planning"),
                };
                assert_eq!(hit, (key >= 2).then_some(key as u128));
            }
            cursor = range.end;
        }
        assert_eq!(cursor as usize, timeline.len());
        let expected = timeline.chunk_by(|a, b| a == b).filter(|r| r[0] != 0).count();
        assert_eq!(probes.into_inner() as usize, expected);
    }
}

/// Allow for the dependency list, packet headers and file envelope in
/// addition to MAX_PIECE. Unusually large entries are ordinary cache misses.
const MAX_FILE: u64 = 96 << 20;
const READ_WINDOW: u64 = 128 << 20;

#[derive(Clone, Copy)]
pub(crate) struct Read {
    key: u128,
    bytes: u64,
    packets: usize,
}

impl Read {
    // Keep the conservative allowance for packet buffers and source-list scratch.
    // Account for every occurrence, even if two frames have the same key.
    fn charge(self) -> u64 {
        self.bytes.saturating_mul(2).saturating_add((self.packets as u64).saturating_mul(size_of::<EncodedPacket>() as u64))
    }
}

/// Keep misses in order. One large piece can run alone. Reserve a whole
/// window before entering Rayon so no task waits for another to free room.
fn batch(reads: impl Iterator<Item = Option<Read>>, budget: u64) -> Vec<Option<Read>> {
    let mut booked = Vec::new();
    let mut left = budget;
    for read in reads {
        let bytes = read.map_or(0, Read::charge);
        if bytes > left && !booked.is_empty() {
            break;
        }
        left = left.saturating_sub(bytes);
        booked.push(read);
    }
    booked
}

#[test]
fn read_batches_charge_duplicate_keys_and_preserve_the_positions_of_misses() {
    let a = Read { key: 1, bytes: 80, packets: 1 };
    let b = Read { key: 2, bytes: 300, packets: 2 };
    let reads = [Some(a), None, Some(a), Some(a), Some(b), None, Some(a)];
    let mut pending = &reads[..];
    let mut batches = Vec::new();
    while !pending.is_empty() {
        let next = batch(pending.iter().copied(), 2 * a.charge());
        assert!(!next.is_empty());
        pending = &pending[next.len()..];
        batches.push(next.into_iter().map(|r| r.map(|r| r.key)).collect::<Vec<_>>());
    }
    assert_eq!(batches, [vec![Some(1), None, Some(1)], vec![Some(1)], vec![Some(2), None], vec![Some(1)]]);
}

/// A closed group or one complete rate-control history.
#[derive(Default)]
struct Open {
    /// Merge source stamps as packets arrive. A missing or unverifiable
    /// frame retires this entire capture, including its private file.
    history: Option<ReadFiles>,
    #[cfg(not(target_arch = "wasm32"))]
    epoch: Option<history::Epoch>,
    #[cfg(not(target_arch = "wasm32"))]
    spill: Option<history::Capture>,
    start: u64,
    frames: u64,
    packets: Vec<EncodedPacket>,
    bytes: usize,
}

#[cfg(not(target_arch = "wasm32"))]
mod spill;

impl Open {
    fn refuse_history(&mut self) {
        self.history = None;
        self.packets = Vec::new();
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.spill = None;
            self.epoch = None;
        }
    }

    fn note_sources(&mut self, next: Option<ReadFiles>) -> bool {
        let (Some(files), Some(next)) = (&mut self.history, next) else { return false };
        #[cfg(not(target_arch = "wasm32"))]
        let before = files.len();
        files.extend(&next);
        #[cfg(not(target_arch = "wasm32"))]
        if self.spill.is_some() && before != files.len() && !spill::bounded(files) {
            return false;
        }
        files.is_complete() && !files.is_partial() && !files.is_unkeyed()
    }

    fn after(&self, grid: Grid, taken: u64) -> u32 {
        // Only H.264's encoder writes a frame later than it takes it.
        match grid {
            Grid::Cuts(_) if taken == u64::MAX => u32::MAX,
            Grid::Cuts(_) => u32::try_from(taken.saturating_sub(self.start)).unwrap_or(u32::MAX),
            Grid::Each | Grid::Every(_) => self.frames as u32,
        }
    }

    /// What is open, whole now: its frames and packets.
    fn take(&mut self) -> Option<(Range<u64>, Vec<EncodedPacket>)> {
        let frames = self.start..self.start + self.frames;
        (self.start, self.frames, self.bytes) = (frames.end, 0, 0);
        let packets = std::mem::take(&mut self.packets);
        (!frames.is_empty()).then_some((frames, packets))
    }
}

/// One output stream of a job, as pieces.
pub(crate) struct Stream<'c, 'a> {
    cx: &'c Cx<'a>,
    kept: &'c Kept<'a>,
    comp: &'c Comp,
    anchors: Option<anchors::Anchors>,
    grid: Grid,
    /// Packets of a frame (an alpha stream beside the colour).
    per_frame: usize,
    total: u64,
    /// The output module and the stream.
    key: u128,
    /// A rate control made it: what a piece is depends on what came before it, so it is kept for
    /// its place.
    placed: bool,
    whole: bool,
    /// [`StreamPlan::even`]
    even: Option<TrackClock>,
    /// Stop looking up this sequence's own writes after a source reload.
    sequence_generation: Option<u64>,
    keys: OnceLock<StreamKeys>,
    open: Mutex<Open>,
}

struct StreamKeys {
    on: JobRenderer,
    frames: FrameKeys,
    actions: Option<merkle::Memo>,
    recurring_files: bool,
}

/// Keep this shortcut small even on million-frame timelines. Only a
/// completely populated sequence with enough returns to amortize storage
/// can bypass the ordinary adjacent-run preflight.
const MAX_RECURRING_FILES: usize = 8;

fn recurring_files(pieces: &[Piece], holds: impl Fn(u128) -> bool + Sync) -> bool {
    let mut distinct = Vec::new();
    let mut previous = None;
    let mut runs = 0;
    for (i, piece) in pieces.iter().enumerate() {
        let Piece::Kept { start, end, key } = *piece else { return false };
        if start != i as u64 || end != start + 1 {
            return false;
        }
        if previous == Some(key) {
            continue;
        }
        previous = Some(key);
        runs += 1;
        if !distinct.contains(&key) {
            if distinct.len() == MAX_RECURRING_FILES {
                return false;
            }
            distinct.push(key);
        }
    }
    // A long uninterrupted hold already has its own single-buffer path.
    distinct.len() > 1 && runs >= 10 * distinct.len() && distinct.par_iter().all(|&key| holds(key))
}

#[test]
fn recurring_preflight_checks_every_distinct_file_and_declines_holes_or_stale_interiors() {
    let mut timeline: Vec<_> = (0..128).map(|start| Piece::Kept { start, end: start + 1, key: u128::from(start % 2) }).collect();
    timeline[67] = Piece::Kept { start: 67, end: 68, key: 2 };
    let probes = Mutex::new(Vec::new());
    assert!(recurring_files(&timeline, |key| {
        lock(&probes).push(key);
        true
    }));
    let mut probes = probes.into_inner().unwrap();
    probes.sort_unstable();
    assert_eq!(probes, [0, 1, 2]);
    assert!(!recurring_files(&timeline, |key| key != 2));
    timeline[67] = Piece::Make { start: 67, end: 68 };
    assert!(!recurring_files(&timeline, |_| true));
    timeline.remove(67);
    assert!(!recurring_files(&timeline, |_| true));
}

impl<'c, 'a> Stream<'c, 'a> {
    /// Ask the encoder for its initial description only when the job can keep this stream.
    pub fn new(cx: &'c Cx<'a>, comp: &'c Comp, plan: StreamPlan, describe: impl FnOnce() -> String) -> Option<Self> {
        let StreamPlan { grid, placed, per_frame, total, even } = plan;
        let whole = placed && cx.rate_reuse != RateReuse::Groups;
        let kept = cx.kept.get().filter(|_| plan.reusable(whole))?;
        let about = describe();
        // Where it is written and the sound beside it change no picture.
        let module = OutputModule {
            name: String::new(),
            output: String::new(),
            audio: Default::default(),
            audio_sample_rate: 0,
            audio_channels: 0,
            audio_format: Default::default(),
            opus_bitrate_kbps: 0,
            opus_application: Default::default(),
            // Auto may resolve differently under another worker grant. Match
            // the concrete preset, including its frame reordering contract.
            h264_preset: cx.h264_preset(),
            ..cx.output.clone()
        };
        let key = hash(|h| {
            h.write(&kept.build.to_le_bytes());
            // Displaying LAST freezes the inter reconstruction and its CDFs.
            // The sample entry alone cannot distinguish these two encodes.
            if cx.av1_holds().is_some() {
                h.write(b"av1-display-last-v1");
            }
            if whole {
                h.write(b"single-rate-history-v1");
                h.write_u64(total);
            }
            if let Some(clock) = even {
                h.write(b"even-group-rate-v2");
                h.write(&clock.step.to_le_bytes());
                h.write(&clock.delay.to_le_bytes());
            }
            // Older one-frame movies cached the sample before the track's reorder edit.
            if total == 1 && module.format == OutputFormat::H264 && module.h264_preset != H264Preset::Speed {
                h.write(b"avc-singleton-edit-v2");
            }
            // (the slices of an H.264 picture go by the cores)
            h.write_u64(std::thread::available_parallelism().map_or(1, usize::from) as u64);
            h.write(
                format!("{module:?}|{:?}|{:?}|{:?}|{grid:?}|{placed}|{about}", cx.settings.field_render, cx.settings.rate(comp), comp.background).as_bytes(),
            );
        });
        let repeat = grid == Grid::Each
            && cx.output.format.is_sequence()
            && cx.sink.is_none()
            && !cx.options.staged_timeline
            && cx.frame_times.is_none()
            && crate::switch::Exact::SequenceRepeats.on();
        let sequence_generation = repeat.then(|| kept.cache.drop_generation());
        let anchors = if matches!(grid, Grid::Every(1..)) && !placed && even.is_none() {
            anchors::Anchors::new(cx.job, comp, total)
        } else {
            None
        };
        Some(Stream {
            cx,
            kept,
            comp,
            anchors,
            grid,
            per_frame,
            total,
            key,
            placed,
            whole,
            even,
            sequence_generation,
            keys: OnceLock::new(),
            open: Mutex::default(),
        })
    }

    fn frame_keys(&self, on: JobRenderer) -> FrameKeys {
        FrameKeys::for_export(&self.cx.renderer_on(on), self.cx.job.comp, self.total)
    }

    fn frame_key(&self, keys: &FrameKeys, on: JobRenderer, k: u64) -> Option<u128> {
        let r = self.cx.renderer_on(on);
        let at = |t| r.frame_key(self.cx.job.comp, t, keys);
        match self.cx.settings.sample(self.comp, k) {
            FrameSample::Progressive(t) => at(t),
            FrameSample::Fields { first, second, upper_first } => {
                let (a, b) = (at(first)?, at(second)?);
                Some(hash(|h| {
                    h.write_u64(u64::from(upper_first));
                    h.write(&a.to_le_bytes());
                    h.write(&b.to_le_bytes());
                }))
            }
        }
    }

    /// The start of the key of a piece at `start`: its frames' keys follow, then
    /// [`Stream::ended`].
    fn started(&self, start: u64) -> Hash128 {
        let mut h = Hash128::default();
        h.write(&self.key.to_le_bytes());
        h.write_u64(if self.placed { start } else { 0 });
        h
    }

    fn ended(mut h: Hash128, frames: u64) -> u128 {
        h.write_u64(frames);
        h.finish()
    }

    /// Only a strict MP4 output can discard a staged movie after a late read failure.
    #[cfg(not(target_arch = "wasm32"))]
    fn spill_enabled(&self) -> bool {
        self.whole
            && self.cx.rate_reuse == RateReuse::Spill
            && self.cx.job.sink.is_none()
            && self.per_frame == 1
            && !self.cx.job.options.staged_timeline
            && matches!(self.cx.output.format, OutputFormat::H264 | OutputFormat::Hevc | OutputFormat::Av1)
    }

    // Only spill-enabled continuous streams can reduce the buffered prefix.
    // This is a payload threshold, not a bound on a single mux sample.
    fn buffer_limit(&self) -> usize {
        #[cfg(not(target_arch = "wasm32"))]
        if self.spill_enabled() {
            return self.cx.options.cache_budget.unwrap_or(MAX_PIECE).min(MAX_PIECE);
        }
        MAX_PIECE
    }

    fn independent(&self) -> bool {
        matches!(self.grid, Grid::Every(1..)) && !self.placed && !self.whole
    }

    /// Number of pictures promised by this capture, including a short tail.
    /// A cut in the middle cannot turn a prefix into a reusable segment.
    pub(crate) fn capture_frames(&self, start: u64) -> Option<u64> {
        if self.whole {
            return (start == 0 && self.history_fits()).then_some(self.total);
        }
        let Grid::Every(interval) = self.grid else { return None };
        if !self.independent() {
            return None;
        }
        let frames = if let Some(cuts) = &self.anchors {
            cuts.end(start, interval)?.checked_sub(start)?
        } else {
            if !start.is_multiple_of(interval) {
                return None;
            }
            self.total.checked_sub(start)?.min(interval)
        };
        (1..=MAX_HISTORY_PACKETS / self.per_frame as u64).contains(&frames).then_some(frames)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn segment_spill(&self) -> bool {
        self.independent()
            && self.per_frame == 1
            && !self.cx.job.options.staged_timeline
            && self.cx.job.sink.is_none()
            && matches!(self.cx.output.format, OutputFormat::Hevc | OutputFormat::Av1)
    }

    fn history_fits(&self) -> bool {
        self.total > 0 && self.total <= MAX_HISTORY_PACKETS / self.per_frame as u64
    }

    /// Use the writer's exact address and alignment rules for idle admission.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn independent_action(&self, frames: Range<u64>) -> Option<u128> {
        let on = self.cx.choice()?.renderer;
        merkle::Fixed::new(self, on)?;
        let keys = FrameKeys::new(&self.cx.renderer_on(on), self.cx.job.comp);
        self.piece_key(frames, &keys, on)
    }

    fn piece_key(&self, frames: Range<u64>, keys: &FrameKeys, on: JobRenderer) -> Option<u128> {
        // Independent files need no parallel collection or temporary vector.
        // Both capture and a later same-job probe use this exact address.
        if self.grid == Grid::Each && frames.end.checked_sub(frames.start) == Some(1) {
            let mut h = self.started(frames.start);
            h.write(&self.frame_key(keys, on, frames.start)?.to_le_bytes());
            return Some(Self::ended(h, 1));
        }
        let fixed = merkle::Fixed::new(self, on);
        if let Some(fixed) = fixed {
            if self.anchors.is_some() {
                if self.capture_frames(frames.start)? != frames.end.checked_sub(frames.start)? {
                    return None;
                }
            } else {
                fixed.index(&frames)?;
            }
        }
        let count = frames.end - frames.start;
        let start = frames.start;
        let known: Option<Vec<u128>> = frames.into_par_iter().map(|k| self.frame_key(keys, on, k)).collect();
        if let Some(fixed) = fixed {
            return fixed.action(known?.into_iter().map(Some));
        }
        let mut h = self.started(start);
        for key in known? {
            h.write(&key.to_le_bytes());
        }
        Some(Self::ended(h, count))
    }

    pub(crate) fn preferred(&self, step: i64, delay: i64) -> Option<Preferred> {
        if !self.whole {
            return None;
        }
        let clock = TrackClock { step, delay };
        Some(Preferred { key: self.key, clock, hit: self.history(Some(clock))? })
    }

    /// Read once, before choosing a renderer or sending any samples to the muxer.
    /// A full set of hits from different encodes could still splice rate histories.
    fn history(&self, clock: Option<TrackClock>) -> Option<(Piece, History)> {
        #[cfg(target_arch = "wasm32")]
        let _ = clock;
        if !self.history_fits() || !self.kept.cache.has_encoded() {
            return None;
        }
        let choices = match self.cx.choice() {
            Some(c) => vec![c.renderer],
            None => vec![JobRenderer::Cpu, JobRenderer::Gpu],
        };
        choices.into_iter().find_map(|on| {
            let keys = self.frame_keys(on);
            let key = self.piece_key(0..self.total, &keys, on)?;
            let piece = Piece::Kept { start: 0, end: self.total, key };
            #[cfg(not(target_arch = "wasm32"))]
            if self.spill_enabled() {
                let bytes = self.kept.cache.encoded_bytes(key)?;
                // The envelope alone may push a short movie just above the
                // regular payload cap. It is still safe to index that movie.
                if bytes > self.buffer_limit() as u64 {
                    let cursor = self.kept.cache.open_history(key, bytes, self.total as usize, self.cx.job.options.stop)?;
                    self.preflight_movie(clock, cursor.timings())?;
                    if !self.kept.replay_valid_revision() {
                        return None;
                    }
                    self.cx.decide_as_kept(on);
                    return Some((piece, History::File(Box::new(cursor))));
                }
            }
            let read = self.schedule(std::iter::once(Some(piece))).pop()??;
            #[cfg(not(target_arch = "wasm32"))]
            let unit = {
                let (unit, sources) = self.kept.cache.get_encoded_with_sources(read.key, read.bytes, read.packets, MAX_PIECE)?;
                if unit.packets.iter().any(|p| p.data.is_empty()) {
                    return None;
                }
                self.preflight_movie(clock, unit.packets.iter().map(|p| (p.key, p.offset, p.after)))?;
                if !self.kept.replay_valid_revision() {
                    return None;
                }
                lock(&self.kept.segments).retain(sources)?;
                unit
            };
            #[cfg(target_arch = "wasm32")]
            let unit = self.read(read)?;
            self.cx.decide_as_kept(on);
            Some((piece, History::Memory(unit)))
        })
    }

    /// The pieces the output is made of: those an earlier export kept, and what is still to make.
    /// A job yet to choose its compositor takes the one most of them were drawn on.
    pub fn pieces(&self) -> Vec<Piece> {
        let all = vec![Piece::Make { start: 0, end: self.total }];
        if self.total == 0 || self.total > MAX_FRAMES {
            return all;
        }
        let cache = self.kept.cache;
        if self.anchors.is_none() && !cache.has_encoded() {
            return all;
        }
        // Fixed grids make one membership probe per output unit. Avoid
        // copying the entire cache, even for a one-picture export. Variable
        // cuts can make millions of overlapping probes, so snapshot once.
        // Idle jobs may consume only the groups admitted by their session.
        #[cfg(not(target_arch = "wasm32"))]
        let admitted = self.kept.idle.as_ref().map(|idle| idle.actions().collect::<HashSet<_>>());
        #[cfg(target_arch = "wasm32")]
        let admitted: Option<HashSet<u128>> = None;
        let cuts = admitted.or_else(|| matches!(self.grid, Grid::Cuts(_)).then(|| cache.keys(Kind::Encoded).into_iter().collect()));
        let have = |key| match &cuts {
            Some(keys) => keys.contains(&key),
            None => cache.contains(Kind::Encoded, key),
        };
        if let (Some(anchors), Grid::Every(interval)) = (&self.anchors, self.grid) {
            return anchors.pieces(self, interval, have);
        }
        let choice = self.cx.choice();
        let on = |on: JobRenderer| {
            let keys = self.frame_keys(on);
            let fixed = merkle::Fixed::new(self, on);
            let mut actions = fixed.and_then(|f| f.memo(self, &keys));
            let frames: Vec<Option<u128>> = (0..self.total).into_par_iter().map(|k| self.frame_key(&keys, on, k)).collect();
            let candidates = match fixed {
                Some(f) => f.cut(&frames, &have, actions.as_mut()),
                None => self.cut(&frames, &have),
            };
            let holds = |key| cache.holds_encoded(key);
            let recurring_files = self.sequence_generation.is_some() && on == JobRenderer::Cpu && keys.stable_inputs() && recurring_files(&candidates, holds);
            let pieces = if recurring_files { candidates } else { Self::checked(candidates, holds) };
            let kept: u64 = pieces.iter().filter(|p| matches!(p, Piece::Kept { .. })).map(|p| p.range().end - p.range().start).sum();
            (kept, StreamKeys { on, frames: keys, actions, recurring_files }, pieces)
        };
        let choices = match choice {
            Some(c) => vec![c.renderer],
            None => vec![JobRenderer::Gpu, JobRenderer::Cpu],
        };
        match choices.into_iter().map(on).max_by_key(|(kept, ..)| *kept) {
            Some((kept, keys, pieces)) if kept > 0 || (choice.is_some() && keys.actions.is_some()) => {
                // A miss can still save the writer a second walk. Never settle Auto on a miss.
                if kept > 0 {
                    self.cx.decide_as_kept(keys.on);
                }
                let _ = self.keys.set(keys);
                pieces
            }
            _ => all,
        }
    }

    /// Planning and replay share the same stable-input address. A memoized
    /// unknown stays unknown. A stale generation requires a fresh walk.
    fn group_key(&self, frames: Range<u64>, plan: &StreamKeys) -> Option<u128> {
        let planned = plan.actions.as_ref().and_then(|memo| memo.address(&frames, self.kept.cache));
        planned.unwrap_or_else(|| self.piece_key(frames, &plan.frames, plan.on))
    }

    /// `pieces` with the groups to make that show what an earlier one does set apart, to be taken
    /// from the cache once that one is in it. `lanes`: the groups encoded side by side.
    fn with_repeats(&self, pieces: Vec<Piece>, lanes: usize) -> Vec<Piece> {
        let Grid::Every(n) = self.grid else { return pieces };
        // (what a private or staged job stores is not for itself)
        if !self.independent()
            || (self.anchors.is_none() && self.total <= n)
            || self.total > MAX_FRAMES
            || self.cx.job.sink.is_some()
            || self.cx.job.options.staged_timeline
        {
            return pieces;
        }
        // Do not change the renderer trial batch or turn a parallel GPU
        // pass into a serial pass that may pack on another device.
        let Some(on) = self.cx.choice().map(|c| c.renderer) else { return pieces };
        if self.even.is_some() || (on == JobRenderer::Gpu && (lanes > 1 || self.anchors.is_some())) {
            return pieces;
        }
        let made;
        let keys = match self.keys.get().filter(|keys| keys.on == on) {
            Some(keys) => keys,
            None => {
                made = StreamKeys { on, frames: self.frame_keys(on), actions: None, recurring_files: false };
                &made
            }
        };
        let mut seen = HashSet::new();
        let mut out = Vec::with_capacity(pieces.len());
        for piece in pieces {
            let Piece::Make { start, end } = piece else {
                out.push(piece);
                continue;
            };
            // A make run starts at a complete group, possibly off the global
            // grid. Its short last group belongs to this shot alone.
            let groups: Vec<Option<u128>> = (0..(end - start).div_ceil(n))
                .into_par_iter()
                .map(|g| {
                    let first = start + g * n;
                    self.group_key(first..(first + n).min(end), keys)
                })
                .collect();
            let again: Vec<bool> = groups.into_iter().map(|key| key.is_some_and(|key| !seen.insert(key))).collect();
            cut_repeats(start..end, n, &again, lanes, &mut out);
        }
        out
    }

    /// The piece an earlier group of this output left for `frames`, if it is stored by now.
    fn again(&self, frames: Range<u64>) -> Result<Piece, GroupMissStage> {
        let on = self.cx.choice().ok_or(GroupMissStage::KeyUnavailable)?.renderer;
        let keys = self.keys.get().filter(|keys| keys.on == on).ok_or(GroupMissStage::KeyUnavailable)?;
        let key = self.group_key(frames.start..frames.end, keys).ok_or(GroupMissStage::KeyUnavailable)?;
        if !lock(&self.kept.done).contains(&key) {
            return Err(GroupMissStage::NotStored);
        }
        if !self.kept.repeatable(key) {
            return Err(GroupMissStage::OriginalMissing);
        }
        if !self.kept.cache.settle_encoded(key, WRITE_WAIT) {
            return Err(GroupMissStage::NotReady);
        }
        Ok(Piece::Kept { start: frames.start, end: frames.end, key })
    }

    /// The output cut into the pieces of `have` and the rest.
    fn cut(&self, frames: &[Option<u128>], have: &impl Fn(u128) -> bool) -> Vec<Piece> {
        // Each renderer gets its own allowance, even if the first one found nothing.
        Self::cut_with_budget(self.grid, frames, have, 8 * MAX_FRAMES, |start| self.started(start))
    }

    fn cut_with_budget(grid: Grid, frames: &[Option<u128>], have: &impl Fn(u128) -> bool, budget: u64, mut started: impl FnMut(u64) -> Hash128) -> Vec<Piece> {
        Self::cut_by(grid, frames.len() as u64, budget, |start| Self::piece_at(grid, start, frames, have, started(start)))
    }

    fn cut_by(grid: Grid, total: u64, mut budget: u64, mut at: impl FnMut(u64) -> Option<(u64, u128)>) -> Vec<Piece> {
        let mut pieces = Vec::new();
        let (mut start, mut make) = (0, 0);
        while start < total {
            // Overlapping cut searches can visit quadratically many frames. Reserve a whole
            // window even if an unknown frame might end it early: never settle for a shorter
            // match on exhaustion. The suffix below includes any gap since the last hit.
            if let Grid::Cuts(n) = grid {
                let Some(left) = budget.checked_sub(n.min(total - start)) else { break };
                budget = left;
            }
            if let Some((end, key)) = at(start) {
                if make < start {
                    pieces.push(Piece::Make { start: make, end: start });
                }
                pieces.push(Piece::Kept { start, end, key });
                (start, make) = (end, end);
            } else {
                start = match grid {
                    Grid::Each | Grid::Cuts(_) => start + 1,
                    Grid::Every(n) => (start / n + 1) * n,
                };
            }
        }
        if make < total {
            pieces.push(Piece::Make { start: make, end: total });
        }
        pieces
    }

    fn piece_at(grid: Grid, start: u64, frames: &[Option<u128>], have: &impl Fn(u128) -> bool, mut h: Hash128) -> Option<(u64, u128)> {
        let frames = frames.get(start as usize..)?;
        let (shortest, longest) = match grid {
            Grid::Each => (1, 1),
            Grid::Every(n) => (n.min(frames.len() as u64), n),
            Grid::Cuts(n) => (2.min(frames.len() as u64), n),
        };
        let mut found = None;
        for (n, frame) in (1..=longest).zip(frames) {
            let Some(frame) = frame else { break };
            h.write(&frame.to_le_bytes());
            if n >= shortest {
                let key = Self::ended(h, n);
                if have(key) {
                    found = Some((start + n, key));
                }
            }
        }
        found
    }

    /// `pieces` without those whose source files changed.
    /// A long hold needs just one header probe. This is a planning hint
    /// only. Keep every position and verify each payload and its sources
    /// again when reading, even if an earlier occurrence was a hit.
    fn checked(pieces: Vec<Piece>, holds: impl Fn(u128) -> bool + Sync) -> Vec<Piece> {
        let same = |a: &Piece, b: &Piece| matches!((a, b), (Piece::Kept { key: x, .. }, Piece::Kept { key: y, .. }) if x == y);
        let good: Vec<bool> = pieces
            .par_chunk_by(same)
            .flat_map_iter(|run| {
                let valid = match run.first() {
                    Some(Piece::Kept { key, .. }) => holds(*key),
                    _ => true,
                };
                std::iter::repeat_n(valid, run.len())
            })
            .collect();
        let mut out: Vec<Piece> = Vec::with_capacity(pieces.len());
        for (piece, good) in pieces.into_iter().zip(good) {
            let piece = if good { piece } else { Piece::Make { start: piece.range().start, end: piece.range().end } };
            match (out.last_mut(), piece) {
                (Some(Piece::Make { end, .. }), Piece::Make { end: to, .. }) => *end = to,
                _ => out.push(piece),
            }
        }
        out
    }

    pub fn can_repeat_files(&self) -> bool {
        self.sequence_generation.is_some_and(|generation| self.kept.cache.drop_generation() == generation)
    }

    /// Revisit only misses in this admission window. A previous batch may
    /// have queued a matching file since planning. The writer never waits
    /// for us and we never flush it. Membership is only a hint, so these
    /// pieces still go through schedule, sealed reads and publication checks.
    pub fn recent_files(&self, frames: &[u64], earlier: &HashMap<u64, Piece>) -> HashMap<u64, Piece> {
        let mut recent = HashMap::new();
        let Some(plan) = self.keys.get() else { return recent };
        // Changing the batch shape may change GPU packing. Leave that path alone.
        if plan.recurring_files
            || plan.on != JobRenderer::Cpu
            || !self.cx.sound()
            || !plan.frames.stable_inputs()
            || self.cx.choice().is_none_or(|choice| choice.renderer != plan.on)
            || lock(&self.kept.done).is_empty()
        {
            return recent;
        }
        for &start in frames {
            if start >= self.total || earlier.contains_key(&start) {
                continue;
            }
            let end = start + 1;
            if let Some(key) = self.piece_key(start..end, &plan.frames, plan.on)
                && self.kept.repeatable(key)
            {
                recent.insert(start, Piece::Kept { start, end, key });
            }
        }
        recent
    }

    /// A sequence file is a one-packet closed group. A same-job hit must
    /// also match the exact source stamps retained when it was enqueued.
    pub fn read_file(&self, read: Read, repeated: bool) -> Option<EncodedUnit> {
        if !repeated {
            return self.read(read);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let unit = self.buffered_group(read, true).ok()?;
            self.can_repeat_files().then_some(unit)
        }
        #[cfg(target_arch = "wasm32")]
        None
    }

    /// Schedule a nonempty prefix for any nonempty input. A missing
    /// file still occupies the position of its piece.
    pub fn schedule(&self, pieces: impl Iterator<Item = Option<Piece>>) -> Vec<Option<Read>> {
        let reads = pieces.map(|piece| {
            let Piece::Kept { start, end, key } = piece? else { return None };
            if self.grid == Grid::Each {
                let plan = self.keys.get()?;
                // A file parameter may change after planning, including one
                // observed by the key walk but absent from the rendered log.
                if self.cx.choice()?.renderer != plan.on || (!plan.frames.stable_inputs() && self.piece_key(start..end, &plan.frames, plan.on)? != key) {
                    return None;
                }
            }
            let bytes = self.kept.cache.encoded_bytes(key).filter(|&n| n <= MAX_FILE)?;
            let packets = usize::try_from(end.checked_sub(start)?).ok()?.checked_mul(self.per_frame)?;
            Some(Read { key, bytes, packets })
        });
        batch(reads, READ_WINDOW)
    }

    /// Recheck the size on the open handle and all dependencies on use.
    pub fn read(&self, read: Read) -> Option<EncodedUnit> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let (unit, sources) = self.kept.cache.get_encoded_with_sources(read.key, read.bytes, read.packets, MAX_PIECE)?;
            if !self.kept.replay_valid_revision() {
                return None;
            }
            lock(&self.kept.segments).retain(sources)?;
            Some(unit)
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.kept.cache.get_encoded_with_limits(read.key, read.bytes, read.packets, MAX_PIECE)
        }
    }

    /// `n` frames were taken from an earlier export.
    pub fn reused(&self, n: u64) {
        self.kept.reused.fetch_add(n, Ordering::Relaxed);
    }

    /// The next packets are of the frames from `start` on.
    pub fn begin(&self, start: u64) {
        let mut open = lock(&self.open);
        (open.start, open.frames, open.bytes) = (start, 0, 0);
        open.packets.clear();
        open.history = None;
        #[cfg(not(target_arch = "wasm32"))]
        {
            open.spill = None;
            open.epoch = None;
        }
    }

    /// The next frame's packets (in decoding order), written when the encoder had taken the
    /// frames before `taken` (`u64::MAX`: at the end of the stream).
    /// Borrow the muxer's bytes until the entire frame, including alpha, fits.
    pub fn add(&self, data: &[u8], alpha: Option<&[u8]>, key: bool, offset: i32, taken: u64) {
        if key && !self.whole {
            self.finish();
        }
        let mut open = lock(&self.open);
        let capture = self.whole || self.independent();
        // Only Unix has a free-space probe for private capture. Elsewhere
        // keep the ordinary small-history writer, even for cursor readers.
        let limit = if cfg!(unix) { self.buffer_limit() } else { MAX_PIECE };
        if capture && open.frames == 0 {
            open.history = self.capture_frames(open.start).map(|_| ReadFiles::default());
            #[cfg(not(target_arch = "wasm32"))]
            {
                open.epoch = (self.spill_enabled() || self.segment_spill()).then_some(self.kept.epoch);
            }
        }
        open.frames += 1;
        open.bytes = open.bytes.saturating_add(data.len()).saturating_add(alpha.map_or(0, <[u8]>::len));
        if capture {
            // One output picture per input. Reordering changes their order, never
            // their union. Drain one completed frame even after capture failed.
            let next = lock(&self.kept.reads).remove(&(open.start + (open.frames - 1)));
            if !open.note_sources(next)
                || open.bytes as u64 > self.kept.room.load(Ordering::Relaxed)
                || open.frames > self.capture_frames(open.start).unwrap_or(0)
                || data.is_empty()
                || (open.frames == 1 && !key)
                || self.per_frame != 1 + usize::from(alpha.is_some())
                || alpha.is_some_and(<[u8]>::is_empty)
                || (self.independent() && self.even.is_none() && offset != 0)
            {
                open.refuse_history();
                return;
            }
            if open.bytes > limit {
                #[cfg(not(target_arch = "wasm32"))]
                if alpha.is_none() && open.epoch.is_some() {
                    let after = self.after(&open, taken);
                    if open.append_history(self, data, key, offset, after).is_none() {
                        open.refuse_history();
                    }
                } else {
                    open.refuse_history();
                }
                #[cfg(target_arch = "wasm32")]
                open.refuse_history();
            }
        }
        if open.bytes > limit {
            open.packets.clear();
        } else {
            let after = self.after(&open, taken);
            for bytes in std::iter::once(data).chain(alpha) {
                open.packets.push(EncodedPacket { data: bytes.to_vec(), key, offset, after });
            }
        }
        // Do not wait for the next keyframe to seal a known closed group.
        // A stop or a mux failure at this boundary can otherwise lose a whole
        // GOP. Continuous rate histories and early cuts still need finish().
        let complete = self.grid == Grid::Each || (self.independent() && self.capture_frames(open.start) == Some(open.frames));
        drop(open);
        if complete {
            self.finish();
        }
    }

    fn after(&self, open: &Open, taken: u64) -> u32 {
        if self.even.is_none() {
            return open.after(self.grid, taken);
        }
        // Its encoder may hold pictures back until the group ends. A batch can run on past
        // the group, but no sound is written within a batch, so the group's end stands for it.
        let group = self.capture_frames(open.start).unwrap_or(open.frames);
        taken.saturating_sub(open.start).clamp(open.frames.min(group), group) as u32
    }

    /// The stream ends here, or goes on with a kept piece: what is open is whole.
    pub fn finish(&self) {
        // (put away with nothing locked: its keys are worked out on many threads)
        let mut open = lock(&self.open);
        let Some((frames, packets)) = open.take() else { return };
        let history = open.history.take();
        #[cfg(not(target_arch = "wasm32"))]
        let spill = open.spill.take();
        drop(open);
        let files = if self.whole || self.independent() {
            if self.capture_frames(frames.start) != Some(frames.end - frames.start) {
                return;
            }
            history
        } else {
            self.kept.take_files(frames.clone())
        };
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(capture) = spill {
            if !self.cx.job.options.stop.is_some_and(|stop| stop.load(Ordering::Relaxed))
                && let Some(files) = files
                && let Some(history) = capture.finish(self.kept.cache, &files, self.kept.started)
            {
                self.store(frames, history.bytes(), &files, |key| history.enqueue(self.kept.cache, key));
            }
            return;
        }
        if let Some(files) = files.filter(|_| packets.len() as u64 == (frames.end - frames.start) * self.per_frame as u64) {
            let unit = EncodedUnit { packets };
            self.put(frames, unit.len() as u64, &files, || unit);
        }
    }

    /// Whether the frames before `end` finish with a single IDR picture that another would follow
    /// ([`Grid::Cuts`]). (The encoder may hold a run's only frame back.)
    pub fn ends_alone(&self, end: u64) -> bool {
        let open = lock(&self.open);
        matches!(self.grid, Grid::Cuts(_)) && open.frames <= 1 && open.start + 1 == end && end < self.total
    }

    fn put(&self, frames: Range<u64>, bytes: u64, files: &ReadFiles, unit: impl FnOnce() -> EncodedUnit) {
        let kept = self.kept;
        self.store(frames, bytes, files, |key| kept.cache.put_encoded_with_limit(key, unit(), files, kept.cache.drop_generation(), kept.started, MAX_FILE));
    }

    fn store(&self, frames: Range<u64>, bytes: u64, files: &ReadFiles, enqueue: impl FnOnce(u128) -> bool) {
        let kept = self.kept;
        #[cfg(not(target_arch = "wasm32"))]
        if kept.idle.as_ref().is_some_and(|idle| !idle.current() || !files.is_empty()) {
            return;
        }
        if !self.cx.sound() || kept.room.load(Ordering::Relaxed) < bytes || !files.is_complete() || files.is_partial() || files.is_unkeyed() {
            return;
        }
        let Some(on) = self.cx.choice().map(|c| c.renderer) else { return };
        let keys = self.keys.get_or_init(|| StreamKeys { on, frames: self.frame_keys(on), actions: None, recurring_files: false });
        if keys.on != on {
            return;
        }
        let planned = keys.actions.as_ref().and_then(|memo| memo.lookup(&frames, files, kept.cache));
        if let Some(key) = planned.unwrap_or_else(|| self.piece_key(frames, &keys.frames, on)) {
            try_keep(&kept.room, &kept.done, key, bytes, || {
                if !enqueue(key) {
                    return false;
                }
                #[cfg(not(target_arch = "wasm32"))]
                if (self.cx.repeats_planned() || (self.sequence_generation.is_some() && on == JobRenderer::Cpu && keys.frames.stable_inputs()))
                    && let Some(original) = effectcraft_render::disk_cache::EntryFiles::of(files, None).and_then(|f| f.settled(kept.started))
                {
                    lock(&kept.segments).remember(key, original, kept.started);
                }
                true
            });
        }
    }

    /// Keep `data`, the file of each of `frames`, which show the picture of the first.
    pub fn put_file(&self, frames: &[u64], data: &[u8]) {
        let files = frames.first().and_then(|k| self.kept.files(*k));
        let _ = self.kept.take_files(frames.iter().copied());
        let Some(files) = files.filter(|_| data.len() <= MAX_PIECE) else { return };
        for k in frames {
            // Held frames may share a key. Copy the file only after reserving
            // room for a key this job has not already stored.
            self.put(*k..k + 1, data.len() as u64, &files, || {
                let packet = EncodedPacket { data: data.to_vec(), key: true, offset: 0, after: 1 };
                EncodedUnit { packets: vec![packet] }
            });
        }
    }
}

/// Cut `range`, groups of `n` frames to make, at the runs of groups that are there `again`.
/// Taking `r` groups out of a run made `lanes` at a time leaves two runs, each with a last round
/// that may not be full. With `r + 1 >= lanes`, or at an end of the run, that is never more rounds
/// than before. Shorter runs of repeats are made as ever.
fn cut_repeats(range: Range<u64>, n: u64, again: &[bool], lanes: usize, out: &mut Vec<Piece>) {
    let (mut make, mut at) = (range.start, range.start);
    for run in again.chunk_by(|a, b| a == b) {
        let end = (at + run.len() as u64 * n).min(range.end);
        if run.first() == Some(&true) && (at == range.start || end == range.end || run.len() + 1 >= lanes) {
            if make < at {
                out.push(Piece::Make { start: make, end: at });
            }
            out.extend((0..run.len()).map(|g| {
                let start = at + g as u64 * n;
                Piece::Again { start, end: (start + n).min(end) }
            }));
            make = end;
        }
        at = end;
    }
    if make < range.end {
        out.push(Piece::Make { start: make, end: range.end });
    }
}

/// Owns a checked full payload or an open spill cursor, never an address
/// to look up a second time after the provider decision.
pub(crate) struct Preferred {
    key: u128,
    clock: TrackClock,
    hit: (Piece, History),
}

enum History {
    Memory(EncodedUnit),
    #[cfg(not(target_arch = "wasm32"))]
    File(Box<HistoryReader>),
}

/// The part of an output that a frame is in ([`Runs::next`]).
pub(crate) struct Part<'r> {
    pub start: u64,
    pub end: u64,
    /// A run to make starts here, a stream of its own.
    pub fresh: bool,
    /// WebM moves payloads out as each frame reaches its cluster. Keep
    /// packet slots in place for later batches from the same group.
    pub unit: Option<&'r mut EncodedUnit>,
    #[cfg(not(target_arch = "wasm32"))]
    file: Option<&'r mut HistoryReader>,
    #[cfg(not(target_arch = "wasm32"))]
    segment: Option<segment::Delivery<'r>>,
}

impl Part<'_> {
    pub fn replay(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        if self.file.is_some() || self.segment.is_some() {
            return true;
        }
        self.unit.is_some()
    }

    /// MP4 and MOV consume the whole part in decode order. Never replace a
    /// partial replay with newly encoded samples after a late failure.
    pub fn write_packets(&mut self, mut write: impl FnMut(u64, &EncodedPacket) -> crate::Result<()>) -> crate::Result<()> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(segment) = self.segment.take() {
            return segment.write(write);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(reader) = self.file.as_mut() {
            for i in 0..self.end - self.start {
                write(i, reader.packet().map_err(crate::io)?)?;
            }
            return Ok(());
        }
        let unit = self.unit.as_ref().ok_or_else(|| crate::io("missing cached movie samples"))?;
        for (i, packet) in unit.packets.iter().enumerate() {
            write(i as u64, packet)?;
        }
        Ok(())
    }
}

/// Goes through the pieces of an output: those that are kept, and between them the runs to make.
pub(crate) struct Runs<'s, 'c, 'a> {
    stream: Option<&'s Stream<'c, 'a>>,
    pieces: VecDeque<Piece>,
    /// Pieces read at once.
    ahead: usize,
    /// The first of `pieces`, read already.
    read: VecDeque<Option<EncodedUnit>>,
    now: Range<u64>,
    unit: Option<EncodedUnit>,
    #[cfg(not(target_arch = "wasm32"))]
    file: Option<Box<HistoryReader>>,
    #[cfg(not(target_arch = "wasm32"))]
    segment: Option<Box<segment::Segment>>,
    /// Frames of the run at `now` are still to make.
    making: bool,
}

impl<'s, 'c, 'a> Runs<'s, 'c, 'a> {
    pub fn new(stream: Option<&'s Stream<'c, 'a>>, total: u64, ahead: usize) -> Self {
        Self::planned(stream, total, ahead, None, None)
    }

    /// The initial encoder supplies the same clock used for the MP4 track
    /// edit. Never infer its reorder delay from the cached first packet.
    pub fn movie(stream: Option<&'s Stream<'c, 'a>>, total: u64, ahead: usize, step: i64, delay: i64) -> Self {
        Self::planned(stream, total, ahead, Some(TrackClock { step, delay }), None)
    }

    pub(crate) fn preferred(stream: &'s Stream<'c, 'a>, step: i64, delay: i64, ready: Preferred) -> Option<Self> {
        if !stream.whole || stream.key != ready.key || ready.clock.step != step || ready.clock.delay != delay || ready.hit.0.range() != (0..stream.total) {
            return None;
        }
        Some(Self::planned(Some(stream), stream.total, 1, Some(ready.clock), Some(ready.hit)))
    }

    fn planned(
        stream: Option<&'s Stream<'c, 'a>>,
        total: u64,
        ahead: usize,
        clock: Option<TrackClock>,
        ready: Option<(Piece, History)>,
    ) -> Self {
        let mut read = VecDeque::new();
        #[cfg(not(target_arch = "wasm32"))]
        let mut file = None;
        let make = || vec![Piece::Make { start: 0, end: total }];
        let pieces = match stream {
            Some(s) if s.whole => match ready.or_else(|| s.history(clock)) {
                Some((piece, unit)) => {
                    match unit {
                        History::Memory(unit) => read.push_back(Some(unit)),
                        #[cfg(not(target_arch = "wasm32"))]
                        History::File(cursor) => file = Some(cursor),
                    }
                    vec![piece]
                }
                None => make(),
            },
            Some(s) => s.pieces(),
            None => make(),
        }
        .into();
        Runs {
            stream,
            pieces,
            ahead: ahead.max(1),
            read,
            now: 0..0,
            unit: None,
            #[cfg(not(target_arch = "wasm32"))]
            file,
            #[cfg(not(target_arch = "wasm32"))]
            segment: None,
            making: false,
        }
    }

    /// Take groups that show what an earlier one of this output does from the cache too, where that
    /// is on. `lanes`: the groups encoded side by side.
    pub fn repeat(&mut self, lanes: usize) {
        if crate::switch::Exact::GroupRepeats.on() {
            self.plan_repeats(lanes);
        }
    }

    /// A replayed GOP creates a hole in disk history. Only independent
    /// foreground groups may reopen capture without carrying rate state.
    pub(crate) fn allows_local_splice(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.stream.is_some_and(|stream| stream.segment_spill() && stream.even.is_none() && stream.kept.idle.is_none())
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }

    fn plan_repeats(&mut self, lanes: usize) {
        let Some(stream) = self.stream else { return };
        let pieces = std::mem::take(&mut self.pieces).into();
        self.pieces = stream.cx.timed(crate::pipeline::Stage::Render, || stream.with_repeats(pieces, lanes)).into();
        let frames: u64 = self.pieces.iter().filter(|p| matches!(p, Piece::Again { .. })).map(|p| p.range().end - p.range().start).sum();
        if frames > 0 {
            stream.cx.plan_repeats(frames);
        }
    }

    fn uses_file(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.file.is_some() || self.segment.is_some()
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn finish_file(&mut self) -> crate::Result<()> {
        if self.segment.is_some() {
            return Err(crate::io("incomplete cached segment replay"));
        }
        if let Some(reader) = self.file.take() {
            let stream = self.stream.ok_or_else(|| crate::io("missing cached history"))?;
            let sources = reader.finish(stream.kept.cache).map_err(crate::io)?;
            stream.kept.replay_sources.set(sources).map_err(|_| crate::io("multiple cached video histories"))?;
            stream.reused(self.now.end - self.now.start);
        }
        Ok(())
    }

    /// The part frame `i` is in; `i` goes up. The frames of a kept one count as taken.
    pub fn next(&mut self, i: u64) -> Part<'_> {
        let mut fresh = false;
        if i >= self.now.end
            && let Some(piece) = self.pieces.pop_front()
        {
            self.now = piece.range();
            // Release the last group before a refill allocates the next.
            self.unit = None;
            if !self.uses_file() && !matches!(piece, Piece::Make { .. }) {
                self.unit = self.stream.and_then(|s| self.take(s, &piece));
            }
            fresh = self.unit.is_none() && !self.uses_file();
            let again = matches!(piece, Piece::Again { .. });
            // The earlier group was not kept, and those after it may not be either: make them all
            // in one run, preserving the next shot's encoder restart.
            if again && fresh {
                let limit = self.stream.and_then(|s| s.anchors.as_ref()?.next_cut(self.now.start)).unwrap_or(u64::MAX);
                while let Some(next) = self.pieces.pop_front_if(|p| p.range().end <= limit && !matches!(p, Piece::Kept { .. })) {
                    self.now.end = next.range().end;
                }
            }
            self.making = fresh;
            match (self.stream, fresh) {
                (Some(stream), true) => stream.begin(self.now.start),
                (Some(stream), false) if again => stream.cx.loaded_repeat(self.now.end - self.now.start),
                (Some(stream), false) if !self.uses_file() => stream.reused(self.now.end - self.now.start),
                _ => {}
            }
        }
        Part {
            start: self.now.start,
            end: self.now.end,
            fresh,
            unit: self.unit.as_mut(),
            #[cfg(not(target_arch = "wasm32"))]
            file: self.file.as_deref_mut(),
            #[cfg(not(target_arch = "wasm32"))]
            segment: match self.stream {
                Some(stream) if self.segment.is_some() => Some(segment::Delivery { slot: &mut self.segment, kept: stream.kept }),
                _ => None,
            },
        }
    }

    fn take(&mut self, stream: &Stream, piece: &Piece) -> Option<EncodedUnit> {
        let again = matches!(piece, Piece::Again { .. });
        // One refusal can collapse many future repeats into a single fresh
        // run. Only attribute the group that actually attempted the read.
        let miss = |stage| {
            if let Piece::Again { start, .. } = *piece {
                let _ = stream.cx.repeat_miss.set(GroupMiss { frame: start, stage });
            }
        };
        let piece = &match *piece {
            Piece::Again { start, end } => stream.again(start..end).map_err(miss).ok()?,
            piece => piece,
        };
        // Timeline ownership rules out direct spill, but a buffered group
        // still needs its action, source and packet checks before delivery.
        #[cfg(not(target_arch = "wasm32"))]
        if stream.independent() {
            let Some(read) = stream.group_read(*piece) else {
                miss(GroupMissStage::Admission);
                return None;
            };
            if again && read.bytes > MAX_PIECE as u64 {
                miss(GroupMissStage::BufferLimit);
                return None;
            }
            if read.bytes > MAX_PIECE as u64 && stream.segment_spill() {
                self.segment = Some(stream.segment(read)?);
                return None;
            }
            let unit = stream.buffered_group(read, again).map_err(miss).ok()?;
            if let Some(idle) = &stream.kept.idle {
                idle.replay(read.key);
            }
            return Some(unit);
        }
        if self.read.is_empty() {
            let next = self.pieces.iter().take_while(|p| matches!(p, Piece::Kept { .. })).take(self.ahead - 1);
            let batch = stream.schedule(std::iter::once(piece).chain(next).copied().map(Some));
            self.read = batch.into_par_iter().map(|r| stream.read(r?)).collect::<Vec<_>>().into();
        }
        let unit = self.read.pop_front().flatten();
        if unit.is_none() {
            miss(GroupMissStage::Read);
        }
        unit
    }

    /// Whether the run being made ends before frame `i`, told once. One that ends with an IDR
    /// picture alone goes on through the kept piece after it ([`Stream::ends_alone`]).
    pub fn ended(&mut self, i: u64) -> bool {
        if !self.making || i < self.now.end {
            return false;
        }
        if self.stream.is_some_and(|s| s.ends_alone(self.now.end))
            && let Some(piece) = self.pieces.pop_front()
        {
            self.read.pop_front();
            self.now.end = piece.range().end;
            return false;
        }
        self.making = false;
        true
    }
}
