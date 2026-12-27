//! Replay independent groups from the same sealed handle that proved their
//! dependencies. Keep each source snapshot until the job commits, even if
//! another export replaces the cache entry under the same picture address.

use effectcraft_project::render_queue::GroupMissStage;

use super::{EncodedPacket, EncodedUnit, HistoryReader, Kept, MAX_FILE, MAX_PIECE, Ordering, Piece, Read, Sources, Stream, TrackClock, lock};

mod hold;

/// Charge retained entries and paths for both replay modes. Bound the
/// number of snapshots separately.
const LIST_BUDGET: u64 = 16 << 20;
const MAX_SNAPSHOTS: usize = 1 << 16;
const MAX_GROUP_HINTS: usize = 4096;

#[derive(Default)]
pub(super) struct Proofs {
    hold: hold::Slot,
    snapshots: Vec<Sources>,
    by_group: std::collections::HashMap<u128, usize>,
    originals: std::collections::HashMap<u128, effectcraft_render::disk_cache::EntryFiles>,
    charged: u64,
}

impl Proofs {
    /// Bound original stamps as well as reloaded ones. Without a record
    /// the repeat is an ordinary cache miss, even if a write succeeded.
    pub(super) fn remember(&mut self, key: u128, files: effectcraft_render::disk_cache::EntryFiles, started: std::time::SystemTime) {
        // The reader compares the entire original list. Never let two
        // equally weak records authorize a same-job group or sequence file.
        if !files.settled_before(started) {
            return;
        }
        let bytes = files.files().iter().map(|file| (std::mem::size_of_val(file) + file.path.len()) as u64).sum::<u64>();
        if bytes <= LIST_BUDGET - self.charged && self.originals.len() < MAX_SNAPSHOTS && self.originals.try_reserve(1).is_ok() {
            self.charged += bytes;
            self.originals.insert(key, files);
        }
    }

    pub(super) fn remembers(&self, key: u128) -> bool {
        self.originals.contains_key(&key)
    }

    fn reserve(&mut self, bytes: u64) -> bool {
        self.snapshots.len() < MAX_SNAPSHOTS && bytes <= LIST_BUDGET - self.charged && self.snapshots.try_reserve(1).is_ok()
    }

    // Alternate shots often revisit the same footage. Bound comparisons
    // even on a timeline with a different source for every group.
    fn recent(&self, sources: &Sources) -> Option<usize> {
        self.snapshots.iter().enumerate().rev().take(8).find_map(|(i, saved)| (saved == sources).then_some(i))
    }

    // A rotation of nine shots can miss the recent window on every visit.
    // The address only suggests one older candidate. Even a replacement
    // under the same key must match every stamp and both generations.
    fn known_group(&self, key: u128, sources: &Sources) -> Option<usize> {
        self.recent(sources).or_else(|| self.by_group.get(&key).copied().filter(|&i| self.snapshots.get(i) == Some(sources)))
    }

    fn can_retain(&mut self, key: u128, sources: &Sources) -> bool {
        self.known_group(key, sources).is_some() || self.reserve(sources.list_bytes() as u64)
    }

    fn retain_group(&mut self, key: u128, sources: Sources) -> Option<usize> {
        if let Some(index) = self.known_group(key, &sources) {
            return Some(index);
        }
        let index = self.push(sources)?;
        // At most one hint per new snapshot. Failure to index it leaves
        // the original proof and the recent-window fallback intact.
        if let Some(saved) = self.by_group.get_mut(&key) {
            *saved = index;
        } else if self.by_group.len() < MAX_GROUP_HINTS && self.by_group.try_reserve(1).is_ok() {
            self.by_group.insert(key, index);
        }
        Some(index)
    }

    /// Parallel readers must book their proof before releasing the packets.
    /// The returned index stays valid until publication. A held sequence
    /// rechecks this exact list even if the cache overwrites its entry.
    pub(super) fn retain(&mut self, sources: Sources) -> Option<usize> {
        // Even different pictures can depend on the same footage. Compare
        // every stamp and both generations, never just a path or cache key.
        self.recent(&sources).or_else(|| self.push(sources))
    }

    fn push(&mut self, sources: Sources) -> Option<usize> {
        let bytes = sources.list_bytes() as u64;
        if !self.reserve(bytes) {
            return None;
        }
        self.charged += bytes;
        let index = self.snapshots.len();
        self.snapshots.push(sources);
        Some(index)
    }

    pub(super) fn unchanged(&self, index: usize, cache: &super::DiskCache) -> bool {
        self.snapshots.get(index).is_some_and(|sources| sources.unchanged(cache))
    }

    pub(super) fn valid(&self, cache: &super::DiskCache) -> bool {
        Sources::all_unchanged(&self.snapshots, cache)
    }
}

pub(super) struct Segment {
    key: u128,
    cursor: HistoryReader,
    count: usize,
    per_frame: usize,
}

/// Every group must fill its own display interval under the *same* track
/// edit. Inferring the delay from each IDR could hide a one-picture gap or
/// overlap at a fresh/replayed seam, even with a perfect local permutation.
enum Order {
    Coded,
    Shown { clock: TrackClock, seen: Vec<bool>, taken: usize },
}

impl Order {
    fn new(even: Option<TrackClock>, pictures: usize) -> Option<Self> {
        let Some(clock) = even else { return Some(Self::Coded) };
        if clock.step <= 0 || (clock.delay != 0 && clock.delay != clock.step) {
            return None;
        }
        let mut seen = Vec::new();
        seen.try_reserve_exact(pictures).ok()?;
        seen.resize(pictures, false);
        Some(Self::Shown { clock, seen, taken: 0 })
    }

    fn takes(&mut self, i: usize, offset: i32, after: u32) -> bool {
        let Self::Shown { clock, seen, taken } = self else {
            return offset == 0 && after as usize == i + 1;
        };
        let offset = i64::from(offset);
        let after = after as usize;
        if offset < 0 || (i == 0 && offset != clock.delay) || after < *taken || !(i + 1..=seen.len()).contains(&after) {
            return false;
        }
        *taken = after;
        let moved = offset - clock.delay;
        if moved % clock.step != 0 {
            return false;
        }
        // A future reference picture can be coded early, but cannot be
        // emitted before its input has reached the encoder.
        let place = usize::try_from(i as i64 + moved / clock.step).ok().filter(|&at| at < after).and_then(|at| seen.get_mut(at));
        place.is_some_and(|seen| !std::mem::replace(seen, true))
    }
}

/// The two records share a sync flag at capture. Check the actual profile-0
/// payloads too, so a seek never starts either decoder on a reference to
/// the previous group. Match the writer's shown inter refreshing LAST and
/// its single-byte display-LAST hold only after the opening key pair.
fn vp9_pair_sample(packet: &EncodedPacket) -> bool {
    match packet.data.as_slice() {
        [0x82, 0x49, 0x83, 0x42, _, ..] => packet.key,
        [0x87, 0x01, _, ..] | [0x88] => !packet.key,
        _ => false,
    }
}

impl Stream<'_, '_> {
    /// Validate the entire rate history before the first mux batch. A bad
    /// tail must restart the encoder at zero, even if its first GOP is valid.
    pub(super) fn preflight_movie(&self, clock: Option<TrackClock>, timings: impl ExactSizeIterator<Item = (bool, i32, u32)>) -> Option<()> {
        let pictures = usize::try_from(self.total).ok()?;
        if !self.whole || timings.len() != pictures.checked_mul(self.per_frame)? {
            return None;
        }
        if let super::Grid::Every(interval) = self.grid {
            // Count inputs from the movie origin across every sync point.
            // VP9 color and alpha must agree on the same picture and cut.
            let mut order = Order::Coded;
            for (i, (sync, offset, after)) in timings.enumerate() {
                let picture = i / self.per_frame;
                if sync != (picture as u64).is_multiple_of(interval) || !order.takes(picture, offset, after) {
                    return None;
                }
            }
            return Some(());
        }
        // Continuous AVC may cut early, emit several samples together and
        // flush delayed pictures after the last input.
        let super::Grid::Cuts(interval) = self.grid else { return None };
        if interval == 0 || self.per_frame != 1 {
            return None;
        }
        let clock = clock?;
        let mut order = Order::new(Some(clock), pictures)?;
        let mut flushing = false;
        // An early cut restarts the interval. A missing key can leave a
        // perfect display permutation but no seek point within that bound.
        let mut sync_due = 0;
        for (i, (sync, offset, after)) in timings.enumerate() {
            // A complete permutation can still straddle a seek point.
            // With at most one frame of delay, a sync occupying its own
            // slot prevents every later picture from crossing that cut.
            if sync {
                if i64::from(offset) != clock.delay {
                    return None;
                }
                sync_due = (i as u64).checked_add(interval)?;
            } else if i as u64 >= sync_due {
                return None;
            }
            let taken = if after == u32::MAX {
                flushing = true;
                u32::try_from(self.total).ok()?
            } else {
                if flushing {
                    return None;
                }
                after
            };
            if !order.takes(i, offset, taken) {
                return None;
            }
        }
        Some(())
    }

    /// No positive planner result is authority to replay. Effects can observe
    /// LUT stamps in the frame walk itself, including inside nested comps.
    pub(super) fn group_read(&self, piece: Piece) -> Option<Read> {
        let Piece::Kept { start, end, key } = piece else { return None };
        let frames = end.checked_sub(start)?;
        if !self.independent() || self.capture_frames(start)? != frames || !self.cx.sound() || !self.kept.replay_valid_revision() {
            return None;
        }
        let plan = self.keys.get()?;
        if self.cx.choice()?.renderer != plan.on {
            return None;
        }
        if self.group_key(start..end, plan)? != key {
            return None;
        }
        let packets = usize::try_from(frames).ok()?.checked_mul(self.per_frame)?;
        let bytes = self.kept.cache.encoded_bytes(key)?;
        (bytes <= MAX_FILE || self.segment_spill()).then_some(Read { key, bytes, packets })
    }

    /// Both replay routes must fit the same track edit before the first sample.
    fn preflight_group(&self, timings: impl ExactSizeIterator<Item = (bool, i32, u32)>) -> Option<()> {
        let mut order = Order::new(self.even, timings.len() / self.per_frame)?;
        for (i, (sync, offset, after)) in timings.enumerate() {
            let picture = i / self.per_frame;
            if sync != (picture == 0) || !order.takes(picture, offset, after) {
                return None;
            }
        }
        Some(())
    }

    /// All samples are owned before submission, so validate them in one pass.
    pub(super) fn buffered_group(&self, read: Read, repeated: bool) -> Result<EncodedUnit, GroupMissStage> {
        if self.segment_spill() && self.even.is_none() && self.kept.idle.is_none() && self.keys.get().is_some_and(|keys| keys.frames.stable_inputs()) {
            return hold::read(self, read, repeated);
        }
        self.buffered_group_with_proof(read, repeated).map(|(unit, _)| unit)
    }

    /// A sequence keeping the bytes across callbacks must recheck the
    /// evidence from this exact read, even after the disk entry is replaced.
    pub(super) fn buffered_group_with_proof(&self, read: Read, repeated: bool) -> Result<(EncodedUnit, usize), GroupMissStage> {
        let cache = self.kept.cache;
        let generation = cache.drop_generation();
        if cache.is_dropping() {
            return Err(GroupMissStage::CacheChanged);
        }
        let (unit, sources) = cache.read_group(read.key, read.bytes, read.packets, MAX_PIECE, self.cx.job.options.stop).ok_or(GroupMissStage::Read)?;
        self.preflight_group(unit.packets.iter().map(|p| (p.key, p.offset, p.after))).ok_or(GroupMissStage::PacketTiming)?;
        // VP9 with alpha is the only paired format and never streams a spill.
        if self.per_frame == 2 && !unit.packets.iter().all(vp9_pair_sample) {
            return Err(GroupMissStage::PacketTiming);
        }
        if cache.drop_generation() != generation || cache.is_dropping() || !self.kept.replay_valid_revision() {
            return Err(GroupMissStage::CacheChanged);
        }
        let mut proofs = lock(&self.kept.segments);
        if repeated && !sources.matches_files(proofs.originals.get(&read.key).ok_or(GroupMissStage::OriginalMissing)?) {
            return Err(GroupMissStage::SourcesDiffer);
        }
        let proof = proofs.retain_group(read.key, sources).ok_or(GroupMissStage::ProofBudget)?;
        Ok((unit, proof))
    }

    pub(super) fn segment(&self, Read { key, bytes, packets: count }: Read) -> Option<Box<Segment>> {
        let cache = self.kept.cache;
        // Avoid retaining snapshots of in-flight drop lists for every group.
        let generation = cache.drop_generation();
        if cache.is_dropping() {
            return None;
        }
        let cursor = cache.open_history(key, bytes, count, self.cx.job.options.stop)?;
        if cache.drop_generation() != generation || cache.is_dropping() || !self.kept.replay_valid_revision() {
            return None;
        }
        if bytes > MAX_PIECE as u64 && self.segment_spill() && !cursor.settled_before(self.kept.started) {
            return None;
        }
        // Even oversized groups can fall back before submitting a prefix.
        self.preflight_group(cursor.timings())?;
        // The open cursor already owns its bounded list. Only charge a new
        // snapshot, and recheck admission after the last packet.
        if !lock(&self.kept.segments).can_retain(key, cursor.source_snapshot()) {
            return None;
        }
        Some(Box::new(Segment { key, cursor, count, per_frame: self.per_frame }))
    }
}

impl Segment {
    /// Direct MP4 replay has already committed to this group. Propagate any
    /// read, dependency or mux failure to the staged export without retry.
    fn consume(mut self, kept: &Kept, mut write: impl FnMut(u64, &EncodedPacket) -> crate::Result<()>) -> crate::Result<()> {
        for i in 0..self.count {
            let p = self.cursor.packet().map_err(crate::io)?;
            write(i as u64, p)?;
        }
        let sources = self.cursor.finish(kept.cache).map_err(crate::io)?;
        if !kept.replay_valid_revision() {
            return Err(crate::io("cached segment revision changed during replay"));
        }
        lock(&kept.segments).retain_group(self.key, sources).ok_or_else(|| crate::io("cached segment source proof exceeded its budget"))?;
        Ok(())
    }
}

/// The MP4 writer probes frame zero before creating tracks, then asks for
/// that same part again. Only write_packets consumes its open cursor.
pub(super) struct Delivery<'a> {
    pub(super) slot: &'a mut Option<Box<Segment>>,
    pub(super) kept: &'a Kept<'a>,
}

impl Delivery<'_> {
    pub(super) fn write(self, write: impl FnMut(u64, &EncodedPacket) -> crate::Result<()>) -> crate::Result<()> {
        let segment = self.slot.take().ok_or_else(|| crate::io("missing cached segment"))?;
        let frames = segment.count / segment.per_frame;
        segment.consume(self.kept, write)?;
        self.kept.reused.fetch_add(frames as u64, Ordering::Relaxed);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use effectcraft_project::render_queue::{OutputFormat, OutputModule, RateControlMode, RenderSettings};
    use effectcraft_project::{Comp, ItemKind, Project};
    use effectcraft_render::disk_cache::DiskCache;
    use effectcraft_render::reads::{FileStamp, ReadFile, ReadFiles};
    use effectcraft_time::{FrameRate, Tick};

    use super::*;
    use crate::kept::{RepeatFile, Runs, StreamPlan, history};
    use crate::{Cx, Job, JobOptions};

    #[test]
    fn reordered_samples_must_fill_their_group_exactly() {
        // Shown as I P B B, each two units long, behind a delay of one frame.
        let group = |offsets: [i32; 4]| {
            let mut order = Order::new(Some(TrackClock { step: 2, delay: 2 }), 4).unwrap();
            offsets.into_iter().enumerate().all(|(i, offset)| order.takes(i, offset, 4))
        };
        assert!(group([2, 6, 0, 0]));
        assert!(group([2, 2, 2, 2]));
        for bad in [[0; 4], [2, 6, 0, 2], [2, 8, 0, 0], [4, 8, 2, 2], [2, 5, 0, 0], [2, 6, 0, -2]] {
            assert!(!group(bad), "{bad:?}");
        }
    }

    #[test]
    fn a_tail_must_share_the_tracks_edit_and_audio_cannot_go_backwards() {
        for delay in [0, 1001] {
            let clock = Some(TrackClock { step: 1001, delay });
            assert!(Order::new(clock, 1).unwrap().takes(0, delay as i32, 1));
            assert!(!Order::new(clock, 1).unwrap().takes(0, 1001 - delay as i32, 1));
        }
        let mut order = Order::new(Some(TrackClock { step: 1, delay: 1 }), 3).unwrap();
        assert!(order.takes(0, 1, 3));
        assert!(!order.takes(1, 1, 2));

        let mut order = Order::new(Some(TrackClock { step: 1, delay: 1 }), 4).unwrap();
        assert!(order.takes(0, 1, 1));
        // The second coded picture occupies display slot three, but only
        // three pictures have been submitted. Its input is still missing.
        assert!(!order.takes(1, 3, 3));
    }

    // Original synthetic packets exercise the cache and mux boundary only.
    // The export integration tests cover the software codecs and decoding.
    fn with_stream(test: impl FnOnce(&Stream<'_, '_>, &str)) {
        with_frames(5, test);
    }

    fn with_frames(total: u64, test: impl FnOnce(&Stream<'_, '_>, &str)) {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("input");
        fs::write(&source, b"original").unwrap();
        let cache = DiskCache::open(dir.path().join("cache"), 1 << 24).unwrap();
        let mut project = Project::default();
        let comp = Comp::new(16, 16, FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let id = project.add_item("Comp", effectcraft_color::Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let mut output = OutputModule::for_format(OutputFormat::Hevc);
        output.codec.rate_control = RateControlMode::Quality;
        output.keyframe_interval = 3;
        let job = Job {
            project: &project,
            footage: &effectcraft_render::NoFootage,
            expr: None,
            accel: None,
            comp: id,
            settings: &RenderSettings::default(),
            output: &output,
            path: "out.mp4",
            sink: None,
            nested_switches: true,
            options: JobOptions { strict_footage: true, kept: Some(&cache), ..Default::default() },
        };
        let cx = Cx::new(&job);
        let stream = Stream::new(&cx, cx.comp().unwrap(), StreamPlan::mp4(&output, 3, total), || "test".into()).unwrap();
        test(&stream, source.to_str().unwrap());
    }

    fn capture(stream: &Stream, interior: Option<ReadFiles>) {
        stream.begin(0);
        for k in [0, 2, 3, 4] {
            stream.kept.note(k, ReadFiles::default());
        }
        if let Some(files) = interior {
            stream.kept.note(1, files);
        }
        for k in 0..5 {
            stream.add(&[k as u8 + 1], None, k == 0 || k == 3, 0, k + 1);
        }
        stream.finish();
        stream.kept.cache.flush();
    }

    #[test]
    fn off_grid_repeats_keep_the_shot_boundary_even_when_the_original_is_lost() {
        for known in [true, false] {
            with_frames(13, |original, _| {
                let cx = original.cx;
                let mut stream = Stream::new(cx, cx.comp().unwrap(), StreamPlan::mp4(cx.output, 3, 13), || "test".into()).unwrap();
                stream.anchors = Some(crate::kept::anchors::Anchors::for_test(vec![0, 2, 10, 13]));
                let mut runs = Runs::new(Some(&stream), 13, 1);
                // The short opening shot matches the tail at 8, never the
                // three-picture groups at 2, 5 and 10.
                runs.plan_repeats(1);
                for (start, end) in [(0, 2), (2, 5)] {
                    let part = runs.next(start);
                    assert!(part.fresh);
                    assert_eq!((part.start, part.end), (start, end));
                    for k in start..end {
                        if known || k != 3 {
                            stream.kept.note(k, ReadFiles::default());
                        }
                        stream.add(&[k as u8 + 1], None, k == start, 0, k + 1);
                    }
                    assert!(runs.ended(end));
                    stream.finish();
                }
                stream.kept.cache.flush();
                if known {
                    for (start, expected) in [(5, vec![3, 4, 5]), (8, vec![1, 2]), (10, vec![3, 4, 5])] {
                        let mut bytes = Vec::new();
                        let mut part = runs.next(start);
                        assert_eq!((part.start, part.end), (start, start + expected.len() as u64));
                        part.write_packets(|_, packet| {
                            bytes.extend_from_slice(&packet.data);
                            Ok(())
                        })
                        .unwrap();
                        assert_eq!(bytes, expected);
                    }
                } else {
                    let miss = runs.next(5);
                    assert!(miss.fresh);
                    assert_eq!((miss.start, miss.end), (5, 10));
                    assert!(runs.ended(10));
                    let last = runs.next(10);
                    assert!(last.fresh);
                    assert_eq!((last.start, last.end), (10, 13));
                }
            });
        }
    }

    /// Groups of three frames that all show the same picture. Only the first is made, unless
    /// what it was drawn from is not known: then all of them are, in one run.
    #[test]
    fn a_group_shown_again_is_read_back_and_a_lost_one_rejoins_the_rest() {
        for known in [true, false] {
            with_frames(9, |stream, _| {
                let mut runs = Runs::new(Some(stream), 9, 1);
                runs.plan_repeats(1);
                let first = runs.next(0);
                assert!(first.fresh);
                assert_eq!((first.start, first.end), (0, 3));
                for k in 0..3 {
                    if known || k != 1 {
                        stream.kept.note(k, ReadFiles::default());
                    }
                    stream.add(&[k as u8 + 1], None, k == 0, 0, k + 1);
                }
                assert!(runs.ended(3));
                stream.finish();
                // (not flushed: the reader waits for the writer)
                if !known {
                    let rest = runs.next(3);
                    assert!(rest.fresh);
                    assert_eq!((rest.start, rest.end), (3, 9));
                    let receipt = stream.cx.timing(0.0, 3);
                    assert!(receipt.encoder.contains("planned 6 frames, loaded 0"));
                    let groups = receipt.group_repeats.unwrap();
                    assert!(groups.loaded_frames < groups.planned_frames);
                    assert_eq!(groups.first_miss.unwrap().frame, rest.start);
                    assert!(receipt.packet_replay.is_none());
                    return;
                }
                for start in [3, 6] {
                    let mut bytes = Vec::new();
                    runs.next(start)
                        .write_packets(|_, packet| {
                            bytes.extend_from_slice(&packet.data);
                            Ok(())
                        })
                        .unwrap();
                    assert_eq!(bytes, [1, 2, 3]);
                }
                let receipt = stream.cx.timing(0.0, 9);
                let groups = receipt.group_repeats.unwrap();
                assert_eq!(groups.planned_frames, groups.loaded_frames);
                assert!(groups.first_miss.is_none());
                let label = receipt.encoder;
                assert!(label.contains("planned 6 frames, loaded 6"), "{label}");
                assert!(!label.contains("muxed"), "{label}");
                assert_eq!(stream.kept.reused.load(Ordering::Relaxed), 0, "nothing came from an earlier export");
                assert!(stream.kept.replay_valid());
            });
        }
    }

    #[test]
    fn same_length_and_restored_mtime_cannot_authorize_a_same_job_group() {
        with_frames(6, |stream, source| {
            let mut runs = Runs::new(Some(stream), 6, 1);
            runs.plan_repeats(1);
            assert_eq!(runs.next(0).end, 3);
            let stamp = FileStamp::native(source).unwrap();
            let modified = fs::metadata(source).unwrap().modified().unwrap();
            let files: ReadFiles = [ReadFile::new(source, stamp)].into_iter().collect();
            // Exercise the unsupported-identity case on Unix runners too.
            // This is the native list before adding change time and file number.
            let weak = effectcraft_render::disk_cache::EntryFiles::of(&files, None).unwrap();
            for k in 0..3 {
                stream.kept.note(k, files.clone());
                stream.add(&[k as u8 + 1], None, k == 0, 0, k + 1);
            }
            assert!(runs.ended(3));
            stream.finish();
            stream.kept.cache.flush();
            let key = *lock(&stream.kept.done).iter().next().unwrap();
            assert!(stream.kept.cache.holds_encoded(key));
            assert_eq!(stream.kept.repeatable(key), cfg!(unix));

            let other = format!("{source}.new");
            fs::write(&other, b"replaced").unwrap();
            fs::File::options().write(true).open(&other).unwrap().set_modified(modified).unwrap();
            fs::rename(other, source).unwrap();
            assert!(weak.unchanged(None), "the old weak stamp still matches");
            let mut proofs = Proofs::default();
            proofs.remember(key, weak, stream.kept.started);
            assert!(!proofs.remembers(key));
            assert!(runs.next(3).fresh);
            assert!(stream.cx.timing(0.0, 3).encoder.contains("planned 3 frames, loaded 0"));
        });
    }

    #[test]
    fn a_replacement_with_different_dependencies_cannot_supply_a_repeat() {
        with_frames(6, |stream, source| {
            let mut runs = Runs::new(Some(stream), 6, 1);
            runs.plan_repeats(1);
            assert_eq!(runs.next(0).end, 3);
            for k in 0..3 {
                let file = ReadFile::new(source, FileStamp::native(source).unwrap());
                stream.kept.note(k, [file].into_iter().collect());
                stream.add(&[k as u8 + 1], None, k == 0, 0, k + 1);
            }
            assert!(runs.ended(3));
            stream.finish();
            let cache = stream.kept.cache;
            cache.flush();
            let key = *lock(&stream.kept.done).iter().next().unwrap();
            let unit = cache.get_encoded(key).unwrap();
            assert!(cache.put_encoded(key, unit, &ReadFiles::default(), cache.drop_generation(), std::time::SystemTime::now()));
            cache.flush();
            assert!(cache.holds_encoded(key));
            assert!(runs.next(3).fresh);
            let receipt = stream.cx.timing(0.0, 3);
            assert!(receipt.encoder.contains("planned 3 frames, loaded 0"));
            // Without native change identity, replay refuses the original
            // before it can compare the replacement's dependencies.
            let expected = if cfg!(unix) { GroupMissStage::SourcesDiffer } else { GroupMissStage::OriginalMissing };
            assert_eq!(receipt.group_repeats.unwrap().first_miss.unwrap().stage, expected);
        });
    }

    #[test]
    fn held_bytes_cannot_outlive_a_missing_or_external_read_record() {
        with_stream(|stream, source| {
            let kept = stream.kept;
            assert!(!kept.self_contained(0));
            kept.note(0, ReadFiles::default());
            assert!(kept.self_contained(0));
            let file = ReadFile::new(source, FileStamp::native(source).unwrap());
            kept.note(0, [file].into_iter().collect());
            assert!(!kept.self_contained(0));
            let mut unknown = ReadFiles::default();
            unknown.mark_unkeyed();
            kept.note(0, unknown);
            assert!(!kept.self_contained(0));
        });
    }

    #[test]
    fn first_export_loads_one_verified_file_across_repeat_windows_and_keeps_holes() {
        with_frames(25, |original, _| {
            let cache = original.kept.cache;
            let output = OutputModule::for_format(OutputFormat::PngSequence);
            let job = Job { output: &output, options: JobOptions { strict_footage: true, kept: Some(cache), ..Default::default() }, ..*original.cx.job };
            let cx = Cx::new(&job);
            let mut stream = Stream::new(&cx, cx.comp().unwrap(), StreamPlan::independent(25), || "test".into()).unwrap();
            stream.sequence_generation = Some(cache.drop_generation());
            stream.kept.note(0, ReadFiles::default());
            stream.put_file(&[0], &[7, 8]);
            cache.flush();

            let earlier = Default::default();
            let mut replay = RepeatFile::default();
            let before = cache.stats().hits;
            for start in (1..25).step_by(3) {
                let frames = [start, start + 1, start + 2];
                let mut recent = stream.recent_files(&frames, &earlier);
                // No capture for the middle destination. It must still be
                // rendered even when both its neighbours have identical bytes.
                recent.remove(&frames[1]);
                let files = replay.batch(&stream, &frames, &earlier, &recent).unwrap();
                assert_eq!(files, [Some(&[7, 8][..]), None, Some(&[7, 8][..])]);
            }
            assert_eq!(cache.stats().hits - before, 1);
            let recent = stream.recent_files(&[24], &earlier);
            let _ = cache.clear();
            assert!(replay.batch(&stream, &[24], &earlier, &recent).is_none());
            assert!(!stream.kept.replay_valid());
        });
    }

    #[test]
    fn a_first_export_can_revisit_a_file_but_cannot_adopt_another_exports_sources() {
        with_stream(|original, source| {
            let cache = original.kept.cache;
            let output = OutputModule::for_format(OutputFormat::PngSequence);
            let job = Job { output: &output, options: JobOptions { strict_footage: true, kept: Some(cache), ..Default::default() }, ..*original.cx.job };
            let cx = Cx::new(&job);
            let mut stream = Stream::new(&cx, cx.comp().unwrap(), StreamPlan::independent(5), || "test".into()).unwrap();
            stream.sequence_generation = Some(cache.drop_generation());
            let file = ReadFile::new(source, FileStamp::native(source).unwrap());
            stream.kept.note(0, [file].into_iter().collect());
            stream.put_file(&[0], &[7, 8]);
            cache.flush();
            let recent = stream.recent_files(&[2, 4], &Default::default());
            let warm = stream.pieces();
            let Piece::Kept { key, .. } = warm[2] else { panic!() };
            let probe = |repeated| {
                let read = stream.schedule(std::iter::once(Some(warm[4]))).pop().flatten()?;
                stream.read_file(read, repeated)
            };
            let mut replacement = if cfg!(unix) {
                assert_eq!((recent[&2], recent[&4]), (warm[2], warm[4]));
                probe(true).unwrap()
            } else {
                // Even a scheduled prior-export read cannot bypass the
                // same-job proof requirement on a weak filesystem.
                assert!(recent.is_empty());
                assert!(probe(true).is_none());
                probe(false).unwrap()
            };
            let mut replay = RepeatFile::default();
            let earlier = Default::default();
            if cfg!(unix) {
                assert_eq!(replay.batch(&stream, &[2], &earlier, &recent).unwrap(), [Some(&[7, 8][..])]);
            }
            assert_eq!(replacement.packets[0].data, [7, 8]);
            replacement.packets[0].data[0] ^= 1;
            assert!(cache.put_encoded(key, replacement, &ReadFiles::default(), cache.drop_generation(), std::time::SystemTime::now()));
            cache.flush();
            assert!(cache.holds_encoded(key));
            assert!(probe(true).is_none());
            if cfg!(unix) {
                // A new reader must reject the replacement. The old reader
                // still owns the original pixels and their original evidence.
                assert!(RepeatFile::default().batch(&stream, &[4], &earlier, &recent).is_none());
                assert_eq!(replay.batch(&stream, &[4], &earlier, &recent).unwrap(), [Some(&[7, 8][..])]);
            }
            assert!(stream.kept.replay_valid());
            cache.drop_files([source]);
            assert!(replay.batch(&stream, &[4], &earlier, &recent).is_none());
            assert!(!stream.can_repeat_files());
            assert!(!stream.kept.replay_valid(), "the first hit must keep its own evidence");
        });
    }

    #[test]
    fn repeats_are_set_apart_only_where_no_round_of_groups_is_added() {
        let rounds = |pieces: &[Piece], lanes: u64| -> u64 {
            pieces.iter().filter(|p| matches!(p, Piece::Make { .. })).map(|p| (p.range().end - p.range().start).div_ceil(2).div_ceil(lanes)).sum()
        };
        for groups in 1..=9u32 {
            // The last group is one frame short.
            let total = u64::from(groups) * 2 - 1;
            for bits in 0..1u32 << groups {
                let again: Vec<bool> = (0..groups).map(|g| (bits >> g) & 1 == 1).collect();
                for lanes in 1..=5 {
                    let mut pieces = Vec::new();
                    super::super::cut_repeats(0..total, 2, &again, lanes, &mut pieces);
                    let mut at = 0;
                    for piece in &pieces {
                        assert_eq!(piece.range().start, at);
                        at = piece.range().end;
                        if let Piece::Again { start, .. } = piece {
                            assert!(again[*start as usize / 2], "a new group was left out");
                        }
                    }
                    assert_eq!(at, total);
                    assert!(rounds(&pieces, lanes as u64) <= rounds(&[Piece::Make { start: 0, end: total }], lanes as u64), "{again:?} on {lanes}");
                }
            }
        }
    }

    #[test]
    fn retained_av1_holds_cannot_supply_an_ordinary_export() {
        use effectcraft_project::render_queue::{CodecProfile, WebmVideoCodec};

        for format in [OutputFormat::Av1, OutputFormat::WebM] {
            with_stream(|original, _| {
                let mut output = OutputModule::for_format(format);
                output.webm_codec = WebmVideoCodec::Av1;
                output.codec.profile = CodecProfile::Main;
                output.codec.rate_control = RateControlMode::Quality;
                output.keyframe_interval = 3;
                let job = Job {
                    output: &output,
                    options: JobOptions { strict_footage: true, kept: Some(original.kept.cache), ..Default::default() },
                    ..*original.cx.job
                };
                let plan = StreamPlan::closed(output.codec.rate_control, 3, 5);
                let retry = |enabled: bool, seed| {
                    let mut cx = Cx::new(&job);
                    cx.av1_displays = enabled.then(Default::default);
                    let stream = Stream::new(&cx, cx.comp().unwrap(), plan, || "same sequence header".into()).unwrap();
                    if seed {
                        capture(&stream, Some(ReadFiles::default()));
                    }
                    let mut runs = Runs::new(Some(&stream), 5, 1);
                    runs.next(0).replay()
                };
                assert!(retry(true, true));
                assert!(!retry(false, false));
                assert!(retry(true, false));
            });
        }
    }

    #[test]
    fn retry_at_a_mux_failure_replays_only_a_complete_group_without_the_next_keyframe() {
        for submitted in [2, 3] {
            with_stream(|stream, _| {
                stream.begin(0);
                for k in 0..submitted {
                    stream.kept.note(k, ReadFiles::default());
                    stream.add(&[k as u8 + 1], None, k == 0, 0, k + 1);
                }
                // The mux failed before another packet or an encoder flush.
                stream.kept.cache.flush();
                let mut retry = Runs::new(Some(stream), 5, 1);
                let mut first = retry.next(0);
                if submitted < 3 {
                    assert!(first.fresh);
                    return;
                }
                let mut received = Vec::new();
                first
                    .write_packets(|_, packet| {
                        received.extend_from_slice(&packet.data);
                        Ok(())
                    })
                    .unwrap();
                assert_eq!(received, [1, 2, 3]);
                assert!(retry.next(3).fresh);
            });
        }
    }

    #[test]
    fn an_unknown_interior_frame_retires_just_its_group() {
        let mut unkeyed = ReadFiles::default();
        unkeyed.mark_unkeyed();
        for files in [None, Some(unkeyed)] {
            with_stream(|stream, _| {
                capture(stream, files);
                let mut runs = Runs::new(Some(stream), 5, 1);
                assert!(runs.next(0).fresh);
                assert!(runs.ended(3));
                let mut tail = runs.next(3);
                let mut bytes = Vec::new();
                tail.write_packets(|_, packet| {
                    bytes.extend_from_slice(&packet.data);
                    Ok(())
                })
                .unwrap();
                assert_eq!(bytes, [4, 5]);
            });
        }
    }

    #[test]
    fn an_independent_file_rechecks_a_lut_seen_only_during_key_planning() {
        use effectcraft_keyframe::Value;
        use effectcraft_project::{LayerSource, build};

        with_stream(|original, source| {
            let mut project = original.cx.job.project.clone();
            let id = original.cx.job.comp;
            let comp = project.comp(id).unwrap().clone();
            let mut layer = build::layer(&mut project, &comp, "Grade", LayerSource::Null, (16, 16), None);
            let spec = effectcraft_effects::find("ec.utility.applylut").unwrap();
            let mut lut = effectcraft_effects::instantiate(spec, &mut build::Ids(&mut project.next_id), spec.name, [16.0, 16.0]);
            lut.prop_mut("lut").unwrap().value = Value::Str(source.into());
            layer.props.sub_mut("effects").unwrap().children.push(lut.into());
            project.comp_mut(id).unwrap().layers.push(layer);
            let output = OutputModule::for_format(OutputFormat::PngSequence);
            let job = Job {
                project: &project,
                output: &output,
                options: JobOptions { strict_footage: true, kept: Some(original.kept.cache), ..Default::default() },
                ..*original.cx.job
            };
            let cx = Cx::new(&job);
            let stream = Stream::new(&cx, cx.comp().unwrap(), StreamPlan::independent(1), || "test".into()).unwrap();
            // A null's effect contributes to the key, but no pixels read it.
            stream.kept.note(0, ReadFiles::default());
            stream.put_file(&[0], &[1]);
            stream.kept.cache.flush();
            let piece = stream.pieces()[0];
            let schedule = || stream.schedule(std::iter::once(Some(piece))).pop().flatten();
            assert!(schedule().is_some());
            fs::write(source, b"changed length").unwrap();
            assert!(schedule().is_none());
        });
    }

    #[test]
    fn an_interior_source_changed_after_planning_forces_a_fresh_group() {
        with_stream(|stream, source| {
            let files = [ReadFile::new(source, FileStamp::native(source).unwrap())].into_iter().collect();
            capture(stream, Some(files));
            let mut runs = Runs::new(Some(stream), 5, 1);
            assert!(matches!(runs.pieces.front(), Some(Piece::Kept { .. })));
            fs::write(source, b"edited after planning").unwrap();
            assert!(runs.next(0).fresh);
            assert!(runs.ended(3));
            assert!(runs.next(3).replay());
            assert!(stream.kept.replay_valid());
        });
    }

    #[test]
    fn a_later_edit_or_cache_replacement_cannot_bless_an_earlier_hit() {
        with_stream(|stream, source| {
            let files = [ReadFile::new(source, FileStamp::native(source).unwrap())].into_iter().collect();
            capture(stream, Some(files));
            let mut runs = Runs::new(Some(stream), 5, 1);
            let Piece::Kept { key, .. } = runs.pieces[0] else { panic!() };
            assert!(runs.next(0).replay());
            runs.next(0).write_packets(|_, _| Ok(())).unwrap();
            assert!(stream.kept.replay_valid());
            let cache = stream.kept.cache;
            let unit = cache.get_encoded(key).unwrap();
            fs::write(source, b"changed length").unwrap();
            assert!(cache.put_encoded(key, unit, &ReadFiles::default(), cache.drop_generation(), std::time::SystemTime::now()));
            cache.flush();
            assert!(cache.holds_encoded(key));
            assert!(runs.next(3).replay());
            assert!(!stream.kept.replay_valid());
        });
    }

    #[test]
    fn repeated_short_groups_use_one_verified_copy_until_a_drop_or_rewrite() {
        with_frames(18, |stream, _| {
            let cache = stream.kept.cache;
            stream.begin(0);
            for i in 0..3 {
                stream.kept.note(i, ReadFiles::default());
                stream.add(&[i as u8 + 1], None, i == 0, 0, i + 1);
            }
            stream.finish();
            cache.flush();
            let mut runs = Runs::new(Some(stream), 18, 1);
            let Piece::Kept { key, .. } = runs.pieces[0] else { panic!() };
            let mut replay = |start| {
                let packets = &mut runs.next(start).unit.unwrap().packets;
                // Simulate a consumer taking the bytes. Every subsequent
                // occurrence must still own a complete, independent unit.
                let data: Vec<_> = packets.iter_mut().flat_map(|p| std::mem::take(&mut p.data)).collect();
                assert_eq!(data, [1, 2, 3]);
            };
            replay(0);
            replay(3);
            let loaded = cache.stats().hits;
            replay(6);
            replay(9);
            assert_eq!(cache.stats().hits, loaded);
            cache.drop_files(["unrelated"]);
            cache.flush();
            replay(12);
            assert!(cache.stats().hits > loaded);
            let mut replacement = cache.get_encoded(key).unwrap();
            replacement.packets[2].key = true;
            assert!(cache.put_encoded(key, replacement, &ReadFiles::default(), cache.drop_generation(), std::time::SystemTime::now()));
            cache.flush();
            assert!(runs.next(15).fresh, "the replacement must pass sync preflight");
        });
    }

    #[test]
    fn alternating_large_groups_share_one_allowance_and_keep_the_short_tail() {
        for (budget, rereads) in [(6 << 20, 1), (12 << 20, 0)] {
            with_stream(|original, _| {
                let cache = original.kept.cache;
                let options = JobOptions { cache_budget: Some(budget), strict_footage: true, kept: Some(cache), ..Default::default() };
                let job = Job { options, ..*original.cx.job };
                let cx = Cx::new(&job);
                let stream = Stream::new(&cx, cx.comp().unwrap(), StreamPlan::mp4(cx.output, 3, 5), || "test".into()).unwrap();
                capture(&stream, Some(ReadFiles::default()));
                let pieces = stream.pieces();
                let enlarge = |piece| {
                    let key = stream.group_read(piece).unwrap().key;
                    let mut unit = cache.get_encoded(key).unwrap();
                    let packet = unit.packets.first_mut().unwrap();
                    let fill = packet.data[0];
                    packet.data.resize((4 << 20) + 1, fill);
                    assert!(cache.put_encoded(key, unit, &ReadFiles::default(), cache.drop_generation(), std::time::SystemTime::now()));
                    cache.flush();
                    stream.group_read(piece).unwrap()
                };
                let first = enlarge(pieces[0]);
                let tail = enlarge(pieces[1]);
                let round = || {
                    for (read, tag) in [(first, 1), (tail, 4)] {
                        let mut unit = stream.buffered_group(read, false).unwrap();
                        assert_eq!(unit.packets.len(), read.packets);
                        for (i, packet) in unit.packets.iter_mut().enumerate() {
                            assert_eq!((packet.key, packet.offset, packet.after), (i == 0, 0, i as u32 + 1));
                            assert_eq!(packet.data[0], tag + i as u8);
                            packet.data.clear();
                        }
                    }
                };
                round();
                round();
                let loaded = cache.stats().hits;
                round();
                assert_eq!(cache.stats().hits - loaded, rereads);
                // The run now stays on the tail. With room for only one
                // group the old first shot must give up its reservation.
                let held = stream.buffered_group(tail, false).unwrap();
                let loaded = cache.stats().hits;
                assert_eq!(stream.buffered_group(tail, false).unwrap(), held);
                assert_eq!(cache.stats().hits, loaded);
                assert!(stream.kept.replay_valid());
            });
        }
    }

    #[test]
    fn retiring_a_group_after_invalidation_preserves_its_deleted_source_evidence() {
        with_stream(|stream, source| {
            let files = [ReadFile::new(source, FileStamp::native(source).unwrap())].into_iter().collect();
            capture(stream, Some(files));
            let pieces = stream.pieces();
            let first = stream.group_read(pieces[0]).unwrap();
            let tail = stream.group_read(pieces[1]).unwrap();
            let load = |read| stream.buffered_group(read, false);
            for _ in 0..2 {
                load(first).unwrap();
                load(tail).unwrap();
            }
            let cache = stream.kept.cache;
            cache.drop_files(["unrelated"]);
            cache.flush();
            let hits = cache.stats().hits;
            let unit = load(tail).unwrap();
            assert!(cache.stats().hits > hits);
            assert!(stream.kept.replay_valid());
            fs::remove_file(source).unwrap();
            assert_eq!(load(tail).unwrap(), unit);
            assert!(!stream.kept.replay_valid());
            assert!(load(first).is_err());
        });
    }

    #[test]
    fn a_duplicate_address_cannot_carry_a_hold_across_configurations_or_origins() {
        with_stream(|stream, _| {
            capture(stream, Some(ReadFiles::default()));
            let piece = stream.pieces()[0];
            let read = stream.group_read(piece).unwrap();
            let cache = stream.kept.cache;
            let original = stream.buffered_group(read, false).unwrap();
            assert_eq!(stream.buffered_group(read, false).unwrap(), original);
            let hits = cache.stats().hits;
            let cx = stream.cx;
            let changed = Stream::new(cx, cx.comp().unwrap(), StreamPlan::mp4(cx.output, 3, 5), || "different encoder".into()).unwrap();
            let _ = changed.pieces();
            assert!(changed.group_read(piece).is_none());
            // Force a colliding lookup below the action check. Even when
            // size and count match, the new stream must open the entry.
            assert_eq!(hold::read(&changed, read, false).unwrap(), original);
            assert!(cache.stats().hits > hits);
            assert_eq!(hold::read(&changed, read, false).unwrap(), original);
            let hits = cache.stats().hits;
            assert!(matches!(hold::read(&changed, read, true), Err(GroupMissStage::OriginalMissing)));
            assert!(cache.stats().hits > hits);
        });
    }

    #[test]
    fn a_retained_group_still_needs_its_original_source_and_purge_generation() {
        for purge in [false, true] {
            with_stream(|stream, source| {
                let files = [ReadFile::new(source, FileStamp::native(source).unwrap())].into_iter().collect();
                capture(stream, Some(files));
                let read = stream.group_read(stream.pieces()[0]).unwrap();
                let load = || stream.buffered_group(read, false);
                let original = load().unwrap();
                assert_eq!(load().unwrap(), original);
                let cache = stream.kept.cache;
                let hits = cache.stats().hits;
                assert_eq!(load().unwrap(), original);
                assert_eq!(cache.stats().hits, hits);
                if purge {
                    let _ = cache.clear();
                } else {
                    fs::write(source, b"changed between repeats").unwrap();
                }
                assert!(load().is_err());
                assert!(!stream.kept.replay_valid());
            });
        }
    }

    #[test]
    fn streamed_alternating_dependencies_fit_at_capacity_but_new_generations_miss() {
        with_stream(|stream, source| {
            let files = [ReadFile::new(source, FileStamp::native(source).unwrap())].into_iter().collect();
            capture(stream, Some(files));
            let pieces = stream.pieces();
            let first = stream.group_read(pieces[0]).unwrap();
            let tail = stream.group_read(pieces[1]).unwrap();
            let replay = |read| stream.segment(read).unwrap().consume(stream.kept, |_, _| Ok(())).unwrap();
            replay(first);
            replay(tail);
            {
                let mut proofs = lock(&stream.kept.segments);
                assert_eq!(proofs.snapshots.len(), 2);
                assert!(proofs.charged > 0);
                proofs.charged = LIST_BUDGET;
            }
            replay(first);
            replay(tail);
            assert_eq!(lock(&stream.kept.segments).snapshots.len(), 2);

            let cache = stream.kept.cache;
            cache.drop_files(["unrelated"]);
            cache.flush();
            assert!(stream.segment(first).is_none());
            assert!(lock(&stream.kept.segments).valid(cache));
            fs::write(source, b"changed after delivery").unwrap();
            assert!(!lock(&stream.kept.segments).valid(cache));
        });
    }

    #[test]
    fn rotating_groups_reuse_older_proofs_but_a_replacement_needs_its_own() {
        with_stream(|stream, source| {
            let cache = stream.kept.cache;
            let store = |key, path: &str| {
                let files = [ReadFile::new(path, FileStamp::native(path).unwrap())].into_iter().collect();
                let unit = EncodedUnit { packets: vec![EncodedPacket { data: vec![1], key: true, offset: 0, after: 1 }] };
                assert!(cache.put_encoded(key, unit, &files, cache.drop_generation(), std::time::SystemTime::now()));
                cache.flush();
                Read { key, bytes: cache.encoded_bytes(key).unwrap(), packets: 1 }
            };
            let mut rotation = Vec::new();
            for key in 0..12 {
                let path = format!("{source}-{key}");
                fs::write(&path, b"shot").unwrap();
                let read = store(key, &path);
                let (_, index) = stream.buffered_group_with_proof(read, false).unwrap();
                rotation.push((read, index));
            }
            lock(&stream.kept.segments).charged = LIST_BUDGET;
            for &(read, original) in &rotation {
                stream.segment(read).unwrap().consume(stream.kept, |_, _| Ok(())).unwrap();
                assert_eq!(stream.buffered_group_with_proof(read, false).unwrap().1, original);
            }
            assert_eq!(lock(&stream.kept.segments).snapshots.len(), rotation.len());

            let replacement = store(rotation[0].0.key, source);
            let refused = |read| {
                assert!(stream.segment(read).is_none());
                assert!(matches!(stream.buffered_group_with_proof(read, false), Err(GroupMissStage::ProofBudget)));
            };
            refused(replacement);
            cache.drop_files(["unrelated"]);
            cache.flush();
            refused(rotation[1].0);
            assert!(lock(&stream.kept.segments).valid(cache));
            fs::write(format!("{source}-0"), b"edited after replacement").unwrap();
            assert!(!lock(&stream.kept.segments).valid(cache));
        });
    }

    #[test]
    fn repeated_sources_share_a_charge_but_replacement_cannot_erase_the_old_stamp() {
        with_stream(|stream, source| {
            let files = || [ReadFile::new(source, FileStamp::native(source).unwrap())].into_iter().collect();
            capture(stream, Some(files()));
            let Piece::Kept { key, .. } = stream.pieces()[0] else { panic!() };
            let cache = stream.kept.cache;
            let read = || cache.get_encoded_with_sources(key, MAX_FILE, 3, MAX_PIECE).unwrap();
            let mut proofs = Proofs::default();
            let (unit, original) = read();
            proofs.retain(original).unwrap();
            let charge = proofs.charged;
            assert!(charge > 0);
            for _ in 0..31 {
                proofs.retain(read().1).unwrap();
            }
            assert_eq!(proofs.charged, charge);
            assert_eq!(proofs.snapshots.len(), 1);
            cache.drop_files(["unrelated"]);
            cache.flush();
            assert!(proofs.valid(cache));
            proofs.retain(read().1).unwrap();
            assert_eq!(proofs.snapshots.len(), 2, "reload generation changed");

            fs::write(source, b"a new version").unwrap();
            assert!(cache.put_encoded(key, unit, &files(), cache.drop_generation(), std::time::SystemTime::now()));
            cache.flush();
            let replacement = read().1;
            assert!(replacement.unchanged(cache));
            proofs.retain(replacement).unwrap();
            assert_eq!(proofs.snapshots.len(), 3, "same path, different stamp");
            assert!(!proofs.valid(cache));
        });
    }

    #[test]
    fn rated_avc_counts_the_seek_interval_from_each_early_cut() {
        with_frames(9, |original, _| {
            let output = OutputModule::for_format(OutputFormat::H264);
            let job = Job {
                output: &output,
                options: JobOptions { strict_footage: true, kept: Some(original.kept.cache), ..Default::default() },
                ..*original.cx.job
            };
            let cx = Cx::new(&job);
            let accepts = |interval, cuts: &[u32]| {
                let plan = StreamPlan::mp4(&output, interval, 9);
                let stream = Stream::new(&cx, cx.comp().unwrap(), plan, || "avc".into()).unwrap();
                let timings = (0..9u32).map(|i| (cuts.contains(&i), 0, i + 1));
                stream.preflight_movie(Some(TrackClock { step: 1001, delay: 0 }), timings).is_some()
            };
            assert!(accepts(4, &[0, 2, 6])); // Short tail after a full off-grid group.
            assert!(accepts(4, &[0, 3, 5])); // Exactly four pictures left.
            assert!(!accepts(4, &[0, 2, 7])); // A later key cannot repair the gap.
            assert!(!accepts(4, &[0, 2, 4])); // Overlong final group.
            assert!(accepts(1, &[0, 1, 2, 3, 4, 5, 6, 7, 8]));
            assert!(!accepts(1, &[0, 1, 2, 3, 4, 5, 6, 8]));
        });
    }

    #[test]
    fn a_sealed_avc_history_must_fill_the_track_before_buffered_or_streamed_delivery() {
        use crate::kept::RateReuse;

        with_stream(|original, _| {
            let cache = original.kept.cache;
            let output = OutputModule { keyframe_interval: 4, ..OutputModule::for_format(OutputFormat::H264) };
            let job = Job {
                output: &output,
                options: JobOptions { strict_footage: true, cache_budget: Some(1), kept: Some(cache), ..Default::default() },
                ..*original.cx.job
            };
            let plan = StreamPlan::mp4(&output, 4, 5);
            let clock = TrackClock { step: 1, delay: 1 };
            let cx = Cx::new(&job);
            let stream = Stream::new(&cx, cx.comp().unwrap(), plan, || "avc".into()).unwrap();
            stream.begin(0);
            // Display positions 0, 3, 1, 2, 4 with a final flush.
            for (i, (offset, taken)) in [(1, 1), (3, 4), (0, 4), (0, 4), (1, u64::MAX)].into_iter().enumerate() {
                stream.kept.note(i as u64, ReadFiles::default());
                stream.add(&[i as u8 + 1], None, i == 0 || i == 4, offset, taken);
            }
            stream.finish();
            cache.flush();
            let (Piece::Kept { key, .. }, _) = stream.history(Some(clock)).unwrap() else { panic!() };
            let valid = cache.get_encoded(key).unwrap();
            let replay = |policy| {
                let mut cx = Cx::new(&job);
                cx.rate_reuse = policy;
                let stream = Stream::new(&cx, cx.comp().unwrap(), plan, || "avc".into()).unwrap();
                let mut runs = Runs::movie(Some(&stream), 5, 1, clock.step, clock.delay);
                let part = runs.next(0);
                assert_eq!((part.start, part.end), (0, 5));
                part.replay()
            };
            assert!(replay(RateReuse::Whole) && replay(RateReuse::Spill));
            // The flushed singleton starts a new group even though there
            // is no subsequent key from which to infer a missing cut.
            let mut missing = valid.clone();
            missing.packets[4].key = false;
            assert!(cache.put_encoded(key, missing, &ReadFiles::default(), cache.drop_generation(), std::time::SystemTime::now()));
            cache.flush();
            assert!(!replay(RateReuse::Whole));
            assert!(!replay(RateReuse::Spill));
            // Preserve every timestamp but move the cut onto a reference
            // displayed after two pictures that follow it in coded order.
            let mut crossing = valid.clone();
            crossing.packets[1].key = true;
            crossing.packets[4].key = false;
            assert!(cache.put_encoded(key, crossing, &ReadFiles::default(), cache.drop_generation(), std::time::SystemTime::now()));
            cache.flush();
            assert!(!replay(RateReuse::Whole));
            assert!(!replay(RateReuse::Spill));
            for (i, offset, after) in [(2, 1, 4), (2, 0, 3), (3, 0, u32::MAX - 1), (4, 2, u32::MAX)] {
                let mut unit = valid.clone();
                unit.packets[i].offset = offset;
                unit.packets[i].after = after;
                assert!(cache.put_encoded(key, unit, &ReadFiles::default(), cache.drop_generation(), std::time::SystemTime::now()));
                cache.flush();
                assert!(!replay(RateReuse::Whole));
                assert!(!replay(RateReuse::Spill));
            }
        });
    }

    #[test]
    fn independent_vp9_seeks_require_both_payloads_to_start_with_keys() {
        use craft_video::vp9::{EncoderConfig, Vp9Encoder, decode::Decoder};
        use effectcraft_project::render_queue::Channels;

        with_frames(4, |original, _| {
            let cache = original.kept.cache;
            let cfg = EncoderConfig { width: 16, height: 16, quality: 100, keyframe_interval: 3, target_kbps: None, ..Default::default() };
            let output = OutputModule { channels: Channels::Rgba, webm_bitrate: false, keyframe_interval: 3, ..OutputModule::for_format(OutputFormat::WebM) };
            let options = |staged_timeline| JobOptions { strict_footage: true, kept: Some(cache), staged_timeline, ..Default::default() };
            let job = Job { output: &output, path: "paired.webm", options: options(false), ..*original.cx.job };
            let cx = Cx::new(&job);
            let plan = StreamPlan::vp9(&cfg, true, 4);
            let stream = Stream::new(&cx, cx.comp().unwrap(), plan, || "vp9 pair".into()).unwrap();
            let mut color = Vp9Encoder::new(cfg.clone());
            let mut alpha = Vp9Encoder::new(cfg);
            let neutral = [128; 64];
            stream.begin(0);
            for i in 0..4 {
                stream.kept.note(i, ReadFiles::default());
                let key = i == 0 || i == 3;
                let rgb = color.encode_frame(&[40 + i as u8 * 20; 256], &neutral, &neutral, key);
                let matte = alpha.encode_frame(&[if i == 3 { 191 } else { 42 }; 256], &neutral, &neutral, key);
                // An actual display-LAST hold is valid inside the first group.
                let coverage: &[u8] = if i == 2 { &[0x88] } else { &matte.data };
                stream.add(&rgb.data, Some(coverage), rgb.key, 0, i + 1);
            }
            stream.finish();
            cache.flush();
            let [Piece::Kept { key: head, .. }, Piece::Kept { key: tail, .. }] = stream.pieces()[..] else { panic!() };
            let first = cache.get_encoded(head).unwrap();
            let last = cache.get_encoded(tail).unwrap();
            let replay = |staged_timeline| {
                let job = Job { options: options(staged_timeline), ..job };
                let cx = Cx::new(&job);
                let stream = Stream::new(&cx, cx.comp().unwrap(), plan, || "vp9 pair".into()).unwrap();
                let mut runs = Runs::new(Some(&stream), 4, 1);
                let prefix = runs.next(0).replay();
                if !prefix {
                    assert!(runs.ended(3));
                }
                let tail = runs.next(3);
                assert_eq!((tail.start, tail.end), (3, 4));
                if let Some(unit) = &tail.unit {
                    // Seek straight to the singleton. Neither decoder has a reference.
                    for (packet, luma) in unit.packets.iter().zip([100, 191]) {
                        let mut decoder = Decoder::with_threads(1);
                        let frames = decoder.decode(&packet.data, 3).unwrap();
                        let [frame] = frames.as_slice() else { panic!() };
                        assert_eq!(frame.y.as_u8().unwrap()[0], luma);
                    }
                }
                (prefix, tail.replay(), stream.kept.reused.load(Ordering::Relaxed))
            };
            let put = |key, unit| {
                assert!(cache.put_encoded(key, unit, &ReadFiles::default(), cache.drop_generation(), std::time::SystemTime::now()));
                cache.flush();
            };
            for staged in [false, true] {
                assert_eq!(replay(staged), (true, true, 4));
                // Reseal with unchanged flags and timestamps, but put an inter
                // colour or held alpha in the tail's purported sync pair.
                for (index, source) in [(0, 2), (1, 5)] {
                    let mut invalid = last.clone();
                    invalid.packets[index].data.clone_from(&first.packets[source].data);
                    put(tail, invalid);
                    assert_eq!(replay(staged), (true, false, 3));
                }
                put(tail, last.clone());
                let mut invalid = first.clone();
                invalid.packets[5].data.clone_from(&last.packets[1].data);
                put(head, invalid);
                assert_eq!(replay(staged), (false, true, 1));
                put(head, first.clone());
            }
        });
    }

    #[test]
    fn a_bad_second_vp9_group_restarts_the_entire_rated_movie() {
        use effectcraft_project::render_queue::Channels;

        with_stream(|original, _| {
            let cache = original.kept.cache;
            let cfg = craft_video::vp9::EncoderConfig { keyframe_interval: 3, target_kbps: Some(500), ..Default::default() };
            let output = OutputModule {
                channels: Channels::Rgba,
                webm_bitrate: true,
                keyframe_interval: cfg.keyframe_interval,
                ..OutputModule::for_format(OutputFormat::WebM)
            };
            let job = Job {
                path: "rated.webm",
                output: &output,
                options: JobOptions { strict_footage: true, kept: Some(cache), ..Default::default() },
                ..*original.cx.job
            };
            let cx = Cx::new(&job);
            let plan = StreamPlan::vp9(&cfg, true, 5);
            let stream = Stream::new(&cx, cx.comp().unwrap(), plan, || "vp9 pair".into()).unwrap();
            stream.begin(0);
            for i in 0..5 {
                stream.kept.note(i, ReadFiles::default());
                stream.add(&[1], Some(&[2]), i == 0 || i == 3, 0, 0);
            }
            stream.finish();
            cache.flush();
            let (Piece::Kept { key, .. }, _) = stream.history(None).unwrap() else { panic!() };
            let valid = cache.get_encoded(key).unwrap();
            let replay = || {
                let mut runs = Runs::new(Some(&stream), 5, 1);
                let first = runs.next(0);
                assert_eq!((first.start, first.end), (0, 5));
                first.replay()
            };
            assert!(replay());
            // A missing cut in either track, or a late alpha count reset
            // to group time, must invalidate even the intact first batch.
            for index in [6, 7, 9] {
                let mut unit = valid.clone();
                if index == 9 {
                    unit.packets[index].after = 2;
                } else {
                    unit.packets[index].key = false;
                }
                assert!(cache.put_encoded(key, unit, &ReadFiles::default(), cache.drop_generation(), std::time::SystemTime::now()));
                cache.flush();
                assert!(!replay());
            }
        });
    }

    #[test]
    fn a_sealed_group_with_bad_interior_timing_is_a_miss() {
        with_stream(|stream, _| {
            capture(stream, Some(ReadFiles::default()));
            let Piece::Kept { key, .. } = stream.pieces()[0] else { panic!() };
            let cache = stream.kept.cache;
            let mut unit = cache.get_encoded(key).unwrap();
            unit.packets[1].after = u32::MAX;
            assert!(cache.put_encoded(key, unit, &ReadFiles::default(), cache.drop_generation(), std::time::SystemTime::now()));
            cache.flush();
            let mut runs = Runs::new(Some(stream), 5, 1);
            let read = stream.group_read(runs.pieces[0]).unwrap();
            assert!(stream.segment(read).is_none());
            assert!(matches!(stream.buffered_group(read, false), Err(GroupMissStage::PacketTiming)));
            assert!(runs.next(0).fresh);
            assert!(runs.ended(3));
            assert!(runs.next(3).replay());

            let job = Job {
                options: JobOptions { strict_footage: true, kept: Some(cache), staged_timeline: true, ..Default::default() },
                ..*stream.cx.job
            };
            let cx = Cx::new(&job);
            let plan = StreamPlan::mp4(job.output, 3, 5);
            let timeline = Stream::new(&cx, cx.comp().unwrap(), plan, || "test".into()).unwrap();
            let mut runs = Runs::new(Some(&timeline), 5, 1);
            assert!(runs.next(0).fresh);
            assert!(runs.ended(3));
            assert!(runs.next(3).replay());
        });
    }

    #[test]
    fn replacing_a_source_or_dropping_it_mid_spool_aborts_direct_delivery() {
        for replace in [false, true] {
            with_stream(|stream, source| {
                let stamp = FileStamp::native(source).unwrap();
                let files = [ReadFile::new(source, stamp)].into_iter().collect();
                capture(stream, Some(ReadFiles::default()));
                let Piece::Kept { key, .. } = stream.pieces()[0] else { panic!() };

                // Use the real private spill and publication path with tiny
                // synthetic records. Force direct delivery below the size cap.
                let cache = stream.kept.cache;
                let mut spill = history::Capture::begin(cache, cache.history_epoch(), 3, 0, |dir| tempfile::tempfile_in(dir), |_| Some(u64::MAX)).unwrap();
                for i in 0..3 {
                    spill = spill.append(cache, &[i as u8 + 1], i == 0, 0, i + 1).unwrap();
                }
                assert!(spill.finish(cache, &files, stream.kept.started).unwrap().enqueue(cache, key));
                cache.flush();
                let mut runs = Runs::new(Some(stream), 5, 1);
                let bytes = cache.encoded_bytes(key).unwrap();
                let cursor = cache.open_history(key, bytes, 3, None).unwrap();
                if !cursor.settled_before(stream.kept.started) {
                    // No file number and change time. Direct delivery must be refused.
                    assert!(!cfg!(unix));
                    return;
                }
                runs.segment = Some(Box::new(Segment { key, cursor, count: 3, per_frame: 1 }));
                let mut written = 0;
                let result = runs.next(0).write_packets(|i, _| {
                    written += 1;
                    if i == 0 {
                        if replace {
                            let modified = fs::metadata(source).unwrap().modified().unwrap();
                            let other = format!("{source}.new");
                            fs::write(&other, b"replaced").unwrap();
                            fs::File::options().write(true).open(&other).unwrap().set_modified(modified).unwrap();
                            fs::rename(other, source).unwrap();
                            assert_eq!(FileStamp::native(source), Some(stamp));
                        } else {
                            cache.drop_files([source]);
                        }
                    }
                    Ok(())
                });
                assert!(written > 0 && result.is_err());
                assert_eq!(stream.kept.reused.load(Ordering::Relaxed), 0);
                assert!(runs.segment.is_none());
            });
        }
    }

    #[test]
    fn a_direct_hit_releases_its_cursor_before_the_tail_and_purge_revokes_both() {
        with_stream(|stream, _| {
            capture(stream, Some(ReadFiles::default()));
            let mut runs = Runs::new(Some(stream), 5, 1);
            runs.segment = Some(stream.segment(stream.group_read(runs.pieces[0]).unwrap()).unwrap());
            assert!(runs.next(0).replay());
            let mut samples = Vec::new();
            for start in [0, 3] {
                runs.next(start)
                    .write_packets(|index, packet| {
                        samples.push((start + index, packet.data[0]));
                        Ok(())
                    })
                    .unwrap();
            }
            runs.finish_file().unwrap();
            assert_eq!(samples, [(0, 1), (1, 2), (2, 3), (3, 4), (4, 5)]);
            assert_eq!(stream.kept.reused.load(Ordering::Relaxed), samples.len() as u64);
            assert!(stream.kept.replay_valid());
            let _ = stream.kept.cache.clear();
            assert!(!stream.kept.replay_valid());
        });
    }

    #[test]
    fn a_direct_segment_is_consumed_once_and_a_late_write_error_is_fatal() {
        with_stream(|stream, _| {
            capture(stream, Some(ReadFiles::default()));
            let mut runs = Runs::new(Some(stream), 5, 1);
            // Drive the file path with a small real sealed entry, avoiding
            // the need for a 64 MiB test payload.
            runs.segment = Some(stream.segment(stream.group_read(runs.pieces[0]).unwrap()).unwrap());
            assert!(runs.next(0).replay());
            let mut written = Vec::new();
            let failure = runs.next(0).write_packets(|i, packet| {
                if i == 1 {
                    return Err(crate::io("short write"));
                }
                written.extend_from_slice(&packet.data);
                Ok(())
            });
            assert!(failure.is_err());
            assert_eq!(written, [1]);
            assert_eq!(stream.kept.reused.load(Ordering::Relaxed), 0);
            assert!(runs.segment.is_none());
        });
    }
}
