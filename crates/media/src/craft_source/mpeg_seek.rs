//! Presentation lookup for one opened MPEG source. Keep decode ordinals
//! stable so a reverse request still enters the decoder at the same keyframe.
use std::sync::OnceLock;

use craft_media::mpegts::Unit;

#[derive(Default)]
pub(super) struct PictureIndex(OnceLock<(usize, Order)>);

enum Order {
    Dense,
    Stamped { first: Option<u32>, ordinals: Vec<u32> },
    Scan,
}

impl Order {
    fn build(units: &[Unit]) -> Self {
        if units.iter().all(|u| u.pts.is_some()) && units.windows(2).all(|pair| pair[0].pts <= pair[1].pts) {
            return Self::Dense;
        }
        // At most 4 MiB of extra ordinals per opened source. Preserve the
        // original scan for oversized or allocation-constrained inputs.
        let mut ordinals = Vec::new();
        if units.len() > 1 << 20 || ordinals.try_reserve_exact(units.len()).is_err() {
            return Self::Scan;
        }
        ordinals.extend(units.iter().enumerate().filter_map(|(i, u)| u.pts.map(|_| i as u32)));
        // Before the first presentation stamp the old reader uses the first
        // stamped unit in decode order, which need not have the lowest PTS.
        let first = ordinals.first().copied();
        ordinals.sort_unstable_by_key(|&i| (units[i as usize].pts, i));
        Self::Stamped { first, ordinals }
    }
}

impl PictureIndex {
    pub(super) fn target(&self, track: usize, units: &[Unit], time: i64) -> Option<(usize, i64)> {
        // The demux table is immutable for this container's lifetime. Never
        // apply the chosen video track's ordering to a different stream.
        let (bound, order) = self.0.get_or_init(|| (track, Order::build(units)));
        let index = match order {
            Order::Dense if track == *bound => units.partition_point(|u| u.pts <= Some(time)).saturating_sub(1),
            Order::Stamped { first, ordinals } if track == *bound => {
                // Upper bound picks the last decode ordinal on a PTS tie.
                let end = ordinals.partition_point(|&i| units[i as usize].pts <= Some(time));
                if end == 0 { (*first)? as usize } else { ordinals[end - 1] as usize }
            }
            _ => {
                let stamped = || units.iter().enumerate().filter_map(|(i, u)| u.pts.map(|pts| (i, pts)));
                return stamped().filter(|&(_, pts)| pts <= time).max_by_key(|&(_, pts)| pts).or_else(|| stamped().next());
            }
        };
        Some((index, units.get(index)?.pts?))
    }
}
