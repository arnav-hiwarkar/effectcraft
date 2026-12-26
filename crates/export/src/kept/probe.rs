//! Opt-in movie cache decisions. Renderer trials can overlap. Only the ranges
//! selected by Runs count once, and even these are not a publication receipt.

use std::io::Write;

use super::{FrameKeys, Piece, Stream};

#[derive(Default)]
pub(super) struct Probe {
    policy: &'static str,
    total: u64,
    pub(super) limited: bool,
    pub(super) empty: bool,
    trials: u64,
    temporal: u64,
    pub(super) unknown_histories: u64,
    history_reads: u64,
    history_hits: u64,
    unknown: u64,
    unmatched: u64,
    candidates: u64,
    pub(super) accepted: u64,
    hit: u64,
    miss: u64,
    late: u64,
    pub(super) absorbed: u64,
}

impl Probe {
    pub(super) fn new(stream: Option<&Stream>, total: u64) -> Option<Box<Self>> {
        if cfg!(target_arch = "wasm32") || std::env::var_os("EFFECTCRAFT_SPLICE_PROBE").as_deref() != Some(std::ffi::OsStr::new("1")) {
            return None;
        }
        let mut probe = Box::<Self>::default();
        probe.policy = match stream {
            None => "disabled",
            Some(s) if s.whole => "whole",
            Some(s) if s.placed => "placed_groups",
            Some(_) => "independent",
        };
        probe.total = total;
        Some(probe)
    }

    pub(super) fn trial(&mut self, keys: &FrameKeys) {
        self.trials += 1;
        self.temporal += u64::from(keys.used_whole_comp());
    }

    pub(super) fn history_read(&mut self, hit: bool) {
        self.history_reads += 1;
        self.history_hits += u64::from(hit);
    }

    pub(super) fn cut(&mut self, frames: &[Option<u128>], pieces: &[Piece]) {
        let unknown = frames.iter().filter(|key| key.is_none()).count() as u64;
        let missing = pieces
            .iter()
            .map(|p| match p {
                Piece::Make { start, end } => end - start,
                Piece::Kept { .. } => 0,
            })
            .sum::<u64>();
        self.unknown += unknown;
        // Includes unsearched suffixes on cut budget exhaustion.
        self.unmatched += missing.saturating_sub(unknown);
        self.candidates += frames.len() as u64 - missing;
    }

    pub(super) fn select(&mut self, piece: Piece, fresh: bool) {
        let range = piece.range();
        let frames = range.end - range.start;
        if fresh {
            self.miss += frames;
            if matches!(piece, Piece::Kept { .. }) {
                self.late += frames;
            }
        } else {
            self.hit += frames;
        }
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        let unavailable = if self.policy == "whole" { self.trials - self.unknown_histories - self.history_reads } else { 0 };
        let _ = writeln!(
            std::io::stderr().lock(),
            "splice_probe policy={} total={} limited={} empty_index={} trials={} temporal_trials={} \
             unknown_histories={} unavailable_histories={unavailable} rejected_histories={} history_hits={} trial_unknown_frames={} trial_unmatched_frames={} \
             trial_header_rejected_frames={} selected_hit_frames={} selected_miss_frames={} late_miss_frames={} absorbed_frames={}",
            self.policy,
            self.total,
            self.limited,
            self.empty,
            self.trials,
            self.temporal,
            self.unknown_histories,
            self.history_reads - self.history_hits,
            self.history_hits,
            self.unknown,
            self.unmatched,
            self.candidates - self.accepted,
            self.hit,
            self.miss + self.absorbed,
            self.late,
            self.absorbed,
        );
    }
}
