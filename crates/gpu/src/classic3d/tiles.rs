//! Ordered candidates per Classic 3D compute workgroup. Shadow rays still
//! consult the entire caster list, including planes outside the camera.

/// Match the workgroup shape of classic3d.wgsl.
pub(super) const SIDE: u32 = 16;
const MAX_WORDS: usize = 1 << 20;

#[derive(Clone, Copy)]
struct Tiles {
    plane: u32,
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
}

impl Tiles {
    fn cells(self, columns: usize) -> impl Iterator<Item = usize> {
        (self.y0..self.y1).flat_map(move |y| (self.x0..self.x1).map(move |x| y * columns + x))
    }
}

/// Append one offset per workgroup plus a final sentinel, then the plane
/// indices for each group. Offsets are absolute words in the caster binding.
/// Declining this optimization keeps the original all-plane GPU loop.
pub(super) fn append(
    binding: &mut Vec<u8>,
    output: (u32, u32),
    bounds: impl Iterator<Item = (usize, [i64; 4])>,
    limit: u64,
) -> Option<u32> {
    let (w, h) = output;
    let (columns, rows) = (w.div_ceil(SIDE) as usize, h.div_ceil(SIDE) as usize);
    let cells = columns.checked_mul(rows)?;
    let prefix = binding.len() / size_of::<u32>();
    let capacity = usize::try_from(limit / 4).unwrap_or(usize::MAX).min(u32::MAX as usize);
    let budget = capacity.checked_sub(prefix)?.min(MAX_WORDS);
    if cells == 0 || cells >= budget {
        return None;
    }
    let mut spans = Vec::new();
    let mut visits = 0usize;
    for (plane, [x0, y0, x1, y1]) in bounds {
        let x = |v: i64| v.clamp(0, i64::from(w)) as u32;
        let y = |v: i64| v.clamp(0, i64::from(h)) as u32;
        if x(x0) >= x(x1) || y(y0) >= y(y1) {
            continue;
        }
        let span = Tiles {
            plane: u32::try_from(plane).ok()?,
            x0: (x(x0) / SIDE) as usize,
            y0: (y(y0) / SIDE) as usize,
            x1: x(x1).div_ceil(SIDE) as usize,
            y1: y(y1).div_ceil(SIDE) as usize,
        };
        visits = visits.checked_add((span.x1 - span.x0) * (span.y1 - span.y0))?;
        if visits > budget - cells - 1 {
            return None;
        }
        spans.push(span);
    }
    // Charge the table as well as every reference. Small or mostly full
    // runs do less work with the direct loop and no additional upload.
    let words = cells + 1 + visits;
    if spans.len() < 8 || words > cells.saturating_mul(spans.len()) / 2 {
        return None;
    }
    let mut positions = vec![0usize; cells];
    for span in &spans {
        for cell in span.cells(columns) {
            positions[cell] += 1;
        }
    }
    // Complete the capacity checks before changing the binding.
    let start = prefix + cells + 1;
    let end = start + visits;
    let bytes = end.checked_mul(4)?;
    binding.try_reserve_exact(words * 4).ok()?;
    let mut cursor = start;
    for position in &mut positions {
        binding.extend_from_slice(&(cursor as u32).to_le_bytes());
        let count = *position;
        *position = cursor;
        cursor += count;
    }
    binding.extend_from_slice(&(end as u32).to_le_bytes());
    binding.resize(bytes, 0);
    for span in spans {
        for cell in span.cells(columns) {
            let offset = positions[cell] * 4;
            binding[offset..offset + 4].copy_from_slice(&span.plane.to_le_bytes());
            positions[cell] += 1;
        }
    }
    Some(columns as u32)
}

#[cfg(test)]
mod tests {
    use super::{SIDE, append};

    #[test]
    fn odd_frame_cells_keep_the_direct_loop_order_and_caster_prefix() {
        let (w, h) = (193, 97);
        let mut planes = vec![(1, [-2, -5, 204, 120]), (3, [192, 96, 193, 97]), (4, [0, 0, 16, 16]), (5, [16, 16, 32, 32])];
        // Gaps in the plane ids stand for non-drawing shadow casters.
        for i in 0..80 {
            let (x, y) = (i * 53 % 201 - 4, i * 29 % 101 - 2);
            planes.push((7 + i as usize * 2, [x, y, x + 9, y + 6]));
        }
        let prefix = [0u32, 2, 6];
        let mut bytes: Vec<_> = prefix.into_iter().flat_map(u32::to_le_bytes).collect();
        let original = bytes.clone();
        let columns = append(&mut bytes, (w, h), planes.iter().copied(), u64::MAX).unwrap();
        let words: Vec<_> = bytes.chunks_exact(4).map(|v| u32::from_le_bytes(v.try_into().unwrap())).collect();
        assert_eq!(&words[..prefix.len()], &prefix);
        for ty in 0..h.div_ceil(SIDE) {
            for tx in 0..columns {
                let x = i64::from(tx * SIDE);
                let y = i64::from(ty * SIDE);
                let right = i64::from(((tx + 1) * SIDE).min(w));
                let bottom = i64::from(((ty + 1) * SIDE).min(h));
                let expected: Vec<_> = planes
                    .iter()
                    .filter(|(_, b)| b[0] < right && x < b[2] && b[1] < bottom && y < b[3])
                    .map(|(i, _)| *i as u32)
                    .collect();
                let at = prefix.len() + (ty * columns + tx) as usize;
                assert_eq!(&words[words[at] as usize..words[at + 1] as usize], expected.as_slice());
            }
        }
        let mut short = original.clone();
        assert!(append(&mut short, (w, h), planes.iter().copied(), bytes.len() as u64 - 1).is_none());
        assert_eq!(short, original);
        let dense = (0..20).map(|i| (i, [0, 0, i64::from(w), i64::from(h)]));
        assert!(append(&mut short, (w, h), dense, u64::MAX).is_none());
        assert_eq!(short, original);
    }
}
