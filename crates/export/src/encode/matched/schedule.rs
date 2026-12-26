//! One dictionary slot per independently encoded group. The slot is
//! allocated on first use and never points to another replay.
use effectcraft_project::{Comp, LayerSource};

use super::{MAX_FRAMES, check_movie_stop, repeated};
use crate::Cx;
use crate::cert::ExactBatch;
use crate::pipeline::period;

const MAX_UNIQUE: usize = 8;

#[derive(Clone, Copy)]
pub(super) struct Group {
    pub slot: usize,
    pub replay: bool,
}

pub(super) struct Schedule {
    pub seeds: Vec<ExactBatch>,
    pub order: Vec<Group>,
}

impl Schedule {
    pub fn discover(job: &Cx, comp: &Comp, total: u64, keyint: u32) -> Option<Self> {
        let k = u64::from(keyint);
        if !(2..=64).contains(&k) || total > MAX_FRAMES || total < 8 * k || !total.is_multiple_of(k) {
            return None;
        }
        let count = (total / k) as usize;
        // One repeated seed needs no lookup table during classification.
        if let Some(seed) = repeated(job, total, k) {
            let order = (0..count).map(|i| Group { slot: 0, replay: i != 0 }).collect();
            return Some(Self { seeds: vec![seed], order });
        }
        if count < 16 || job.options.staged_timeline {
            return None;
        }
        check_movie_stop(job).ok()?;
        // This stream is entirely private. Generated titles can use the
        // queue's CPU proof even with an attached disk cache. Soundtracks
        // still need the stricter independent audio-only layer proof.
        let soundtrack = comp.layers.iter().any(|layer| matches!(layer.source, LayerSource::Footage { .. }));
        let classify = |indices: &[u64]| if soundtrack { ExactBatch::for_splice(job, indices) } else { ExactBatch::for_pass(job, None, indices) };
        let hits = if comp.layers.iter().all(|layer| matches!(layer.source, LayerSource::Solid { .. })) {
            period::plan(job, comp, total, keyint, true, 1 << 20)
        } else {
            period::certified_runs(job, comp, total, keyint, 1 << 20, classify)
        }?;
        let fresh = count.checked_sub(hits.len())?;
        if !(2..=MAX_UNIQUE).contains(&fresh) || fresh * 8 > count {
            return None;
        }
        let mut hits = hits.into_iter().peekable();
        let mut seeds = Vec::with_capacity(fresh);
        let mut order = Vec::with_capacity(count);
        for at in (0..total).step_by(k as usize) {
            check_movie_stop(job).ok()?;
            if let Some(hit) = hits.next_if(|hit| hit.at == at) {
                // Planner addresses are in the stream of *fresh* samples.
                // An A A B prefix leaves B at slot 1, never slot 2.
                if hit.captured != seeds.len() * k as usize || hit.source >= hit.captured || !hit.source.is_multiple_of(k as usize) {
                    return None;
                }
                order.push(Group { slot: hit.source / k as usize, replay: true });
            } else {
                if seeds.len() >= fresh {
                    return None;
                }
                let indices = (at..at + k).collect::<Vec<_>>();
                let seed = classify(&indices)?;
                order.push(Group { slot: seeds.len(), replay: false });
                seeds.push(seed);
            }
        }
        (hits.next().is_none() && seeds.len() == fresh).then_some(Self { seeds, order })
    }
}

/// Prove the actual ordered joins, including repetitions. At most 64
/// separate two-group decoder comparisons, independent of movie length.
pub(super) fn joins(order: &[Group]) -> impl Iterator<Item = [usize; 2]> + '_ {
    let mut seen = [[false; MAX_UNIQUE]; MAX_UNIQUE];
    order.windows(2).filter_map(move |pair| {
        let [a, b] = [pair[0].slot, pair[1].slot];
        (!std::mem::replace(&mut seen[a][b], true)).then_some([a, b])
    })
}
