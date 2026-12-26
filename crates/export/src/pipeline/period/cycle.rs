//! A short pose loop can visit more closed-group phases than the rolling
//! dictionary can retain. Keep exact center samples until the first ordinary
//! hit. On a complete miss, find a repeating suffix without sampling again.

use super::{Comp, Hit, Sample, storage};

pub(super) struct History {
    keyint: usize,
    width: usize,
    groups: usize,
    slots: usize,
    inputs: Vec<Sample>,
    borders: Vec<usize>,
}

impl History {
    pub(super) fn new(comp: &Comp, total: u64, keyint: u64, slots: usize, room: &mut usize) -> Option<Self> {
        let groups = (total / keyint) as usize;
        // Two entire cycles must fit outside the window. Center samples
        // alone are never evidence for a moving shutter or a matte.
        if groups / 2 <= slots
            || comp.layers.iter().any(|layer| {
                layer.switches.motion_blur || layer.track_matte.is_some() || layer.preserve_transparency || layer.blend_mode != Default::default()
            })
        {
            return None;
        }
        let keyint = keyint as usize;
        let width = keyint.checked_mul(comp.layers.len())?;
        let inputs = storage(groups.checked_mul(width)?, room)?;
        let borders = storage(groups, room)?;
        Some(Self { keyint, width, groups, slots, inputs, borders })
    }

    pub(super) fn record(&mut self, group: &[Sample]) {
        self.inputs.extend_from_slice(group);
    }

    pub(super) fn replay(mut self, hits: &mut Vec<Hit>) {
        if self.inputs.len() != self.groups * self.width || !hits.is_empty() {
            return;
        }
        let Some((period, repeats)) = suffix(&self.inputs, self.width, self.slots, &mut self.borders) else { return };
        // No earlier hits, so the original cycle's timeline and fresh mux
        // indices coincide. Every later pass refers directly to that cycle.
        let captured = (self.groups - repeats) * self.keyint;
        let start = captured - period * self.keyint;
        for i in 0..repeats {
            hits.push(Hit { at: (captured + i * self.keyint) as u64, source: start + (i % period) * self.keyint, captured });
        }
    }
}

// Compute the prefix function backwards by whole groups. A length-b border
// of n reversed groups means the last b forward groups equal their neighbors
// n-b groups earlier. The induction over this overlap also proves a partial
// last pass. An arbitrary intro can precede the selected suffix.
fn suffix(inputs: &[Sample], width: usize, slots: usize, borders: &mut Vec<usize>) -> Option<(usize, usize)> {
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
