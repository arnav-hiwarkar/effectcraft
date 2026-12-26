//! Advisory rate–distortion allocation over an explicit output-picture partition.
//!
//! Build a [`ShotLayout`] from the compiled timeline and caller-supplied cuts and
//! GOP limits. Supply a [`ShotCurve`] for each [`Shot`], then call [`ShotLayout::allocate`].
//! For guarded constant-quality HEVC forecasts, use [`HevcGuard`] instead.
//! All alternatives are predictions, even if fitted to real probe encodes.
//! Neither a cut nor a budget match authorizes a keyframe, splice or controller reset.

mod guard;
pub mod ladder;
pub mod quality;
#[cfg(test)]
mod tests;
pub use guard::{GuardError, HevcGuard};

use std::collections::BTreeMap;
use std::ops::Range;

use crate::plan::ExportPlan;
use crate::render_queue::OutputFormat;

// Limit memory independently of the frame count and of the numeric budgets.
// Also bound work when many candidates are pruned and leave tiny frontiers.
const MAX_GROUPS: usize = 65_536;
const MAX_LAYER: usize = 65_536;
const MAX_RETAINED: usize = 262_144;
const MAX_WORK: usize = 4_194_304;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ShotError {
    #[error("shot allocation requires a nonempty inter-frame video timeline")]
    NoVideo,
    #[error("cut {index} is not a strictly increasing interior picture index")]
    InvalidCut { index: usize },
    #[error("GOP ends must partition the output into nonempty groups within shots")]
    InvalidGroups,
    #[error("expected one curve per shot in output order")]
    CurveCount,
    #[error("curve {shot} must match the shot range and contain at least one alternative")]
    InvalidCurve { shot: usize },
    #[error("shot {shot}, alternative {alternative} needs a positive bit estimate for each GOP")]
    InvalidEstimate { shot: usize, alternative: usize },
    #[error("no combination satisfies the video bit, encode-time and per-GOP budgets")]
    Infeasible,
    #[error("shot planning exceeded its input, search or storage limit")]
    LimitExceeded,
    #[error("expected a positive payload for every planned GOP in output order")]
    ObservationMismatch,
}

/// The first group starts at zero. Each subsequent group starts at the previous end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GopCap {
    /// Exclusive output picture index. Include the final, possibly short group.
    pub end: u64,
    /// Independent ceiling on this group's video payload. Unused bits cannot be borrowed.
    pub max_bits: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shot<'a> {
    pub frames: Range<u64>,
    pub gops: &'a [GopCap],
}

#[derive(Debug)]
pub struct ShotLayout<'a> {
    shots: Vec<Shot<'a>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    /// Video payload only. Reserve audio and container overhead separately.
    pub max_bits: u64,
    /// Sum of serial encode work, excluding probes. This is not a wall-clock deadline.
    pub max_encode_us: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShotCurve {
    pub frames: Range<u64>,
    pub alternatives: Vec<RdPoint>,
}

/// A setting and its predicted cost for the entire shot. The caller supplies
/// backend-valid quantizer and preset codes and accounts for all video planes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RdPoint {
    pub qp_base: u8,
    pub preset: u8,
    /// In the same order as [`Shot::gops`]. Do not divide a shot average among groups.
    pub estimated_gop_bits: Vec<u64>,
    pub estimated_encode_us: u64,
    /// Additive loss in the same units across all shots. Lower is better.
    pub estimated_distortion: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Estimate {
    pub bits: u64,
    pub encode_us: u64,
    pub distortion: u128,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection<'a> {
    pub shot: Shot<'a>,
    pub alternative: usize,
    pub point: &'a RdPoint,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ShotPlan<'a> {
    pub selections: Vec<Selection<'a>>,
    pub budget: Budget,
    pub estimate: Estimate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObservedGop {
    /// Exclusive output picture index from the actual encode.
    pub end: u64,
    /// Actual payload size. An empty or missing group is not a measurement.
    pub bits: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObservedTotals {
    pub bits: u128,
    pub encode_us: u64,
    pub excess_bits: u128,
    pub excess_encode_us: u64,
    pub over_cap_groups: usize,
}

impl ShotPlan<'_> {
    /// Compare a complete observation with the original limits. Preserve overruns
    /// even when the aggregate fits. No buffer, packet or timing validation is implied.
    pub fn assess(&self, groups: &[ObservedGop], encode_us: u64) -> Result<ObservedTotals, ShotError> {
        let mut observed = groups.iter();
        let mut bits = 0_u128;
        let mut over_cap_groups = 0;
        for cap in self.selections.iter().flat_map(|selection| selection.shot.gops) {
            let actual = observed.next().filter(|g| g.end == cap.end && g.bits > 0).ok_or(ShotError::ObservationMismatch)?;
            bits += u128::from(actual.bits);
            over_cap_groups += usize::from(actual.bits > cap.max_bits);
        }
        if observed.next().is_some() {
            return Err(ShotError::ObservationMismatch);
        }
        Ok(ObservedTotals {
            bits,
            encode_us,
            excess_bits: bits.saturating_sub(u128::from(self.budget.max_bits)),
            excess_encode_us: encode_us.saturating_sub(self.budget.max_encode_us),
            over_cap_groups,
        })
    }
}

impl<'a> ShotLayout<'a> {
    /// Cuts are the starts of shots after the first, in the output clock after
    /// field handling and pulldown. No detector, default key interval or rounding.
    pub fn new(export: &ExportPlan<'_>, cuts: &[u64], caps: &'a [GopCap]) -> Result<Self, ShotError> {
        let frames = export.frames();
        if frames == 0 || !matches!(export.format(), OutputFormat::H264 | OutputFormat::Hevc | OutputFormat::Av1 | OutputFormat::WebM) {
            return Err(ShotError::NoVideo);
        }
        if caps.len() > MAX_GROUPS || cuts.len() >= MAX_GROUPS {
            return Err(ShotError::LimitExceeded);
        }
        let mut start = 0;
        for (index, &cut) in cuts.iter().enumerate() {
            if cut <= start || cut >= frames {
                return Err(ShotError::InvalidCut { index });
            }
            start = cut;
        }

        let mut shots = Vec::with_capacity(cuts.len() + 1);
        let mut remaining = caps;
        let mut cursor = 0;
        for end in cuts.iter().copied().chain([frames]) {
            let first = cursor;
            let before = remaining;
            while cursor < end {
                let (group, rest) = remaining.split_first().ok_or(ShotError::InvalidGroups)?;
                if group.end <= cursor || group.end > end {
                    return Err(ShotError::InvalidGroups);
                }
                cursor = group.end;
                remaining = rest;
            }
            shots.push(Shot { frames: first..end, gops: &before[..before.len() - remaining.len()] });
        }
        if !remaining.is_empty() {
            return Err(ShotError::InvalidGroups);
        }
        Ok(Self { shots })
    }

    pub fn shots(&self) -> &[Shot<'a>] {
        &self.shots
    }

    /// Exact discrete allocation under additive predictions. Ties prefer fewer
    /// bits, then less time, then the earlier ranked prefix and input alternative.
    /// A search limit never returns a partial plan or an infeasibility verdict.
    pub fn allocate<'b>(&self, curves: &'b [ShotCurve], budget: Budget) -> Result<ShotPlan<'b>, ShotError>
    where
        'a: 'b,
    {
        self.solve(curves, budget, 0, |_, _| Some(0)).map(|(plan, _)| plan)
    }

    /// Ranked passes supply exactly one setting per shot. Check the same
    /// budgets without building a frontier, backtracking or cloning spans.
    #[cfg(any(test, not(target_arch = "wasm32")))]
    pub(crate) fn estimate_fixed(&self, curves: &[ShotCurve], budget: Budget) -> Result<Estimate, ShotError> {
        self.validate(curves)?;
        let mut total = Estimate::default();
        for (shot, (span, curve)) in self.shots.iter().zip(curves).enumerate() {
            let [point] = curve.alternatives.as_slice() else { return Err(ShotError::InvalidCurve { shot }) };
            let bits = point.bits_within_caps(span.gops).ok_or(ShotError::Infeasible)?;
            total = total.extend(bits, point, budget).ok_or(ShotError::Infeasible)?;
        }
        Ok(total)
    }

    fn solve<'b>(
        &self,
        curves: &'b [ShotCurve],
        budget: Budget,
        units: u64,
        cost: impl Fn(usize, &RdPoint) -> Option<u64>,
    ) -> Result<(ShotPlan<'b>, u64), ShotError>
    where
        'a: 'b,
    {
        self.validate(curves)?;
        if let Some(winners) = self.independent(curves, budget, units, &cost) {
            return Ok(winners);
        }
        let mut layers: Vec<Vec<State>> = Vec::with_capacity(self.shots.len());
        let mut work = MAX_WORK;
        let mut room = MAX_RETAINED;
        let root = [State::default()];
        for (index, (shot, curve)) in self.shots.iter().zip(curves).enumerate() {
            let previous = layers.last().map_or(root.as_slice(), Vec::as_slice);
            let layer = advance(previous, shot.gops, curve, budget, &mut work, units, |point| cost(index, point))?;
            room = room.checked_sub(layer.len()).ok_or(ShotError::LimitExceeded)?;
            layers.push(layer);
        }

        // Each retained layer is in objective order. Backtrack from its best final state.
        let &State { total: estimate, spent, .. } = layers.last().and_then(|layer| layer.first()).ok_or(ShotError::Infeasible)?;
        let mut selections = Vec::with_capacity(layers.len());
        let mut index = 0;
        for ((shot, curve), layer) in self.shots.iter().zip(curves).zip(layers).rev() {
            let State { parent, alternative, .. } = layer[index];
            selections.push(Selection { shot: shot.clone(), alternative, point: &curve.alternatives[alternative] });
            index = parent;
        }
        selections.reverse();
        Ok((ShotPlan { selections, budget, estimate }, spent))
    }

    // If each shot's best legal point fits alongside every other winner,
    // their sum attains the unconstrained lower bound. No frontier is needed.
    // A miss proves nothing about feasibility. Retry with the full search.
    fn independent<'b>(
        &self,
        curves: &'b [ShotCurve],
        budget: Budget,
        units: u64,
        cost: &impl Fn(usize, &RdPoint) -> Option<u64>,
    ) -> Option<(ShotPlan<'b>, u64)>
    where
        'a: 'b,
    {
        let mut estimate = Estimate::default();
        let mut spent = 0_u64;
        let mut selections = Vec::with_capacity(self.shots.len());
        for (index, (shot, curve)) in self.shots.iter().zip(curves).enumerate() {
            let (_, bits, _, charge, alternative) = curve
                .alternatives
                .iter()
                .enumerate()
                .filter_map(|(i, point)| {
                    let bits = point.bits_within_caps(shot.gops)?;
                    Some((point.estimated_distortion, bits, point.estimated_encode_us, cost(index, point)?, i))
                })
                .min()?;
            let point = &curve.alternatives[alternative];
            estimate = estimate.extend(bits, point, budget)?;
            spent = spent.checked_add(charge).filter(|&sum| sum <= units)?;
            selections.push(Selection { shot: shot.clone(), alternative, point });
        }
        Some((ShotPlan { selections, budget, estimate }, spent))
    }

    // Validate all curves first, including those beyond an infeasible prefix.
    fn validate(&self, curves: &[ShotCurve]) -> Result<(), ShotError> {
        if curves.len() != self.shots.len() {
            return Err(ShotError::CurveCount);
        }
        let mut room = MAX_WORK;
        for (shot, (span, curve)) in self.shots.iter().zip(curves).enumerate() {
            if curve.frames != span.frames || curve.alternatives.is_empty() {
                return Err(ShotError::InvalidCurve { shot });
            }
            for (alternative, point) in curve.alternatives.iter().enumerate() {
                room = room.checked_sub(span.gops.len()).ok_or(ShotError::LimitExceeded)?;
                if point.estimated_gop_bits.len() != span.gops.len() || point.estimated_gop_bits.contains(&0) {
                    return Err(ShotError::InvalidEstimate { shot, alternative });
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Default)]
struct State {
    total: Estimate,
    spent: u64,
    parent: usize,
    alternative: usize,
}

impl RdPoint {
    fn bits_within_caps(&self, caps: &[GopCap]) -> Option<u64> {
        let mut total = 0_u64;
        for (&bits, cap) in self.estimated_gop_bits.iter().zip(caps) {
            if bits > cap.max_bits {
                return None;
            }
            total = total.checked_add(bits)?;
        }
        Some(total)
    }
}

impl Estimate {
    fn extend(self, shot_bits: u64, point: &RdPoint, budget: Budget) -> Option<Self> {
        let bits = self.bits.checked_add(shot_bits)?;
        let encode_us = self.encode_us.checked_add(point.estimated_encode_us)?;
        if bits > budget.max_bits || encode_us > budget.max_encode_us {
            return None;
        }
        // At most MAX_GROUPS shots, each contributing at most u64::MAX.
        let distortion = self.distortion + u128::from(point.estimated_distortion);
        Some(Self { bits, encode_us, distortion })
    }
}

fn advance(
    previous: &[State],
    caps: &[GopCap],
    curve: &ShotCurve,
    budget: Budget,
    work: &mut usize,
    units: u64,
    cost: impl Fn(&RdPoint) -> Option<u64>,
) -> Result<Vec<State>, ShotError> {
    let mut next = Vec::new();
    for (alternative, point) in curve.alternatives.iter().enumerate() {
        // Overflow here or in a prefix exceeds even a u64::MAX budget. Discard
        // only that combination.
        let Some(bits) = point.bits_within_caps(caps) else { continue };
        let Some(charge) = cost(point) else { continue };
        *work = work.checked_sub(previous.len()).ok_or(ShotError::LimitExceeded)?;
        for (parent, prefix) in previous.iter().enumerate() {
            let Some(total) = prefix.total.extend(bits, point, budget) else { continue };
            let Some(spent) = prefix.spent.checked_add(charge).filter(|&sum| sum <= units) else { continue };
            if next.len() == MAX_LAYER {
                return Err(ShotError::LimitExceeded);
            }
            next.push(State { total, spent, parent, alternative });
        }
    }
    if next.is_empty() {
        return Err(ShotError::Infeasible);
    }
    prune(&mut next);
    Ok(next)
}

// Scan in objective order. A cheaper prefix can dominate only if it also
// leaves at least as much QP allowance. Index the bit/time frontiers by
// compressed QP spend in a Fenwick tree. Each query visits the disjoint
// intervals covering all spends <= this one. Keep the old one-map fast path
// for unconstrained searches and layers with a single possible spend.
fn prune(states: &mut Vec<State>) {
    states.sort_unstable_by_key(|s| (s.total.distortion, s.total.bits, s.total.encode_us, s.spent, s.parent, s.alternative));
    if states.iter().all(|state| state.spent == states[0].spent) {
        let mut fastest = BTreeMap::new();
        states.retain(|state| record(&mut fastest, state.total));
    } else {
        let mut spends: Vec<_> = states.iter().map(|s| s.spent).collect();
        spends.sort_unstable();
        spends.dedup();
        let mut tree = vec![BTreeMap::new(); spends.len()];
        states.retain(|state| {
            let rank = spends.partition_point(|&value| value <= state.spent);
            let mut i = rank;
            while i > 0 {
                if dominated(&tree[i - 1], state.total) {
                    return false;
                }
                i &= i - 1;
            }
            i = rank;
            while i <= tree.len() {
                record(&mut tree[i - 1], state.total);
                i += i & i.wrapping_neg();
            }
            true
        });
    }
    states.shrink_to_fit();
}

fn dominated(fastest: &BTreeMap<u64, u64>, total: Estimate) -> bool {
    fastest.range(..=total.bits).next_back().is_some_and(|(_, &time)| time <= total.encode_us)
}

// For each bit allowance store the least time seen as breakpoints of a
// decreasing step function. Losing a breakpoint does not evict a state.
fn record(fastest: &mut BTreeMap<u64, u64>, total: Estimate) -> bool {
    if dominated(fastest, total) {
        return false;
    }
    while let Some((&cost, &time)) = fastest.range(total.bits..).next() {
        if time < total.encode_us {
            break;
        }
        fastest.remove(&cost);
    }
    fastest.insert(total.bits, total.encode_us);
    true
}
