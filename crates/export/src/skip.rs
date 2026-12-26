//! One optional skip proposal at the encoder's current block. No codec is
//! connected here. Only an encoder with access to its live prediction and
//! mode decision can implement [`Encoder`]. No decision survives a call.

use effectcraft_raster::yuv::Frame420;

/// Encoder picture identity. Change epoch on cuts, resets, splices and format
/// changes. Never recycle an index within an epoch, even on reference eviction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Picture {
    pub epoch: u64,
    pub index: u64,
}

/// A complete square coding block in luma samples.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Block {
    pub x: usize,
    pub y: usize,
    pub side: usize,
}

/// Reference origin = current block origin + (dx, dy), in whole luma samples.
/// The certificate, prior and encoder must identify the very same operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Claim {
    pub current: Picture,
    pub reference: Picture,
    pub block: Block,
    pub dx: i32,
    pub dy: i32,
}

/// Start the slice at the first visible sample, excluding any top/left border.
#[derive(Clone, Copy)]
pub struct Plane<'a> {
    pub bytes: &'a [u8],
    pub stride: usize,
}

impl Plane<'_> {
    fn fits(self, width: usize, height: usize) -> bool {
        self.stride >= width && height.checked_sub(1).and_then(|y| self.row(0, y, width)).is_some()
    }

    fn row(&self, x: usize, y: usize, width: usize) -> Option<&[u8]> {
        let start = y.checked_mul(self.stride)?.checked_add(x)?;
        self.bytes.get(start..start.checked_add(width)?)
    }

    fn matches(self, at: Block, other: Self, from: Block) -> bool {
        // Both full plane layouts and both block bounds were validated first.
        (0..at.side).all(|i| self.row(at.x, at.y + i, at.side).zip(other.row(from.x, from.y + i, from.side)).is_some_and(|(a, b)| a == b))
    }
}

/// Opaque planar 8-bit 4:2:0 only. The three strides are independent.
#[derive(Clone, Copy)]
pub struct Frame<'a> {
    width: usize,
    height: usize,
    y: Plane<'a>,
    u: Plane<'a>,
    v: Plane<'a>,
}

impl<'a> Frame<'a> {
    pub fn new(width: usize, height: usize, y: Plane<'a>, u: Plane<'a>, v: Plane<'a>) -> Option<Self> {
        let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
        (width > 0 && height > 0 && y.fits(width, height) && u.fits(cw, ch) && v.fits(cw, ch)).then_some(Self { width, height, y, u, v })
    }

    /// Borrow an export input without converting or truncating deep samples.
    pub fn packed(frame: &'a Frame420, width: usize, height: usize) -> Option<Self> {
        let Frame420::Bits8(p) = frame else { return None };
        let cw = width.div_ceil(2);
        let chroma = cw.checked_mul(height.div_ceil(2))?;
        if p.y.len() != width.checked_mul(height)? || p.u.len() != chroma || p.v.len() != chroma {
            return None;
        }
        Self::new(width, height, Plane { bytes: &p.y, stride: width }, Plane { bytes: &p.u, stride: cw }, Plane { bytes: &p.v, stride: cw })
    }

    fn size(self) -> (usize, usize) {
        (self.width, self.height)
    }

    fn contains(self, b: Block) -> bool {
        b.x.checked_add(b.side).is_some_and(|end| end <= self.width) && b.y.checked_add(b.side).is_some_and(|end| end <= self.height)
    }

    fn matches(self, at: Block, other: Self, from: Block) -> bool {
        let chroma = |b: Block| Block { x: b.x / 2, y: b.y / 2, side: b.side / 2 };
        self.y.matches(at, other.y, from) && self.u.matches(chroma(at), other.u, chroma(from)) && self.v.matches(chroma(at), other.v, chroma(from))
    }
}

/// Encoder-owned samples for the exact inferred skip mode in [`Evidence::live`].
pub enum Prediction<'a> {
    /// Full filtered reference. Only valid for direct, unweighted integer copy.
    Reconstructed(Frame<'a>),
    /// Actual predictor after codec arithmetic, with the block at local (0, 0).
    Block(Frame<'a>),
}

pub struct Evidence<'a> {
    /// Resolve from the encoder's active block, reference slot and inferred
    /// vector independently of the proposed certificate and prior.
    pub live: Claim,
    pub cut: bool,
    pub global_effect: bool,
    pub source: Frame<'a>,
    pub reference_source: Frame<'a>,
    pub prediction: Prediction<'a>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fallback {
    Uncertified,
    PriorDisagrees,
    Unsupported,
    Cut,
    GlobalEffect,
    StaleReference,
    WrongBlockOrMotion,
    Geometry,
    ChangedSource,
    PredictionMismatch,
    Unapproved,
    Declined,
}

impl Evidence<'_> {
    fn verify(&self, claim: Claim) -> Result<(), Fallback> {
        if self.cut {
            return Err(Fallback::Cut);
        }
        if self.global_effect {
            return Err(Fallback::GlobalEffect);
        }
        if self.live.current != claim.current
            || self.live.reference != claim.reference
            || claim.current.epoch != claim.reference.epoch
            || claim.reference.index >= claim.current.index
        {
            return Err(Fallback::StaleReference);
        }
        if self.live != claim {
            return Err(Fallback::WrongBlockOrMotion);
        }
        let at = claim.block;
        let from = claim.origin().ok_or(Fallback::Geometry)?;
        if self.source.size() != self.reference_source.size() || !self.source.contains(at) || !self.reference_source.contains(from) {
            return Err(Fallback::Geometry);
        }
        let (prediction, origin) = match self.prediction {
            Prediction::Reconstructed(frame) if frame.size() == self.source.size() => (frame, from),
            Prediction::Block(frame) if frame.size() == (at.side, at.side) => (frame, Block { x: 0, y: 0, side: at.side }),
            _ => return Err(Fallback::Geometry),
        };
        if !self.source.matches(at, self.reference_source, from) {
            return Err(Fallback::ChangedSource);
        }
        if !self.source.matches(at, prediction, origin) {
            return Err(Fallback::PredictionMismatch);
        }
        Ok(())
    }
}

impl Claim {
    fn origin(self) -> Option<Block> {
        let Block { x, y, side } = self.block;
        if !matches!(side, 8 | 16 | 32 | 64) || !x.is_multiple_of(side) || !y.is_multiple_of(side) || self.dx % 2 != 0 || self.dy % 2 != 0 {
            return None;
        }
        // Never round motion to a chroma cell or clamp into the border.
        Some(Block { x: x.checked_add_signed(self.dx as isize)?, y: y.checked_add_signed(self.dy as isize)?, side })
    }
}

/// Only the adapter can construct this short-lived permission, after both
/// sample comparisons and independent approval by the same encoder.
pub struct Approved<'a>(&'a Claim);

impl Approved<'_> {
    pub fn claim(&self) -> Claim {
        *self.0
    }
}

/// A single live coding position. Keep that position and the prediction
/// stable from evidence through submission. Ordinary search always uses the
/// encoder's own position, never coordinates from a rejected proposal.
pub trait Encoder {
    type Output;
    type Error;

    /// None for unknown state (including cut or effect status), unavailable
    /// planes, alpha, deep, intra, bidirectional, fractional or otherwise
    /// unsupported modes. All sources must share the encoder's sample domain.
    fn evidence(&self) -> Option<Evidence<'_>>;

    /// Independently establish that the ordinary decision permits this exact
    /// skip now, including QP, neighbours, partition, contexts and filtering.
    fn approve(&self, claim: &Claim) -> bool;

    /// Commit with normal reconstruction, filters and rate control. Return
    /// Ok(None) only on a clean refusal before any coding state changed.
    fn inject(&mut self, approved: Approved<'_>) -> Result<Option<Self::Output>, Self::Error>;

    fn search(&mut self) -> Result<Self::Output, Self::Error>;
}

/// Per-session counts. A fallback counts an ordinary search attempt, even
/// when that search fails. Only successful submissions count as injected.
#[derive(Debug, Default)]
pub struct Receipt {
    pub candidates: u64,
    pub injected: u64,
    pub errors: u64,
    fallbacks: [u64; Fallback::Declined as usize + 1],
}

impl Receipt {
    pub fn fallbacks(&self, reason: Fallback) -> u64 {
        self.fallbacks[reason as usize]
    }

    fn search<E: Encoder + ?Sized>(&mut self, encoder: &mut E, reason: Fallback) -> Result<E::Output, E::Error> {
        let count = &mut self.fallbacks[reason as usize];
        *count = count.saturating_add(1);
        encoder.search().inspect_err(|_| self.errors = self.errors.saturating_add(1))
    }
}

/// Inspect one proposal without coding or requesting approval. A match cannot
/// be passed to [`Encoder::inject`]. [`submit`] always obtains fresh evidence.
pub fn candidate<E: Encoder + ?Sized>(encoder: &E, certificate: Option<Claim>, prior: Option<Claim>) -> Result<Claim, Fallback> {
    let claim = certificate.ok_or(Fallback::Uncertified)?;
    if prior != Some(claim) {
        return Err(Fallback::PriorDisagrees);
    }
    encoder.evidence().ok_or(Fallback::Unsupported)?.verify(claim)?;
    Ok(claim)
}

/// Submit one block. Supply a certificate only for a currently valid exact
/// proof. No approximate, stale or merely likely match qualifies. An encoder
/// error can mean a partial commit, so never retry it as a search.
pub fn submit<E: Encoder + ?Sized>(encoder: &mut E, certificate: Option<Claim>, prior: Option<Claim>, receipt: &mut Receipt) -> Result<E::Output, E::Error> {
    let claim = match candidate(encoder, certificate, prior) {
        Err(reason) => return receipt.search(encoder, reason),
        Ok(claim) => claim,
    };
    receipt.candidates = receipt.candidates.saturating_add(1);
    if !encoder.approve(&claim) {
        return receipt.search(encoder, Fallback::Unapproved);
    }
    match encoder.inject(Approved(&claim)) {
        Ok(Some(output)) => {
            receipt.injected = receipt.injected.saturating_add(1);
            Ok(output)
        }
        Ok(None) => receipt.search(encoder, Fallback::Declined),
        Err(error) => {
            receipt.errors = receipt.errors.saturating_add(1);
            Err(error)
        }
    }
}
