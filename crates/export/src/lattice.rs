//! Content addressing and choice among independently certified plans.
//! An address is a lookup candidate. No address alone authorizes reuse.

use effectcraft_render::disk_cache::Hash128;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Unit {
    Tile,
    Subgraph,
    Gop,
    Shot,
    Timeline,
}

impl Unit {
    fn domain(self) -> &'static [u8] {
        match self {
            Self::Tile => b"export/tile/v1",
            Self::Subgraph => b"export/subgraph/v1",
            Self::Gop => b"export/ordered-frame-closures/v1",
            Self::Shot => b"export/shot/v1",
            Self::Timeline => b"export/timeline/v1",
        }
    }
}

/// An ordered dependency closure, without any implied time placement.
/// The caller supplies only complete child identities in canonical order.
/// The inputs of an action must include its effective settings and all
/// output-affecting priors. Missing identities propagate upwards.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NodeId {
    unit: Unit,
    digest: u128,
}

impl NodeId {
    pub fn ordered(unit: Unit, children: impl ExactSizeIterator<Item = Option<u128>>) -> Option<Self> {
        let count = children.len();
        if !(1..=1 << 20).contains(&count) {
            return None;
        }
        let mut h = Hash128::default();
        h.write(unit.domain());
        h.write_u64(count as u64);
        let mut seen = 0;
        for key in children.take(count + 1) {
            h.write(&key?.to_le_bytes());
            seen += 1;
        }
        (seen == count).then(|| Self { unit, digest: h.finish() })
    }

    pub fn digest(self) -> u128 {
        self.digest
    }

    /// Bind a closure to a particular producer. Keep the group domain set up by
    /// the stream so the reader and writer consume precisely the same address.
    pub(crate) fn action(self, mut producer: Hash128) -> u128 {
        producer.write(&self.digest.to_le_bytes());
        producer.finish()
    }
}

/// Competing operations must use the same work scale, for example pixel
/// visits in a converter or microseconds for an observed backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Price {
    pub work: u64,
    pub scratch_bytes: u64,
    pub output_bits: u64,
    pub distortion: u64,
}

impl Price {
    fn fits(self, cap: Self) -> bool {
        self.work <= cap.work && self.scratch_bytes <= cap.scratch_bytes && self.output_bits <= cap.output_bits && self.distortion <= cap.distortion
    }
}

/// A concrete plan is also its evidence. A miss carries no plan. A caller
/// must revalidate any mutable source when it consumes the selected plan.
pub struct Candidate<T> {
    pub certificate: Option<T>,
    pub price: Price,
    pub confidence: u8,
}

/// Minimize work subject to all four limits. Ties prefer lower distortion,
/// then less memory and fewer bits. A prior only breaks an otherwise exact tie.
/// None means the caller must use its ordinary fallback or decline the job.
pub fn cheapest<T>(limit: Price, candidates: impl IntoIterator<Item = Candidate<T>>) -> Option<T> {
    candidates
        .into_iter()
        .filter(|c| c.certificate.is_some() && c.price.fits(limit))
        .min_by_key(|c| {
            let p = c.price;
            (p.work, p.distortion, p.scratch_bytes, p.output_bits, std::cmp::Reverse(c.confidence))
        })
        .and_then(|c| c.certificate)
}
