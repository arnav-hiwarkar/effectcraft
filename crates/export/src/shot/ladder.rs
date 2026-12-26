//! Select independently encoded AV1 shots using full-display decoded errors.
//! A choice is valid only for the measured segment bytes. This planner does
//! not authorize changing an active encoder's reference or rate history.

use std::ops::Range;

use crate::jnd::Class;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Setting {
    /// SVT constant QP, distinct from an AV1 base quantizer index.
    pub qp: u8,
    /// 8 disables horizontal super-resolution. 9..=16 select a fixed ratio.
    pub denom: u8,
}

impl Setting {
    fn valid(self) -> bool {
        (8..=16).contains(&self.denom) && self.qp <= 63
    }

    /// AV1 superres_params rounds the coded width. Height stays unchanged.
    pub fn coded_width(self, display: u32) -> Option<u32> {
        if display == 0 || !self.valid() {
            return None;
        }
        let d = u64::from(self.denom);
        Some(((u64::from(display) * 8 + d / 2) / d) as u32)
    }
}

/// Per-plane mean absolute error in thousandths of an 8-bit code value,
/// measured against the source at display resolution, in presentation order.
pub type ErrorFrame = [u32; 3];

#[derive(Clone, Debug)]
pub struct Trial {
    pub setting: Setting,
    pub bytes: u64,
    pub errors: Vec<ErrorFrame>,
}

#[derive(Debug)]
pub struct Segment {
    pub frames: Range<u64>,
    pub class: Class,
    /// First trial is the uniform, full-width control. Include every frame.
    pub trials: Vec<Trial>,
}

#[derive(Clone, Copy, Debug)]
pub struct Guard {
    /// Worst additional error on any plane of any frame.
    pub max_loss: u32,
    /// Largest change in signed loss relative to the control, per plane.
    pub max_jump: u32,
    /// Include every pair across these many frames on each side of a cut.
    pub edge_frames: usize,
    pub max_qp_step: u8,
    pub max_denom_step: u8,
    /// Rank small wins below a stable sequence. Never counted as file bytes.
    pub switch_penalty_bytes: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Selection {
    /// One trial index in each input segment, in order.
    pub trials: Vec<usize>,
    pub bytes: u128,
    pub control_bytes: u128,
    pub switches: usize,
}

#[derive(Clone, Copy, Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("expected a complete partition and one uniform full-width control per segment")]
    Partition,
    #[error("invalid setting, payload or decoded error coverage in segment {0}")]
    Trial(usize),
    #[error("shot ladder input or seam search exceeds the supported bounds")]
    Limit,
}

type Delta = [i64; 3];

#[derive(Clone, Copy)]
struct Edge {
    min: Delta,
    max: Delta,
}

impl Edge {
    fn new() -> Self {
        Self { min: [i64::MAX; 3], max: [i64::MIN; 3] }
    }

    fn add(&mut self, frame: Delta) {
        for (i, value) in frame.into_iter().enumerate() {
            self.min[i] = self.min[i].min(value);
            self.max[i] = self.max[i].max(value);
        }
    }

    fn meets(self, other: Self, limit: u32) -> bool {
        (0..3).all(|i| self.max[i] - other.min[i] <= i64::from(limit) && other.max[i] - self.min[i] <= i64::from(limit))
    }
}

struct Candidate {
    setting: Setting,
    head: Edge,
    tail: Edge,
}

impl Guard {
    fn candidate(self, trial: &Trial, control: &Trial) -> Option<Candidate> {
        let mut head = Edge::new();
        let mut tail = Edge::new();
        let mut last: Option<Delta> = None;
        for (i, (frame, reference)) in trial.errors.iter().zip(&control.errors).enumerate() {
            let delta: Delta = std::array::from_fn(|p| i64::from(frame[p]) - i64::from(reference[p]));
            if delta.iter().any(|&d| d > i64::from(self.max_loss))
                || last.is_some_and(|before| (0..3).any(|p| delta[p].abs_diff(before[p]) > u64::from(self.max_jump)))
            {
                return None;
            }
            if i < self.edge_frames {
                head.add(delta);
            }
            if trial.errors.len() - i <= self.edge_frames {
                tail.add(delta);
            }
            last = Some(delta);
        }
        Some(Candidate { setting: trial.setting, head, tail })
    }

    fn joins(self, left: &Candidate, right: &Candidate) -> bool {
        left.setting.qp.abs_diff(right.setting.qp) <= self.max_qp_step
            && left.setting.denom.abs_diff(right.setting.denom) <= self.max_denom_step
            && left.tail.meets(right.head, self.max_jump)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Path {
    cost: u128,
    switches: usize,
    bytes: u128,
    parent: usize,
}

/// Minimize measured bytes plus switching penalties. Keep the best prefix
/// ending at *each* trial, since a cheaper neighbor may fail the next seam.
/// The uniform control is always feasible. No partial timeline is returned.
pub fn select(frames: u64, segments: &[Segment], guard: Guard) -> Result<Selection, Error> {
    if segments.is_empty() || frames == 0 || guard.edge_frames == 0 {
        return Err(Error::Partition);
    }
    if segments.len() > 4096 {
        return Err(Error::Limit);
    }
    let mut work = super::MAX_WORK;
    let mut cursor = 0;
    let mut baseline = None;
    let mut control_bytes = 0_u128;
    let mut previous: Vec<Option<(Candidate, Path)>> = Vec::new();
    let mut parents = Vec::with_capacity(segments.len());
    for (index, segment) in segments.iter().enumerate() {
        let control = segment.trials.first().ok_or(Error::Partition)?;
        if segment.frames.start != cursor
            || segment.frames.end <= cursor
            || segment.frames.end > frames
            || control.setting.denom != 8
            || *baseline.get_or_insert(control.setting) != control.setting
        {
            return Err(Error::Partition);
        }
        if segment.trials.len() > 64 {
            return Err(Error::Limit);
        }
        let length = usize::try_from(segment.frames.end - cursor).map_err(|_| Error::Limit)?;
        cursor = segment.frames.end;
        control_bytes += u128::from(control.bytes);
        let mut next = Vec::with_capacity(segment.trials.len());
        for (slot, trial) in segment.trials.iter().enumerate() {
            work = work.checked_sub(length).and_then(|n| n.checked_sub(previous.len())).ok_or(Error::Limit)?;
            if !trial.setting.valid() || trial.bytes == 0 || trial.errors.len() != length {
                return Err(Error::Trial(index));
            }
            if slot != 0 && !matches!(segment.class, Class::Blur | Class::Background) {
                next.push(None);
                continue;
            }
            let Some(candidate) = guard.candidate(trial, control) else {
                next.push(None);
                continue;
            };
            let bytes = u128::from(trial.bytes);
            let path = if previous.is_empty() {
                Some(Path { cost: bytes, switches: 0, bytes, parent: 0 })
            } else {
                previous
                    .iter()
                    .enumerate()
                    .filter_map(|(parent, entry)| {
                        let (left, prefix) = entry.as_ref()?;
                        if !guard.joins(left, &candidate) {
                            return None;
                        }
                        let switch = left.setting != candidate.setting;
                        Some(Path {
                            cost: prefix.cost + bytes + if switch { u128::from(guard.switch_penalty_bytes) } else { 0 },
                            switches: prefix.switches + usize::from(switch),
                            bytes: prefix.bytes + bytes,
                            parent,
                        })
                    })
                    .min()
            };
            next.push(path.map(|p| (candidate, p)));
        }
        parents.push(next.iter().map(|entry| entry.as_ref().map(|(_, p)| p.parent)).collect::<Vec<_>>());
        previous = next;
    }
    if cursor != frames {
        return Err(Error::Partition);
    }
    let (best, mut slot) = previous.iter().enumerate().filter_map(|(i, entry)| entry.as_ref().map(|(_, p)| (*p, i))).min().ok_or(Error::Partition)?;
    let mut trials = Vec::with_capacity(segments.len());
    for layer in parents.iter().rev() {
        trials.push(slot);
        slot = layer.get(slot).copied().flatten().ok_or(Error::Partition)?;
    }
    trials.reverse();
    Ok(Selection { trials, bytes: best.bytes, control_bytes, switches: best.switches })
}

#[cfg(test)]
mod tests {
    use super::*;

    const GUARD: Guard = Guard { max_loss: 80, max_jump: 50, edge_frames: 2, max_qp_step: 4, max_denom_step: 4, switch_penalty_bytes: 2 };

    fn segment(start: u64, denom: u8, bytes: u64) -> Segment {
        let control = Trial { setting: Setting { qp: 30, denom: 8 }, bytes: 100, errors: vec![[500; 3]; 3] };
        let scaled = Trial { setting: Setting { qp: 32, denom }, bytes, errors: vec![[520; 3]; 3] };
        Segment { class: Class::Blur, frames: start..start + 3, trials: vec![control, scaled] }
    }

    #[test]
    fn bridge_survives_a_cheaper_prefix_and_protected_text_forces_full_width() {
        let mut shots = [segment(0, 16, 10), segment(3, 12, 90), segment(6, 12, 1)];
        shots[2].class = Class::Text;
        let plan = select(9, &shots, GUARD).unwrap();
        assert_eq!(plan.trials, [1, 1, 0]);
        assert!(plan.bytes < plan.control_bytes);
        // Without the middle step the first reduction cannot reach the text.
        shots[1].trials[1].setting.qp = 40;
        let fallback = select(9, &shots, GUARD).unwrap();
        assert_eq!(fallback.bytes, fallback.control_bytes);
    }

    #[test]
    fn check_both_sides_of_the_cut_and_each_chroma_plane_against_its_own_control() {
        let mut shots = [segment(0, 10, 40), segment(3, 10, 50)];
        for trial in &mut shots[1].trials {
            trial.errors.fill([3000; 3]);
        }
        // A natural jump in source complexity does not trigger the guard.
        assert_eq!(select(6, &shots, GUARD).unwrap().trials, [1, 1]);
        // Last and first errors agree. A two-frame chroma swing across the
        // cut is hidden by both those endpoints and the shot averages.
        shots[0].trials[1].errors[1][2] = 550;
        shots[1].trials[1].errors[1][2] = 2960;
        assert_eq!(select(6, &shots, GUARD).unwrap().trials, [1, 0]);
        shots[0].trials[1].errors[1][2] = 600;
        assert_eq!(select(6, &shots, GUARD).unwrap().trials, [0, 1]);
    }

    #[test]
    fn avoid_a_brief_quality_excursion_even_if_it_saves_bytes() {
        let mut shots = [segment(0, 10, 10), segment(3, 10, 98), segment(6, 10, 10)];
        shots[0].class = Class::Unknown;
        shots[2].class = Class::Face;
        let stable = select(9, &shots, GUARD).unwrap();
        let unpenalized = select(9, &shots, Guard { switch_penalty_bytes: 0, ..GUARD }).unwrap();
        assert!(stable.switches < unpenalized.switches);
        assert!(stable.bytes > unpenalized.bytes);
        assert_eq!(stable.bytes, stable.control_bytes);
    }

    #[test]
    fn never_return_a_partial_or_misaligned_ladder() {
        let mut shots = [segment(0, 10, 40), segment(3, 10, 30)];
        assert_eq!(select(7, &shots, GUARD), Err(Error::Partition));
        shots[1].trials[1].errors.pop();
        assert_eq!(select(6, &shots, GUARD), Err(Error::Trial(1)));
        assert_eq!(Setting { qp: 28, denom: 16 }.coded_width(1919), Some(960));
        assert!(Setting { qp: 28, denom: 17 }.coded_width(1920).is_none());
    }
}
