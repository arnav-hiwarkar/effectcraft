//! Compare the exact bytes consumed by the pipe writer. Never retain a
//! GPU mapping, oversized allocation or render window as the baseline.
use super::{Arc, BitDepth, ByteSurface, Frame420, HardwareRequest, Pixels, SurfaceFormat, Weak};

struct Budget {
    #[cfg(not(target_arch = "wasm32"))]
    _grant: Option<crate::resources::Grant>,
    #[cfg(not(target_arch = "wasm32"))]
    _credit: Option<crate::credits::Permit>,
}

impl Budget {
    fn acquire(bytes: usize) -> Option<Self> {
        #[cfg(target_arch = "wasm32")]
        let _ = bytes;
        #[cfg(not(target_arch = "wasm32"))]
        let grant = if crate::resources::enabled() { Some(crate::resources::try_acquire(0, bytes, 0)?) } else { None };
        // A process grant already includes a stage credit when both
        // budgets are active. Do not charge the same allocation twice.
        #[cfg(not(target_arch = "wasm32"))]
        let credit = if grant.is_none() && crate::credits::enabled() {
            Some(crate::credits::try_acquire(crate::credits::Stage::Retain, bytes)?)
        } else {
            None
        };
        Some(Self {
            #[cfg(not(target_arch = "wasm32"))]
            _grant: grant,
            #[cfg(not(target_arch = "wasm32"))]
            _credit: credit,
        })
    }
}

enum Origin {
    Picture(Weak<Pixels>),
    Held(Weak<Frame420>),
}

impl Origin {
    fn same(&self, next: &Self) -> bool {
        match (self, next) {
            (Self::Picture(a), Self::Picture(b)) => a.ptr_eq(b),
            (Self::Held(a), Self::Held(b)) => a.ptr_eq(b),
            _ => false,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Packing {
    Direct,
    SameAllocation,
    EqualCodes,
    Packed,
}

pub(super) struct Prepared {
    pub picture: Arc<Pixels>,
    pub packing: Packing,
    origin: Option<Origin>,
    _scratch: Option<Budget>,
}

pub(super) struct Baseline {
    last: Option<(u64, Arc<Pixels>)>,
    origin: Option<Origin>,
    size: (u32, u32),
    bytes: usize,
    _budget: Budget,
}

impl Baseline {
    pub(super) fn new(request: &HardwareRequest) -> Option<Self> {
        let (w, h) = (request.width, request.height);
        if w == 0 || h == 0 || !w.is_multiple_of(2) || !h.is_multiple_of(2) || request.frames < 2 {
            return None;
        }
        let pixels = (w as usize).checked_mul(h as usize)?;
        let bytes = pixels.checked_mul(3)? / if request.bit_depth == 10 { 1 } else { 2 };
        if bytes > 32 << 20 {
            return None;
        }
        Some(Self { last: None, origin: None, size: (w, h), bytes, _budget: Budget::acquire(bytes)? })
    }

    fn buffer(&self) -> Option<Vec<u8>> {
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(self.bytes).ok()?;
        (bytes.capacity() == self.bytes).then_some(bytes)
    }

    pub(super) fn prepare(&self, pixels: &Arc<Pixels>, depth: u8, render: BitDepth) -> Option<Prepared> {
        let (frame, origin) = match pixels.as_ref() {
            Pixels::Yuv420(_, frame) => (frame, Origin::Picture(Arc::downgrade(pixels))),
            Pixels::Held420(frame) => (frame.as_ref(), Origin::Held(Arc::downgrade(frame))),
            _ => {
                self.view(pixels)?;
                return Some(Prepared { picture: Arc::clone(pixels), packing: Packing::Direct, origin: None, _scratch: None });
            }
        };
        if !frame.fits(self.size.0, self.size.1) || matches!(frame, Frame420::Bits10(_)) != (depth == 10) {
            return None;
        }
        if let Some((_, prior)) = &self.last
            && let Some((ten, byte_source, bytes)) = self.view(prior)
            && ten == (depth == 10)
            && byte_source == (render == BitDepth::Bpc8)
        {
            let same = self.origin.as_ref().is_some_and(|old| old.same(&origin));
            if same || same_codes(frame, bytes) {
                let packing = if same { Packing::SameAllocation } else { Packing::EqualCodes };
                return Some(Prepared { picture: Arc::clone(prior), packing, origin: Some(origin), _scratch: None });
            }
        }
        // The first packing can use the retention grant. Subsequent
        // packings temporarily coexist with the previous owned bytes.
        let scratch = if self.last.is_some() { Some(Budget::acquire(self.bytes)?) } else { None };
        let picture = Arc::new(pack(frame, render, self.buffer()?)?);
        Some(Prepared { picture, packing: Packing::Packed, origin: Some(origin), _scratch: scratch })
    }

    // Compare exactly the depth and source distinctions checked by
    // Hardware::encode_with_priors on the first full upload.
    fn view<'a>(&self, picture: &'a Pixels) -> Option<(bool, bool, &'a [u8])> {
        let (format, bytes) = match picture {
            Pixels::ByteSurface(layout, data) => return (data.len() == self.bytes).then_some((*layout == ByteSurface::P010Le, true, data.as_slice())),
            Pixels::Surface(format, data) => (*format, data.as_slice()),
            Pixels::Mapped(lease) if lease.size == self.size => (lease.format, lease.bytes()),
            _ => return None,
        };
        (bytes.len() == self.bytes).then_some((format == SurfaceFormat::P010Le, format == SurfaceFormat::Nv12 { dither: false }, bytes))
    }

    pub(super) fn pair<'a>(&'a self, picture: &'a Pixels, index: u64) -> Option<(u64, &'a [u8], &'a [u8])> {
        let (previous, prior) = self.last.as_ref()?;
        if previous.checked_add(1)? != index {
            return None;
        }
        let (ten, byte_source, old) = self.view(prior)?;
        let (next_ten, next_source, new) = self.view(picture)?;
        (ten == next_ten && byte_source == next_source).then_some((*previous, old, new))
    }

    /// The display tick was accepted. Borrowed uploads need a tight copy
    /// only when they changed, and only after releasing the old grant's
    /// occupant. Allocation refusal breaks the chain without a retry.
    pub(super) fn record(&mut self, current: Prepared, index: u64, repeated: bool) -> Option<bool> {
        self.origin = current.origin;
        let borrowed = match current.picture.as_ref() {
            Pixels::Mapped(_) => true,
            Pixels::Surface(_, bytes) | Pixels::ByteSurface(_, bytes) => bytes.capacity() > self.bytes,
            _ => return None,
        };
        if !borrowed {
            self.last = Some((index, current.picture));
            return Some(false);
        }
        if repeated && let Some((previous, _)) = &mut self.last {
            *previous = index;
            return Some(false);
        }
        self.last = None;
        let copy = |bytes: &[u8]| {
            let mut out = self.buffer()?;
            out.extend_from_slice(bytes);
            Some(out)
        };
        let owned = match current.picture.as_ref() {
            Pixels::Mapped(lease) => Pixels::Surface(lease.format, copy(lease.bytes())?),
            Pixels::Surface(format, bytes) => Pixels::Surface(*format, copy(bytes)?),
            Pixels::ByteSurface(format, bytes) => Pixels::ByteSurface(*format, copy(bytes)?),
            _ => return None,
        };
        self.last = Some((index, Arc::new(owned)));
        Some(true)
    }

    /// Repeat-only jobs use the previous allocation's weak identity. A
    /// copy cannot keep that identity alive, so never copy a lease here.
    pub(super) fn retain_owned(&mut self, picture: &Arc<Pixels>, index: u64) {
        self.clear();
        if let Pixels::Surface(_, bytes) | Pixels::ByteSurface(_, bytes) = picture.as_ref()
            && bytes.len() == self.bytes
            && bytes.capacity() == self.bytes
        {
            self.last = Some((index, Arc::clone(picture)));
        }
    }

    pub(super) fn clear(&mut self) {
        self.last = None;
        self.origin = None;
    }
}

// A fresh readback can repeat even when the previous render window is
// gone. Compare in place before reserving scratch for another packing.
fn same_codes(frame: &Frame420, packed: &[u8]) -> bool {
    match frame {
        Frame420::Bits8(p) => {
            let Some(uv) = packed.strip_prefix(p.y.as_slice()) else { return false };
            uv.iter().copied().eq(p.u.iter().zip(&p.v).flat_map(|(&u, &v)| [u, v]))
        }
        Frame420::Bits10(p) => {
            let uv = p.u.iter().zip(&p.v).flat_map(|(&u, &v)| [u, v]);
            let words = packed.chunks_exact(2);
            words.remainder().is_empty()
                && words.len() == p.y.len() + p.u.len() + p.v.len()
                && words.zip(p.y.iter().copied().chain(uv)).all(|(word, code)| code.checked_mul(64) == Some(u16::from_le_bytes([word[0], word[1]])))
        }
    }
}

// Match the helper's planar-to-pipe layout. Codes are already composited,
// dithered and quantized. Reject overflow before a shift could discard it.
fn pack(frame: &Frame420, render: BitDepth, mut out: Vec<u8>) -> Option<Pixels> {
    let byte = render == BitDepth::Bpc8;
    match frame {
        Frame420::Bits8(p) => {
            out.extend_from_slice(&p.y);
            for (&u, &v) in p.u.iter().zip(&p.v) {
                out.extend_from_slice(&[u, v]);
            }
            Some(if byte { Pixels::ByteSurface(ByteSurface::Nv12, out) } else { Pixels::Surface(SurfaceFormat::Nv12 { dither: true }, out) })
        }
        Frame420::Bits10(p) => {
            let uv = p.u.iter().zip(&p.v).flat_map(|(&u, &v)| [u, v]);
            for code in p.y.iter().copied().chain(uv) {
                if code > 1023 {
                    return None;
                }
                out.extend_from_slice(&(code << 6).to_le_bytes());
            }
            Some(if byte { Pixels::ByteSurface(ByteSurface::P010Le, out) } else { Pixels::Surface(SurfaceFormat::P010Le, out) })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_raster::yuv::Planes;

    #[test]
    fn main10_preserves_low_bits_and_uv_order_and_rejects_overflow() {
        let mut planes = Planes { y: vec![0, 1, 2, 3, 64, 511, 940, 1023], u: vec![512, 513], v: vec![960, 65] };
        for render in [BitDepth::Bpc8, BitDepth::Bpc16, BitDepth::Bpc32] {
            let packed = pack(&Frame420::Bits10(planes.clone()), render, Vec::new()).unwrap();
            let bytes = match packed {
                Pixels::ByteSurface(ByteSurface::P010Le, bytes) if render == BitDepth::Bpc8 => bytes,
                Pixels::Surface(SurfaceFormat::P010Le, bytes) if render != BitDepth::Bpc8 => bytes,
                _ => panic!("P010 source changed"),
            };
            let words = bytes.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect::<Vec<_>>();
            assert_eq!(words, [0, 64, 128, 192, 4096, 32704, 60160, 65472, 32768, 61440, 32832, 4160]);
            assert!(same_codes(&Frame420::Bits10(planes.clone()), &bytes));
            let mut changed = planes.clone();
            changed.v[1] ^= 1;
            assert!(!same_codes(&Frame420::Bits10(changed), &bytes));
            let mut high = planes.clone();
            high.y[0] = 1024;
            assert!(!same_codes(&Frame420::Bits10(high), &bytes));
        }
        planes.v[1] = 1024;
        assert!(pack(&Frame420::Bits10(planes), BitDepth::Bpc16, Vec::new()).is_none());
    }

    #[test]
    fn comparison_never_crosses_a_gap_or_layout_change_and_releases_the_previous_picture() {
        let mut baseline = Baseline {
            last: None,
            origin: None,
            size: (64, 64),
            bytes: 6144,
            _budget: Budget {
                #[cfg(not(target_arch = "wasm32"))]
                _grant: None,
                #[cfg(not(target_arch = "wasm32"))]
                _credit: None,
            },
        };
        let picture = Arc::new(Pixels::ByteSurface(ByteSurface::Nv12, vec![16; 6144]));
        let next = Pixels::ByteSurface(ByteSurface::Nv12, vec![17; 6144]);
        let other = Pixels::ByteSurface(ByteSurface::P010Le, vec![17; 6144]);
        let weak = Arc::downgrade(&picture);
        let first = baseline.prepare(&picture, 8, BitDepth::Bpc8).unwrap();
        baseline.record(first, 4, false).unwrap();
        drop(picture);
        assert!(baseline.pair(&next, 5).is_some());
        assert!(baseline.pair(&other, 5).is_none());
        assert!(baseline.pair(&next, 6).is_none());
        baseline.clear();
        assert!(baseline.pair(&next, 5).is_none());
        assert!(weak.upgrade().is_none());
    }
}
