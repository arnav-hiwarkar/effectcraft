//! Sparse HEVC search proposals in visible picture coordinates. Only a live
//! codec can decide whether a proposal describes its reconstructed reference.

use effectcraft_render::cache::Damage;

use super::{Confidence, Priors, PxRect, SolidPrior, Transition};
use crate::cert::{Certifier, ExactBatch};

/// Half-open visible bounds, current-to-previous qpel vector, proposed QP
/// protection. The wavefront extension takes primitives across the crate boundary.
pub(crate) type Region = ([usize; 4], [i16; 2], i8);

impl Priors {
    pub(crate) fn regions(&self, size: (u32, u32), index: u64, previous: Option<u64>, keyint: u32) -> &[Region] {
        if self.size != size
            || self.index != index
            || previous.and_then(|i| i.checked_add(1)) != Some(index)
            || keyint == 0
            || index.is_multiple_of(u64::from(keyint))
        {
            return &[];
        }
        &self.search
    }
}

fn push(out: &mut Vec<Region>, r: PxRect, mv: [i16; 2], delta: i8) {
    if r.x1.saturating_sub(r.x0) >= 8 && r.y1.saturating_sub(r.y0) >= 8 {
        out.push(([r.x0 as usize, r.y0 as usize, r.x1 as usize, r.y1 as usize], mv, delta));
    }
}

/// Four disjoint bands. A vacated corner is just as uncertain as the
/// destination. No rectangle straddling this exclusion gets advice.
fn surround(out: &mut Vec<Region>, (w, h): (u32, u32), r: PxRect) {
    for band in [
        PxRect { x0: 0, y0: 0, x1: w, y1: r.y0 },
        PxRect { x0: 0, y0: r.y1, x1: w, y1: h },
        PxRect { x0: 0, x1: r.x0, ..r },
        PxRect { x0: r.x1, x1: w, ..r },
    ] {
        push(out, band, [0, 0], 0);
    }
}

fn solid(out: &mut Vec<Region>, size: (u32, u32), source: SolidPrior, before: PxRect) {
    let (Some(r), Some(-1), Confidence::Analytic) = (source.region, source.qp_delta, source.confidence) else { return };
    let mv = match source.transition {
        Some(Transition::Still) if r == before => [0, 0],
        Some(Transition::Motion { dx, dy }) if (dx, dy) != (0, 0) && dx.unsigned_abs() <= 256 && dy.unsigned_abs() <= 256 => [dx, dy],
        _ => return,
    };
    // On a 4:2:0 grid a protected candidate must land on whole chroma.
    // Nonintegral motion can still leave useful stationary background.
    if mv.iter().all(|v| v % 8 == 0) {
        push(out, r, mv, -1);
    }
    surround(out, size, PxRect { x0: r.x0.min(before.x0), y0: r.y0.min(before.y0), x1: r.x1.max(before.x1), y1: r.y1.max(before.y1) });
}

pub(super) fn plane(producer: &super::Producer<'_>, index: u64, source: Option<SolidPrior>) -> Vec<Region> {
    let mut out = Vec::new();
    let (Some(job), Some(previous), Some(end)) = (producer.search_job, index.checked_sub(1), index.checked_add(1)) else { return out };
    if let Some(model) = &producer.translation {
        if let Some(source) = source
            && let Some(before) = model.prior(previous).and_then(|p| p.region)
        {
            solid(&mut out, producer.size, source, before);
        }
        return out;
    }
    // Reuse the renderer's bounded walk (at most 16 layers). A region
    // occluded at either end cannot borrow the moving layer's vector.
    let (w, h) = producer.size;
    let Some(proof) = Certifier::new(job, previous, index..end) else {
        // ExactBatch also understands fixed shapes. The two slot IDs
        // must come from one walk over this pair of display samples.
        if let Some(batch) = ExactBatch::new(job, None, &[previous, index])
            && let [a, b] = batch.slots.as_slice()
            && a == b
        {
            push(&mut out, PxRect { x0: 0, y0: 0, x1: w, y1: h }, [0, 0], -1);
        }
        return out;
    };
    match proof.damage() {
        Damage::Nothing => {
            push(&mut out, PxRect { x0: 0, y0: 0, x1: w, y1: h }, [0, 0], -1);
            return out;
        }
        Damage::Whole => return out,
        Damage::Rect(r) => surround(&mut out, producer.size, r),
    }
    for r in proof.destinations() {
        let Some(old) = proof.tile(r).and_then(|tile| tile.exact_source(index)) else { continue };
        let qpel = |a: u32, b: u32| i16::try_from((i64::from(a) - i64::from(b)) * 4).ok().filter(|v| v.unsigned_abs() <= 256 && v % 8 == 0);
        if let (Some(dx), Some(dy)) = (qpel(old.x0, r.x0), qpel(old.y0, r.y0))
            && (dx, dy) != (0, 0)
        {
            push(&mut out, r, [dx, dy], -1);
        }
    }
    out
}
