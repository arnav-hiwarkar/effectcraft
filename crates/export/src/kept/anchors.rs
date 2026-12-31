//! Experimental shot-relative GOPs for quality-mode software movies.
//! Layer edges select encoder restarts only. Every hit still needs the
//! ordered picture closure, sealed packets and their live source checks.
use effectcraft_project::render_queue::{FieldRender, Pulldown};

use super::merkle::Memo;
use super::{Comp, Job, JobRenderer, MAX_FRAMES, OutputFormat, Piece, RateControlMode, Stream, StreamKeys};

pub(crate) struct Anchors {
    edges: Vec<u64>,
}

impl Anchors {
    pub(crate) fn new(job: &Job<'_>, comp: &Comp, total: u64) -> Option<Self> {
        Self::partition(job, comp, total).filter(|cuts| cuts.edges.len() > 2)
    }

    /// Include the uncut partition for idle planning. The linker uses its
    /// ordinary zero-based grid when there are no interior edges.
    pub(crate) fn partition(job: &Job<'_>, comp: &Comp, total: u64) -> Option<Self> {
        if !matches!(job.output.format, OutputFormat::Hevc | OutputFormat::Av1)
            || job.output.codec.rate_control != RateControlMode::Quality
            || job.options.hardware.is_some()
            || job.options.staged_timeline
            || job.accel.is_some()
            || job.settings.field_render != FieldRender::Off
            || job.settings.pulldown != Pulldown::Off
            || !(2..=MAX_FRAMES).contains(&total)
            || comp.layers.len() > 4096
            || std::env::var("EFFECTCRAFT_CUT_CACHE").as_deref() != Ok("1")
        {
            return None;
        }
        let mut edges = vec![0, total];
        let solo = comp.any_solo();
        for layer in &comp.layers {
            // Suppress only restart hints from AV layers excluded by solo.
            // A matte, parent or effect may still read them. The picture
            // closure and its source checks remain independent of these cuts.
            let muted = solo && layer.source.is_av() && !layer.switches.solo;
            if !layer.switches.video || layer.switches.guide || muted {
                continue;
            }
            for tick in [layer.in_point, layer.out_point] {
                let (mut lo, mut hi) = (0, total);
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    if job.settings.frame_time(comp, mid) < tick {
                        lo = mid + 1;
                    } else {
                        hi = mid;
                    }
                }
                edges.push(lo);
            }
        }
        edges.sort_unstable();
        edges.dedup();
        Some(Self { edges })
    }

    /// Expand in output frames before snapping outwards, so dependencies
    /// can cross a cut even though an independent encode never does.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn dirty_span(&self, dirty: std::ops::Range<u64>, radius: u64, interval: u64) -> Option<std::ops::Range<u64>> {
        let total = *self.edges.last()?;
        if dirty.is_empty() || dirty.start >= total || interval == 0 {
            return None;
        }
        let align = |frame| {
            let shot = self.edges[self.edges.partition_point(|&edge| edge <= frame) - 1];
            frame - (frame - shot) % interval
        };
        let first = align(dirty.start.saturating_sub(radius));
        let last = align(dirty.end.saturating_add(radius).min(total) - 1);
        Some(first..self.end(last, interval)?)
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(super) fn for_test(edges: Vec<u64>) -> Self {
        Self { edges }
    }

    pub(super) fn next_cut(&self, start: u64) -> Option<u64> {
        self.edges.get(self.edges.partition_point(|&edge| edge <= start)).copied()
    }

    /// Only the start of a complete group may name a capture.
    pub(crate) fn end(&self, start: u64, interval: u64) -> Option<u64> {
        let next = self.edges.partition_point(|&edge| edge <= start);
        let limit = *self.edges.get(next)?;
        let offset = start - self.edges[next - 1];
        (interval > 0 && offset.is_multiple_of(interval)).then(|| start.saturating_add(interval).min(limit))
    }

    /// Adjacent misses within a shot may share an encoder, even on a cold
    /// cache. Never merge a miss across a shot edge or a verified hit.
    pub(super) fn pieces(&self, stream: &Stream, interval: u64, have: impl Fn(u128) -> bool) -> Vec<Piece> {
        let on = JobRenderer::Cpu;
        let keys = stream.kept.cache.has_encoded().then(|| stream.frame_keys(on));
        let mut actions = keys.as_ref().and_then(|frames| Memo::anchored(stream, frames, &self.edges));
        let mut pieces = Vec::new();
        for pair in self.edges.windows(2) {
            let (mut start, limit) = (pair[0], pair[1]);
            let mut pending = start;
            if let Some(keys) = &keys {
                while start < limit {
                    let end = start.saturating_add(interval).min(limit);
                    let key = stream.piece_key(start..end, keys, on);
                    if let Some(memo) = &mut actions {
                        memo.record_cut(end, key);
                    }
                    if let Some(key) = key.filter(|&k| have(k) && stream.kept.cache.holds_encoded(k)) {
                        if pending < start {
                            pieces.push(Piece::Make { start: pending, end: start });
                        }
                        pieces.push(Piece::Kept { start, end, key });
                        pending = end;
                    }
                    start = end;
                }
            }
            if pending < limit {
                pieces.push(Piece::Make { start: pending, end: limit });
            }
        }
        if let Some(frames) = keys {
            let _ = stream.keys.set(StreamKeys { on, frames, actions, recurring_files: false });
        }
        pieces
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::Anchors;

    #[test]
    fn dirty_groups_restart_at_cuts_and_exclude_touching_neighbors() {
        let cuts = Anchors { edges: vec![0, 17, 130, 160] };
        let interval = 2 * 25;
        assert_eq!(cuts.dirty_span(67..117, 0, interval), Some(67..117));
        assert_eq!(cuts.dirty_span(67..117, 1, interval), Some(17..130));
        assert_eq!(cuts.dirty_span(129..130, 1, interval), Some(117..160));
        assert_eq!(cuts.dirty_span(17..18, 1, interval), Some(0..67));
    }

    #[test]
    fn uncut_dirty_span_clips_to_movie_and_rejects_empty_edits() {
        let cuts = Anchors { edges: vec![0, 121] };
        assert_eq!(cuts.dirty_span(120..u64::MAX, 0, 60), Some(120..121));
        assert_eq!(cuts.dirty_span(80..81, u64::MAX, 60), Some(0..121));
        assert_eq!(cuts.dirty_span(60..60, 1, 60), None);
        assert_eq!(cuts.dirty_span(121..122, 1, 60), None);
        assert_eq!(cuts.dirty_span(0..1, 0, 0), None);
    }
}
