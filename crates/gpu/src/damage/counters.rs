//! Root canvas scheduling only. A partial update copies the entire resident
//! canvas on device. Reused tiles therefore do not imply saved transfer bytes.
#[derive(Debug, PartialEq)]
pub(super) struct Counters {
    pub(super) reused_tiles: u64,
    pub(super) roi_saved: u64,
    pub(super) culled: u64,
    pub(super) scheduled: u64,
}

impl Counters {
    // Units for the last three counters are layer × 16x16 tile, including
    // synthetic clears. Their sum must equal the dense full-canvas cost.
    pub(super) fn new(total: u32, active: u32, layers: usize, routed: Option<usize>) -> Self {
        let reused_tiles = u64::from(total - active);
        let dense = u64::from(active) * layers as u64;
        let scheduled = routed.map_or(dense, |n| n as u64);
        Self { reused_tiles, roi_saved: reused_tiles * layers as u64, culled: dense - scheduled, scheduled }
    }
}

#[cfg(test)]
mod tests {
    use super::Counters;

    #[test]
    fn hold_patch_and_dense_fallback_partition_the_same_work() {
        for (active, routed, expected) in
            [(0, None, [10, 40, 0, 0]), (3, Some(5), [7, 28, 7, 5]), (3, None, [7, 28, 0, 12]), (10, Some(13), [0, 0, 27, 13]), (10, None, [0, 0, 0, 40])]
        {
            let Counters { reused_tiles, roi_saved, culled, scheduled } = Counters::new(10, active, 4, routed);
            assert_eq!([reused_tiles, roi_saved, culled, scheduled], expected);
            assert_eq!(roi_saved + culled + scheduled, 40);
        }
    }
}
