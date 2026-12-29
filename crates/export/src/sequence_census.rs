//! Opt-in PNG trace. One successful sequence per stderr capture. Compare
//! finished pictures offline so the oracle never participates in rendering.

use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{Cx, Instant};

/// EFFECTCRAFT_PNG_CENSUS=1 compares this prediction with the completed
/// files offline, even when the ordinary walk refused every key.
pub(crate) fn static_children(cx: &Cx, comp: &effectcraft_project::Comp, frames: u64) -> String {
    use crate::JobRenderer::Cpu;

    if frames < 2 || !cx.options.strict_footage || cx.frame_times.is_some() || cx.sink.is_some() {
        return "static_child=ineligible".into();
    }
    if !cx.sound() || cx.choice().is_none_or(|c| c.renderer != Cpu) {
        return "static_child=renderer".into();
    }
    let endpoints = [0, frames - 1].map(|i| cx.settings.sample(comp, i));
    match cx.renderer_on(Cpu).static_child_visits(cx.comp, endpoints) {
        Ok((unique, expanded)) => format!("static_child=constant unique_visits={unique} expanded_visits={expanded}"),
        Err(reason) => format!("static_child={reason}"),
    }
}

pub(crate) fn emit(args: std::fmt::Arguments<'_>) {
    // A closed diagnostics pipe must never fail an export.
    let _ = writeln!(std::io::stderr().lock(), "png_census {args}");
}

// Workers may finish out of order. Keep both endpoints on the job clock
// and let the offline sweep count simultaneous calls only once.
pub(crate) struct Span {
    origin: Instant,
    start: u128,
    stage: &'static str,
}

pub(crate) fn span(clock: Option<Instant>, stage: &'static str) -> Option<Span> {
    clock.map(|origin| Span { origin, start: origin.elapsed().as_nanos(), stage })
}

impl Drop for Span {
    fn drop(&mut self) {
        let end = self.origin.elapsed().as_nanos();
        emit(format_args!("span stage={} start={} end={end}", self.stage, self.start));
    }
}

pub(crate) struct Batch {
    start: Instant,
    matte: u64,
    recent: u64,
    pub skipped: u64,
    pub cached: u64,
    pub carried: usize,
    pub unkeyed: Vec<u64>,
    pub representatives: Vec<u64>,
    pub rgba: AtomicU64,
    pub proof: &'static str,
    pub parts: &'static str,
    pub slot: &'static str,
}

impl Batch {
    pub fn new(cx: &Cx) -> Self {
        let proof = if cx.sink.is_some() && cx.options.strict_footage {
            "streamed"
        } else if !cx.options.strict_footage {
            "non_strict"
        } else if cx.frame_times.is_some() {
            "frame_timing"
        } else if cx.choice().is_none() {
            "probing"
        } else {
            "eligible"
        };
        Self {
            start: Instant::now(),
            matte: cx.matte_hits.load(Ordering::Relaxed),
            recent: cx.sequence_repeats.load(Ordering::Relaxed),
            skipped: 0,
            cached: 0,
            carried: 0,
            unkeyed: Vec::new(),
            representatives: Vec::new(),
            rgba: AtomicU64::default(),
            proof,
            parts: "inactive",
            slot: "none",
        }
    }

    pub fn finish(self, cx: &Cx, first: u64, end: u64) {
        let ns = self.start.elapsed().as_nanos();
        let recent = cx.sequence_repeats.load(Ordering::Relaxed) - self.recent;
        let matte = cx.matte_hits.load(Ordering::Relaxed) - self.matte;
        let held = end - first - self.skipped - self.cached - self.carried as u64 - self.representatives.len() as u64;
        emit(format_args!(
            "batch first={first} end={end} ns={ns} skipped={} disk={} recent={recent} carry={} held={held} proof={} unknown={} unkeyed={:?} parts={} slot={} rgba={} matte={matte} renderer={:?} reps={:?}",
            self.skipped,
            self.cached - recent,
            self.carried,
            self.proof,
            self.unkeyed.len(),
            self.unkeyed,
            self.parts,
            self.slot,
            self.rgba.into_inner(),
            cx.choice().map(|c| c.renderer),
            self.representatives
        ));
    }
}
