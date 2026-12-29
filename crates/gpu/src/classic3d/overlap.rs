//! Second chance for runs where one large plane intersects many disjoint cards.

/// The shader averages motion samples before inserting at most one fragment per
/// drawn plane into its fixed-size array (`MAX_FRAGS` in classic3d.wgsl).
pub(crate) const MAX_FRAGS: usize = 32;

pub(crate) fn fits(boxes: &[[i64; 4]], (w, h): (u32, u32)) -> bool {
    // Bound the extra quadratic work. In this viewport every pixel coordinate
    // and clipped edge is exact in shader f32. Rounding any more distant edge
    // cannot move it past a viewport boundary.
    if boxes.len() > 1024 || w.max(h) > 1 << 24 {
        return false;
    }
    let mut edges = Vec::new();
    if edges.try_reserve_exact(2 * boxes.len()).is_err() {
        return false;
    }
    for &[left, top, right, bottom] in boxes {
        let (x0, x1) = (left.max(0), right.min(i64::from(w)));
        let (y0, y1) = (top.max(0), bottom.min(i64::from(h)));
        if x0 < x1 && y0 < y1 {
            edges.push((y0, 1i32, x0, x1));
            edges.push((y1, -1, x0, x1));
        }
    }
    // A maximum occurs at the left edge of some box. Scan the y events
    // covering each such column, ending before starting at ties ([lo, hi)).
    edges.sort_unstable();
    for &(_, event, x, _) in &edges {
        if event < 0 {
            continue;
        }
        let mut depth = 0;
        for &(_, delta, x0, x1) in &edges {
            if x0 <= x && x < x1 {
                depth += delta;
                if depth > MAX_FRAGS as i32 {
                    return false;
                }
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separated_cards_fit_but_one_pixel_of_overflow_declines() {
        let mut boxes = vec![[i64::MIN, i64::MIN, i64::MAX, i64::MAX]];
        for i in 0..32 {
            let (x, y) = (i % 8, i / 8);
            boxes.push([x, y, x + 1, y + 1]);
        }
        assert!(fits(&boxes, (8, 4)));
        boxes[1..].fill([7, 3, 9, 5]);
        boxes[1] = [8, 3, 9, 5];
        assert!(fits(&boxes, (8, 4)));
        assert!(!fits(&boxes, (9, 4)));
    }

    #[test]
    fn unproven_coordinates_and_excess_work_keep_the_cpu_fallback() {
        let mut boxes = vec![[0, 0, 4096, 2]];
        boxes.extend((0..1024).map(|x| [x, 0, x + 1, 1]));
        assert!(!fits(&boxes, (4096, 2)));
        boxes.pop();
        assert!(fits(&boxes, (4096, 2)));
        assert!(!fits(&boxes, ((1 << 24) + 1, 2)));
    }

    #[test]
    fn depth_agrees_with_shader_pixel_oracle() {
        // Bias towards the threshold with full-frame planes, then vary
        // clipped, empty, adjacent and intersecting rectangles independently.
        let mut seed = 1u32;
        let mut coord = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            i64::from(seed >> 28) - 4
        };
        for i in 0..1024 {
            let mut boxes = vec![[0, 0, 8, 7]; MAX_FRAGS - i % 5];
            boxes.extend((0..24).map(|_| [coord(), coord(), coord(), coord()]));
            let expected = (0..7).all(|y| {
                (0..8).all(|x| {
                    let (x, y) = (x as f32, y as f32);
                    boxes
                        .iter()
                        .filter(|b| {
                            let [x0, y0, x1, y1] = b.map(|v| v as f64 as f32);
                            x >= x0 && x < x1 && y >= y0 && y < y1
                        })
                        .count()
                        <= MAX_FRAGS
                })
            });
            assert_eq!(fits(&boxes, (8, 7)), expected, "case {i}");
        }
    }
}
