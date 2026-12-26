//! Bounds of drawable Classic planes, after camera projection and shutter union.
//! At most one fragment survives per plane at a given output pixel.

#[derive(Clone, Copy, Default)]
struct Interval {
    /// Active boxes covering this entire interval, excluding its ancestors.
    covers: usize,
    /// Largest number at one position, including contributions below us.
    peak: usize,
}

fn update(nodes: &mut [Interval], at: usize, [lo, hi]: [usize; 2], span: [usize; 2], enter: bool) {
    if span[0] <= lo && hi <= span[1] {
        if enter {
            nodes[at].covers += 1;
            nodes[at].peak += 1;
        } else {
            nodes[at].covers -= 1;
            nodes[at].peak -= 1;
        }
        return;
    }
    let mid = lo.midpoint(hi);
    let left = 2 * at;
    if span[0] < mid {
        update(nodes, left, [lo, mid], span, enter);
    }
    if mid < span[1] {
        update(nodes, left + 1, [mid, hi], span, enter);
    }
    nodes[at].peak = nodes[at].covers + nodes[left].peak.max(nodes[left + 1].peak);
}

/// Sweep x edges with a range maximum on compressed y intervals. A large
/// background may intersect every glyph without any glyphs overlapping.
/// At a shared edge, departures sort before arrivals (half-open boxes).
pub(super) fn max_overlap(boxes: &[[i64; 4]]) -> usize {
    let mut events = Vec::with_capacity(2 * boxes.len());
    let mut ys = Vec::with_capacity(2 * boxes.len());
    for &[x0, y0, x1, y1] in boxes {
        if x0 < x1 && y0 < y1 {
            events.push((x0, true, y0, y1));
            events.push((x1, false, y0, y1));
            ys.extend([y0, y1]);
        }
    }
    if events.is_empty() {
        return 0;
    }
    events.sort_unstable();
    ys.sort_unstable();
    ys.dedup();
    let end = ys.len() - 1;
    let mut nodes = vec![Interval::default(); 2 * end.next_power_of_two()];
    let mut peak = 0;
    for (_, enter, y0, y1) in events {
        let span = [y0, y1].map(|y| ys.partition_point(|&v| v < y));
        update(&mut nodes, 1, [0, end], span, enter);
        peak = peak.max(nodes[1].peak);
    }
    peak
}

#[cfg(test)]
mod tests {
    use super::max_overlap;
    use crate::classic3d::MAX_FRAGS;

    #[test]
    fn disjoint_glyphs_over_a_background_fit_but_true_overflow_does_not() {
        let mut boxes = vec![[0, 0, 512, 32]];
        boxes.extend((0..128).map(|i| [i * 4, 0, i * 4 + 4, 32]));
        assert_eq!(max_overlap(&boxes), 2);
        boxes.extend(std::iter::repeat_n([3, 4, 5, 8], MAX_FRAGS - 2));
        assert_eq!(max_overlap(&boxes), MAX_FRAGS);
        boxes.push([4, 7, 16, 9]);
        assert!(max_overlap(&boxes) > MAX_FRAGS);
    }

    #[test]
    fn sweep_agrees_with_each_pixel_in_small_irregular_piles() {
        let mut boxes = vec![[1, 2, 1, 5], [4, 5, 7, 5]];
        for i in 0..80 {
            let x = (i * 7 + i / 3) % 13;
            let y = (i * 11 + i / 4) % 9;
            boxes.push([x, y, (x + i % 7).min(13), (y + i % 5).min(9)]);
            let brute = (0..13)
                .flat_map(|x| (0..9).map(move |y| (x, y)))
                .map(|(x, y)| boxes.iter().filter(|b| b[0] <= x && x < b[2] && b[1] <= y && y < b[3]).count())
                .max()
                .unwrap();
            assert_eq!(max_overlap(&boxes), brute, "prefix {i}");
        }
    }
}
