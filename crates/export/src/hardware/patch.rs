//! Keep the immediately preceding owned movie surface for an exact
//! comparison. Never extend a GPU mapping or retain a render window.
use super::{Arc, HardwareRequest, Pixels};

pub(super) struct Baseline {
    last: Option<(u64, Arc<Pixels>)>,
    bytes: usize,
    #[cfg(not(target_arch = "wasm32"))]
    _grant: Option<crate::resources::Grant>,
    #[cfg(not(target_arch = "wasm32"))]
    _credit: Option<crate::credits::Permit>,
}

impl Baseline {
    pub(super) fn new(request: &HardwareRequest) -> Option<Self> {
        let pixels = (request.width as usize).checked_mul(request.height as usize)?;
        let bytes = pixels.checked_mul(3)? / if request.bit_depth == 10 { 1 } else { 2 };
        if bytes > 32 << 20 || request.frames < 2 {
            return None;
        }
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
            last: None,
            bytes,
            #[cfg(not(target_arch = "wasm32"))]
            _grant: grant,
            #[cfg(not(target_arch = "wasm32"))]
            _credit: credit,
        })
    }

    pub(super) fn accepts(&self, picture: &Pixels) -> bool {
        match picture {
            Pixels::ByteSurface(_, data) | Pixels::Surface(_, data) => data.len() == self.bytes && data.capacity() <= self.bytes,
            _ => false,
        }
    }

    pub(super) fn pair<'a>(&'a self, picture: &'a Pixels, index: u64) -> Option<(u64, &'a [u8], &'a [u8])> {
        let (previous, prior) = self.last.as_ref()?;
        if previous.checked_add(1)? != index {
            return None;
        }
        // The first surface went through the ordinary depth, size and
        // render-source checks. A different layout must do so again.
        match (prior.as_ref(), picture) {
            (Pixels::ByteSurface(a, old), Pixels::ByteSurface(b, new)) if a == b => Some((*previous, old, new)),
            (Pixels::Surface(a, old), Pixels::Surface(b, new)) if a == b => Some((*previous, old, new)),
            _ => None,
        }
    }

    pub(super) fn record(&mut self, picture: &Arc<Pixels>, index: u64) {
        self.last = Some((index, Arc::clone(picture)));
    }

    pub(super) fn clear(&mut self) {
        self.last = None;
    }
}

#[cfg(test)]
mod tests {
    use super::{Arc, Baseline, Pixels};
    use crate::encode::ByteSurface;

    #[test]
    fn comparison_never_crosses_a_gap_or_layout_change_and_releases_the_previous_picture() {
        let mut baseline = Baseline {
            last: None,
            bytes: 6144,
            #[cfg(not(target_arch = "wasm32"))]
            _grant: None,
            #[cfg(not(target_arch = "wasm32"))]
            _credit: None,
        };
        let picture = Arc::new(Pixels::ByteSurface(ByteSurface::Nv12, vec![16; 6144]));
        let next = Pixels::ByteSurface(ByteSurface::Nv12, vec![17; 6144]);
        let other = Pixels::ByteSurface(ByteSurface::P010Le, vec![17; 6144]);
        let weak = Arc::downgrade(&picture);
        baseline.record(&picture, 4);
        drop(picture);
        assert!(baseline.pair(&next, 5).is_some());
        assert!(baseline.pair(&other, 5).is_none());
        assert!(baseline.pair(&next, 6).is_none());
        baseline.clear();
        assert!(baseline.pair(&next, 5).is_none());
        assert!(weak.upgrade().is_none());
    }
}
