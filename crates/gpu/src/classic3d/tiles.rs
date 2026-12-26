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
