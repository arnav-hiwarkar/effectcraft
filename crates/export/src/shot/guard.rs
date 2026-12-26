//! Conservative uniform-QP forecasts. No encoder control or splice permission.

use effectcraft_raster::yuv::Frame420;

use super::{Budget, GopCap, ShotCurve, ShotError, ShotLayout, ShotPlan};
use crate::jnd::{self, Boundary, Decline, FrameKey, Scene};
use crate::plan::ExportPlan;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GuardError {
    #[error("shot QP analysis requires constant-quality HEVC")]
    Unsupported,
    #[error("expected a complete, ordered sequence of coded pictures")]
    Coverage,
    #[error("JND evidence or reservation declined ({0:?})")]
    Evidence(Decline),
    #[error(transparent)]
    Allocation(#[from] ShotError),
}

/// Feed the exact coded pictures once, in display order, with complete
/// contributor classifications. This cannot authenticate the caller's labels,
/// detect stale pictures of the same geometry or establish a visual threshold.
pub struct HevcGuard<'a> {
    layout: ShotLayout<'a>,
    base: u8,
    depth: u32,
    next: FrameKey,
    blocks: u64,
    shot: usize,
    transitions: u8,
    caps: Vec<u8>,
}

impl<'a> HevcGuard<'a> {
    pub fn new(export: &ExportPlan<'_>, cuts: &[u64], groups: &'a [GopCap]) -> Result<Self, GuardError> {
        let base = export.hevc_base_qp().ok_or(GuardError::Unsupported)?;
        let layout = ShotLayout::new(export, cuts, groups)?;
        let (width, height) = export.coded_size();
        let next = FrameKey { index: 0, width, height };
        let (cols, rows) = next.grid().map_err(GuardError::Evidence)?;
        let blocks = u64::from(cols * rows);
        let caps = vec![u8::MAX; layout.shots.len()];
        Ok(Self { layout, base, depth: export.storage_bits(), next, blocks, shot: 0, transitions: 0, caps })
    }

    /// A shot start resets motion credit even when the caller marks it
    /// continuous. A rejected picture can be retried at the same index.
    pub fn observe(&mut self, picture: &Frame420, scene: Scene<'_>) -> Result<(), GuardError> {
        self.observe_hold(picture, scene, 1)
    }

    /// Submit a run of identical coded pictures and identical scene evidence
    /// starting at scene.key.index. The caller must establish identity across
    /// the entire run, including boundary labels. Matching endpoints do not
    /// establish a hold. Split runs at shot boundaries and evidence changes.
    pub fn observe_hold(&mut self, picture: &Frame420, scene: Scene<'_>, frames: u64) -> Result<(), GuardError> {
        let span = self.layout.shots.get(self.shot).ok_or(GuardError::Coverage)?;
        if frames == 0 || frames > span.frames.end - self.next.index {
            return Err(GuardError::Coverage);
        }
        let depth = match picture {
            Frame420::Bits8(_) => 8,
            Frame420::Bits10(_) => 10,
        };
        if scene.key != self.next || depth != self.depth {
            return Err(GuardError::Coverage);
        }
        let transitions = if scene.key.index == span.frames.start || scene.boundary != Boundary::Continuous { 0 } else { self.transitions.saturating_add(1) };
        self.caps[self.shot] = scene.uniform_cap(picture, self.caps[self.shot], transitions).map_err(GuardError::Evidence)?;
        // Only motion credit can change within the run. It cannot decrease
        // after the first sample, so the first cap bounds the entire run.
        self.transitions = if scene.boundary == Boundary::Continuous {
            transitions.saturating_add(u8::try_from(frames - 1).unwrap_or(u8::MAX))
        } else {
            0
        };
        self.next.index += frames;
        if self.next.index == span.frames.end {
            self.shot += 1;
        }
        Ok(())
    }

    /// Use HEVC QP codes 0..=51 and preset zero. Every positive step over
    /// the job's base costs one unit per coded block per picture. A decrease
    /// earns no refund. No charge until the complete optimum is known.
    pub fn allocate<'b>(&self, curves: &'b [ShotCurve], budget: Budget, ledger: &mut jnd::Budget) -> Result<ShotPlan<'b>, GuardError>
    where
        'a: 'b,
    {
        if self.shot != self.layout.shots.len() {
            return Err(GuardError::Coverage);
        }
        let (plan, spent) = self.layout.solve(curves, budget, ledger.remaining(), |index, point| {
            let delta = point.qp_base.saturating_sub(self.base);
            if point.preset != 0 || point.qp_base > 51 || delta > self.caps[index] {
                return None;
            }
            let span = &self.layout.shots[index].frames;
            (span.end - span.start).checked_mul(u64::from(delta))?.checked_mul(self.blocks)
        })?;
        ledger.reserve_movie(spent).map_err(GuardError::Evidence)?;
        Ok(plan)
    }
}
