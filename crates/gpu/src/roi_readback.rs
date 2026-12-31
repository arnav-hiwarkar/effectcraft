//! Advisory pair planning for independent CPU reads of one frozen RGBA32F GPU image.
//! Never batch across writes, CPU dependencies or residency barriers.

use crate::readback::Layout;

/// Coordinates are [x, y, width, height] in source pixels.
type Rect = [u32; 4];

#[derive(Debug, PartialEq, Eq)]
pub enum Decline {
    UnknownSource,
    DifferentVersion,
    InvalidRegion,
    BufferBudget,
    ExtraPixels,
    NoMapSavings,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Plan {
    pub download: Rect,
    /// Input order, relative to the downloaded image.
    pub crops: [Rect; 2],
    pub saved_map_bytes: u64,
}

/// Version tokens must identify both the allocation and its contents within this
/// batch. Pass None unless the source and independent input footprints are proven.
/// Supply expanded source regions for neighbourhood filters, never output bounds.
pub fn plan_pair(extent: [u32; 2], reads: [(Option<u64>, Rect); 2], max_buffer_size: u64) -> Result<Plan, Decline> {
    let [(Some(a), first), (Some(b), second)] = reads else {
        return Err(Decline::UnknownSource);
    };
    if a != b {
        return Err(Decline::DifferentVersion);
    }
    let end = |[x, y, w, h]: Rect| {
        let right = x.checked_add(w)?;
        let bottom = y.checked_add(h)?;
        (w > 0 && h > 0 && right <= extent[0] && bottom <= extent[1]).then_some((right, bottom))
    };
    let (r1, b1) = end(first).ok_or(Decline::InvalidRegion)?;
    let (r2, b2) = end(second).ok_or(Decline::InvalidRegion)?;
    let x = first[0].min(second[0]);
    let y = first[1].min(second[1]);
    let download = [x, y, r1.max(r2) - x, b1.max(b2) - y];
    let layout = |[_, _, w, h]: Rect| Layout::new(w, h, 16, max_buffer_size).map_err(|_| Decline::BufferBudget);
    let left = layout(first)?;
    let right = layout(second)?;
    let merged = layout(download)?;
    // Exact rectangular union only. Even free row padding must not expose a gap.
    let overlap_w = r1.min(r2).saturating_sub(first[0].max(second[0]));
    let overlap_h = b1.min(b2).saturating_sub(first[1].max(second[1]));
    let overlap = u64::from(overlap_w) * u64::from(overlap_h);
    if merged.len as u64 / 16 + overlap != (left.len as u64 + right.len as u64) / 16 {
        return Err(Decline::ExtraPixels);
    }
    let separate = left.size + right.size;
    if merged.size >= separate {
        return Err(Decline::NoMapSavings);
    }
    let crops = [first, second].map(|[u, v, w, h]| [u - x, v - y, w, h]);
    Ok(Plan { download, crops, saved_map_bytes: separate - merged.size })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(a: Rect, b: Rect) -> Result<Plan, Decline> {
        plan_pair([100, 100], [(Some(1), a), (Some(1), b)], u64::MAX)
    }

    #[test]
    fn adjacent_strips_share_padding_only_until_stride_grows() {
        let plan = pair([11, 3, 8, 5], [3, 3, 8, 5]).unwrap();
        assert_eq!(plan.download, [3, 3, 16, 5]);
        assert_eq!(plan.crops, [[8, 0, 8, 5], [0, 0, 8, 5]]);
        assert_eq!(plan.saved_map_bytes, Layout::new(8, 5, 16, u64::MAX).unwrap().size);
        assert_eq!(pair([11, 3, 9, 5], [3, 3, 8, 5]), Err(Decline::NoMapSavings));
    }

    #[test]
    fn subtracts_overlap_and_rejects_holes_even_inside_one_stride() {
        let a = [0, 0, 5, 4];
        assert_eq!(pair(a, [3, 0, 4, 4]).unwrap().download, [0, 0, 7, 4]);
        assert_eq!(pair(a, [3, 1, 4, 3]), Err(Decline::ExtraPixels));
        assert_eq!(pair(a, [6, 0, 1, 4]), Err(Decline::ExtraPixels));
    }

    #[test]
    fn rejects_unproven_inputs_and_oversized_union() {
        let a = [0, 0, 1, 4];
        for (version, reason) in [(None, Decline::UnknownSource), (Some(2), Decline::DifferentVersion)] {
            assert_eq!(plan_pair([1, 4], [(Some(1), a), (version, a)], u64::MAX), Err(reason));
        }
        for bad in [[u32::MAX, 0, 1, 1], [0, 99, 1, 2], [0, 0, 0, 1]] {
            assert_eq!(pair(a, bad), Err(Decline::InvalidRegion));
        }
        let limit = Layout::new(1, 4, 16, u64::MAX).unwrap().size;
        assert_eq!(plan_pair([1, 5], [(Some(1), a), (Some(1), [0, 1, 1, 4])], limit), Err(Decline::BufferBudget));
    }
}
