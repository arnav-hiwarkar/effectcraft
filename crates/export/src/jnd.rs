//! Experimental 16×16 QP proposals in coded picture order. No encoder opt-in.
//! See docs/tessera/jnd.md for the evidence contract and unmeasured hypotheses.

use effectcraft_project::LayerSource;
use effectcraft_raster::yuv::Frame420;

pub const BLOCK: u32 = 16;
const MAX_BLOCKS: u64 = 1 << 18;
const MAX_DELTA: i8 = 4;
const CUT_GUARD: u8 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Analysis,
    CraftSoftware,
    SvtAv1,
    LibAom,
    Nvenc,
    VideoToolbox,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decline {
    UnvalidatedMapping(Backend),
    Unsupported(Backend),
    InvalidGeometry,
    InvalidPlane,
    IncompleteScene,
    Allocation,
    UnknownCost,
    InsufficientBudget,
    AlreadyAllocated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameKey {
    pub index: u64,
    pub width: u32,
    pub height: u32,
}

impl FrameKey {
    /// Includes clipped right and bottom blocks. This also bounds the pixel
    /// products in Frame420::fits on 32-bit targets before inspecting storage.
    pub fn grid(self) -> Result<(u32, u32), Decline> {
        let cols = self.width.div_ceil(BLOCK);
        let rows = self.height.div_ceil(BLOCK);
        if !(1..=MAX_BLOCKS).contains(&(u64::from(cols) * u64::from(rows))) {
            return Err(Decline::InvalidGeometry);
        }
        Ok((cols, rows))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Class {
    #[default]
    Unknown,
    Text,
    Logo,
    Face,
    Detail,
    Gradient,
    Blur,
    Background,
}

impl Class {
    fn cap(self) -> i8 {
        match self {
            Self::Unknown | Self::Text | Self::Logo | Self::Face => 0,
            Self::Detail | Self::Gradient => 1,
            Self::Blur => 2,
            Self::Background => MAX_DELTA,
        }
    }

    /// Reduce all layers whose evaluated support touches this block. Native
    /// text always vetoes. Supply Unknown for any unassessed contribution,
    /// including footage, shapes and precomps that may contain faces or marks.
    pub fn from_layers<'a>(layers: impl IntoIterator<Item = (&'a LayerSource, Class)>) -> Self {
        layers
            .into_iter()
            .map(|(source, class)| if matches!(source, LayerSource::Text) { Self::Text } else { class })
            .min_by_key(|class| class.cap())
            .unwrap_or_default()
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Block {
    pub class: Class,
    /// Evaluated motion in whole coded pixels per frame. Use zero if unknown.
    pub motion_px: u16,
    /// Independently estimated grain variance in squared 8-bit luma codes.
    pub grain_variance: u16,
}

#[derive(Clone, Copy, Debug, Default)]
pub enum Viewing {
    #[default]
    Close,
    Typical,
    Distant,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Boundary {
    #[default]
    Unknown,
    Cut,
    Continuous,
}

/// One entry per block in row-major order, after crop and resize. The
/// producer must include every contributor, even across shutter samples.
pub struct Scene<'a> {
    pub key: FrameKey,
    pub blocks: &'a [Block],
    pub boundary: Boundary,
    pub viewing: Viewing,
}

#[derive(Debug)]
pub struct QpMap {
    key: FrameKey,
    deltas: Vec<i8>,
    cost: u64,
}

impl QpMap {
    pub fn key(&self) -> FrameKey {
        self.key
    }

    /// Nonnegative signed QP steps in row-major order. Zero preserves base QP.
    pub fn deltas(&self) -> &[i8] {
        &self.deltas
    }

    pub fn cost(&self) -> u64 {
        self.cost
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Approximation {
    BoundedRewrite,
    AffineError,
}

/// One owner per export. No clone, refund, or independent lane allowances.
/// All decisions, including map generation, are serialized in output order.
#[derive(Debug)]
pub struct Budget {
    remaining: u64,
    rewrites: u64,
    affine: u64,
    qp: u64,
    whole_movie: bool,
    previous: Option<FrameKey>,
    continuous: u8,
}

impl Budget {
    /// One unit buys one QP step in one block of one output frame.
    pub fn new(units: u64) -> Self {
        Self { remaining: units, rewrites: 0, affine: 0, qp: 0, whole_movie: false, previous: None, continuous: 0 }
    }

    pub fn remaining(&self) -> u64 {
        self.remaining
    }

    pub fn spent_on(&self, source: Approximation) -> u64 {
        match source {
            Approximation::BoundedRewrite => self.rewrites,
            Approximation::AffineError => self.affine,
        }
    }

    pub fn spent_on_qp(&self) -> u64 {
        self.qp
    }

    /// Reserve before applying an approximation. Supply a conservative cost
    /// rounded up over all uses, or None when no conversion is justified.
    /// Exact operations need no charge. Failed requests spend nothing.
    pub fn charge(&mut self, source: Approximation, units: Option<u64>) -> Result<(), Decline> {
        let cost = units.filter(|&n| n != 0).ok_or(Decline::UnknownCost)?;
        self.remaining = self.remaining.checked_sub(cost).ok_or(Decline::InsufficientBudget)?;
        // All three counters together can never exceed the initial balance.
        match source {
            Approximation::BoundedRewrite => self.rewrites += cost,
            Approximation::AffineError => self.affine += cost,
        }
        Ok(())
    }

    /// Process one output picture. The frame limit can reserve room for later
    /// pictures. A valid zero-cost map still advances shot history.
    pub fn propose(&mut self, backend: Backend, key: FrameKey, picture: &Frame420, scene: Scene<'_>, frame_limit: u64) -> Result<QpMap, Decline> {
        match backend {
            Backend::Analysis => {}
            Backend::VideoToolbox | Backend::Other => return Err(Decline::Unsupported(backend)),
            Backend::CraftSoftware | Backend::SvtAv1 | Backend::LibAom | Backend::Nvenc => return Err(Decline::UnvalidatedMapping(backend)),
        }
        if self.whole_movie {
            return Err(Decline::AlreadyAllocated);
        }
        let (cols, rows) = key.grid()?;
        let count = (cols * rows) as usize;
        if scene.key != key || scene.blocks.len() != count {
            return Err(Decline::IncompleteScene);
        }
        if !picture.fits(key.width, key.height) {
            return Err(Decline::InvalidPlane);
        }
        let adjacent = self.previous.is_some_and(|prev| prev.index.checked_add(1) == Some(key.index) && prev.width == key.width && prev.height == key.height);
        let continuous = if adjacent && scene.boundary == Boundary::Continuous { (self.continuous + 1).min(CUT_GUARD) } else { 0 };
        let mut deltas = Vec::new();
        deltas.try_reserve_exact(count).map_err(|_| Decline::Allocation)?;
        let mut requested = 0;
        for (i, block) in scene.blocks.iter().enumerate() {
            let x = i as u32 % cols * BLOCK;
            let y = i as u32 / cols * BLOCK;
            let variance = luma_variance(picture, key, x, y)?;
            let delta = block.delta(variance, scene.viewing, continuous == CUT_GUARD);
            requested += delta as u64;
            deltas.push(delta);
        }
        let cost = self.remaining.min(frame_limit).min(requested);
        if cost < requested {
            apportion(&mut deltas, cost, requested);
        }
        self.remaining -= cost;
        self.qp += cost;
        self.previous = Some(key);
        self.continuous = continuous;
        Ok(QpMap { key, deltas, cost })
    }
}

impl Block {
    // Experimental integer thresholds. Smooth blocks get no masking credit,
    // even if the motion or grain estimate is high.
    fn delta(&self, variance: u64, viewing: Viewing, temporal: bool) -> i8 {
        if variance < 8 * 8 {
            return 0;
        }
        let adjustment = match viewing {
            Viewing::Close => -1,
            Viewing::Typical => 0,
            Viewing::Distant => 1,
        };
        let contrast = 1 + i8::from(variance >= 24 * 24);
        let grain = i8::from(self.grain_variance >= 4 * 4);
        let motion = i8::from(temporal && self.motion_px >= 4);
        (contrast + grain + motion + adjustment).min(self.class.cap())
    }
}

/// Floor the population variance after normalizing low-aligned 10-bit codes.
/// At most 256 samples of at most 255, so both products fit comfortably in u64.
fn luma_variance(picture: &Frame420, key: FrameKey, x: u32, y: u32) -> Result<u64, Decline> {
    let w = BLOCK.min(key.width - x);
    let h = BLOCK.min(key.height - y);
    let n = u64::from(w * h);
    let (mut sum, mut squares) = (0_u64, 0_u64);
    for row in y..y + h {
        let start = (row * key.width + x) as usize;
        for i in start..start + w as usize {
            let code = match picture {
                Frame420::Bits8(p) => p.y[i],
                Frame420::Bits10(p) => u8::try_from(p.y[i] >> 2).map_err(|_| Decline::InvalidPlane)?,
            };
            let value = u64::from(code);
            sum += value;
            squares += value * value;
        }
    }
    Ok((n * squares - sum * sum) / (n * n))
}

/// Scale prefix sums, preserving the exact charge without giving the first
/// blocks the entire budget. Each increment is bounded by its original delta.
/// Both factors are at most MAX_BLOCKS * MAX_DELTA, and requested is positive.
fn apportion(deltas: &mut [i8], cost: u64, requested: u64) {
    let (mut prefix, mut assigned) = (0, 0);
    for delta in deltas {
        prefix += *delta as u64;
        let next = prefix * cost / requested;
        *delta = (next - assigned) as i8;
        assigned = next;
    }
}

// A shot setting reaches every block. Once one block vetoes the increase,
// only structural and sample validation remain necessary for that shot.
impl Scene<'_> {
    pub(crate) fn uniform_cap(&self, picture: &Frame420, previous_cap: u8, transitions: u8) -> Result<u8, Decline> {
        let key = self.key;
        let (cols, rows) = key.grid()?;
        if self.blocks.len() != (cols * rows) as usize {
            return Err(Decline::IncompleteScene);
        }
        if !picture.fits(key.width, key.height) {
            return Err(Decline::InvalidPlane);
        }
        if let Frame420::Bits10(p) = picture
            && p.y.iter().chain(&p.u).chain(&p.v).any(|&sample| sample > 1023)
        {
            return Err(Decline::InvalidPlane);
        }
        let mut cap = previous_cap;
        for (i, block) in self.blocks.iter().enumerate() {
            if cap == 0 || block.class.cap() == 0 {
                return Ok(0);
            }
            let variance = luma_variance(picture, key, i as u32 % cols * BLOCK, i as u32 / cols * BLOCK)?;
            cap = cap.min(block.delta(variance, self.viewing, transitions >= CUT_GUARD) as u8);
        }
        Ok(cap)
    }
}

impl Budget {
    // Whole-movie selection and individual frame proposals are exclusive.
    pub(crate) fn reserve_movie(&mut self, cost: u64) -> Result<(), Decline> {
        if self.whole_movie || self.previous.is_some() {
            return Err(Decline::AlreadyAllocated);
        }
        self.remaining = self.remaining.checked_sub(cost).ok_or(Decline::InsufficientBudget)?;
        self.qp += cost;
        self.whole_movie = true;
        Ok(())
    }
}
