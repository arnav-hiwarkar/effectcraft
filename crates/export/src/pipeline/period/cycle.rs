//! A short pose loop can visit more closed-group phases than the rolling
//! dictionary can retain. Keep the exact center samples of ordinary misses
//! and find a repeating suffix after the final hit without sampling again.

use super::{Comp, Hit, storage};

pub(super) struct History<T> {
    keyint: usize,
    width: usize,
    groups: usize,
    slots: usize,
    inputs: Vec<T>,
    borders: Vec<usize>,
}

impl<T: Copy + PartialEq> History<T> {
    pub(super) fn new(comp: &Comp, total: u64, keyint: u64, slots: usize, room: &mut usize) -> Option<Self> {
        let groups = (total / keyint) as usize;
        // Two entire cycles must fit outside the window. Center samples
        // alone are never evidence for a moving shutter or a matte.
        if groups / 2 <= slots
            || comp
                .layers
                .iter()
                .any(|layer| layer.switches.motion_blur || layer.track_matte.is_some() || layer.preserve_transparency || layer.blend_mode != Default::default())
        {
            return None;
        }
        let keyint = keyint as usize;
        let width = keyint.checked_mul(comp.layers.len())?;
        let inputs = storage(groups.checked_mul(width)?, room)?;
        let borders = storage(groups, room)?;
        Some(Self { keyint, width, groups, slots, inputs, borders })
    }

    pub(super) fn record(&mut self, group: &[T]) {
        self.inputs.extend_from_slice(group);
    }

    pub(super) fn replay(mut self, hits: &mut Vec<Hit>) {
        let fresh = self.groups - hits.len();
        if self.inputs.len() != fresh * self.width {
            return;
        }
        // Restrict the search to a contiguous fresh run. Older hits shift
        // the mux offset but cannot be sources or be crossed by the proof.
        let first = hits.last().map_or(0, |hit| hit.at as usize / self.keyint + 1);
        let run = self.groups - first;
        if run / 2 <= self.slots {
            return;
        }
        let inputs = &self.inputs[(fresh - run) * self.width..];
        let Some((period, repeats)) = suffix(inputs, self.width, self.slots, &mut self.borders) else { return };
        let captured = (fresh - repeats) * self.keyint;
        let start = captured - period * self.keyint;
        for i in 0..repeats {
            let at = ((self.groups - repeats + i) * self.keyint) as u64;
            hits.push(Hit { at, source: start + (i % period) * self.keyint, captured });
        }
    }
}

// Compute the prefix function backwards by whole groups. A length-b border
// of n reversed groups means the last b forward groups equal their neighbors
// n-b groups earlier. The induction over this overlap also proves a partial
// last pass. An arbitrary intro can precede the selected suffix.
fn suffix<T: PartialEq>(inputs: &[T], width: usize, slots: usize, borders: &mut Vec<usize>) -> Option<(usize, usize)> {
    let groups = inputs.len() / width;
    let group = |i: usize| {
        let end = (groups - i) * width;
        &inputs[end - width..end]
    };
    let mut best = None;
    borders.push(0);
    for i in 1..groups {
        let next = group(i);
        let mut matched = borders[i - 1];
        while matched > 0 && group(matched) != next {
            matched = borders[matched - 1];
        }
        if group(matched) == next {
            matched += 1;
        }
        borders.push(matched);
        let period = i + 1 - matched;
        if period > slots && matched >= period && best.is_none_or(|(_, saved)| saved < matched) {
            best = Some((period, matched));
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_eleven_later_passes_point_into_the_first_fresh_rotation_after_an_intro_hit() {
        let k = 30;
        let phases = 11;
        let groups = 2 + 12 * phases;
        let mut history = History { keyint: k, width: k, groups, slots: 256 / k, inputs: Vec::new(), borders: Vec::new() };
        let mut hits = vec![Hit { at: k as u64, source: 0, captured: k }];
        history.record(&vec![(true, [99, 0, 0]); k]);
        for i in 0..groups - 2 {
            let group: Vec<_> = (0..k).map(|j| (true, [((i * k + j) % phases) as u64, 0, 0])).collect();
            history.record(&group);
        }
        history.replay(&mut hits);
        assert_eq!(hits.len(), 1 + 11 * phases);
        for (i, hit) in hits[1..].iter().enumerate() {
            assert_eq!(hit.at as usize, (2 + phases + i) * k);
            assert_eq!(hit.captured, (1 + phases) * k);
            assert_eq!(hit.source, (1 + i % phases) * k);
        }
    }

    #[test]
    fn the_border_requires_every_layer_sample_and_ignores_only_an_unmatched_intro() {
        let sample = |x: u64| (true, [x, 0, 0]);
        let mut groups = Vec::new();
        // Endpoints agree across every group. Only the middle sample differs.
        for x in [9, 0, 1, 2, 0, 1, 2, 0, 1] {
            groups.extend([sample(0), sample(x), sample(0)]);
        }
        assert_eq!(suffix(&groups, 3, 2, &mut Vec::new()), Some((3, 5)));
        groups[7 * 3 + 1].0 = false;
        assert_eq!(suffix(&groups, 3, 2, &mut Vec::new()), None);
    }
}
