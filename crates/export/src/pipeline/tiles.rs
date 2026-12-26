//! Exact CPU movie tiles for opaque, translated solid layers. A tile is a run
//! of identical 2×2 cells in both axes, not an estimate from sampled pixels.

use std::borrow::Cow;
use std::sync::Arc;

use effectcraft_project::render_queue::Channels;
use effectcraft_project::{BitDepth, Comp};
use effectcraft_raster::Image;
use effectcraft_raster::yuv::{Codes420, Frame420, Planes, Yuv420};

use super::{Cx, Last, Proof};
use crate::cert::{Card, cards};
use crate::encode::{Input, Pixels};

/// Byte-derived Ten and native Main10 have different rounding. Keep them
/// separate even though both end up in low-aligned u16 planes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Bytes(Yuv420),
    Main10(bool),
}

impl Mode {
    fn new(depth: BitDepth, input: Input) -> Option<Self> {
        match (depth, input) {
            (BitDepth::Bpc8, Input::Yuv420(to)) if !to.dither => Some(Self::Bytes(to)),
            (BitDepth::Bpc16 | BitDepth::Bpc32, Input::Main10 { share_with_gop }) => Some(Self::Main10(share_with_gop)),
            _ => None,
        }
    }

    fn accepts(self, pixels: &Pixels, w: u32, h: u32) -> bool {
        match (self, pixels) {
            (Self::Bytes(to), Pixels::Yuv420(mode, frame)) => {
                to == *mode && (to.codes == Codes420::Ten) == matches!(frame, Frame420::Bits10(_)) && frame.fits(w, h)
            }
            (Self::Main10(false), Pixels::Yuv420(mode, Frame420::Bits10(p))) => *mode == Yuv420::from(Codes420::Ten) && p.fits(w, h),
            (Self::Main10(true), Pixels::Hevc10(p)) => p.fits(w, h),
            _ => false,
        }
    }
}

/// In chroma coordinates. An odd pixel edge splits one cell internally.
/// Isolate that cell by inserting *both* neighbouring boundaries. Include
/// the old edges too, or a vacated card could disappear inside a clean run.
struct Grid {
    x: Vec<usize>,
    y: Vec<usize>,
}

impl Grid {
    fn new(w: u32, h: u32, old: &[Card], now: &[Card]) -> Self {
        let axis = |end: u32, edges: fn(&Card) -> [u32; 2]| {
            let mut cuts = vec![0, end as usize / 2];
            for edge in old.iter().chain(now).flat_map(edges) {
                cuts.extend([(edge / 2) as usize, edge.div_ceil(2) as usize]);
            }
            cuts.sort_unstable();
            cuts.dedup();
            cuts
        };
        Self { x: axis(w, |c| [c.rect.x0, c.rect.x1]), y: axis(h, |c| [c.rect.y0, c.rect.y1]) }
    }

    /// Each output cell has exactly the same four layer memberships as its
    /// representative. Keep transparent canvas pixels for the real RGB packer.
    fn image(&self, now: &[Card]) -> Image {
        let mut img = Image::new(2 * (self.x.len() - 1) as u32, 2 * (self.y.len() - 1) as u32);
        for (j, row) in img.data.chunks_exact_mut(img.width as usize).enumerate() {
            let y = (2 * self.y[j / 2] + j % 2) as u32;
            for (i, pixel) in row.iter_mut().enumerate() {
                let x = (2 * self.x[i / 2] + i % 2) as u32;
                if let Some(card) = now.iter().find(|c| {
                    let r = c.rect;
                    r.x0 <= x && x < r.x1 && r.y0 <= y && y < r.y1
                }) {
                    *pixel = card.pixel;
                }
            }
        }
        img
    }

    /// Only the first differing code requires a private copy. On a complete
    /// hit leave even the previous allocation untouched. Both pictures are
    /// constant per cell phase throughout each tile by construction.
    fn expand<'a, T: Copy + Eq + Default>(&self, src: &Planes<T>, previous: Option<&'a Planes<T>>) -> Option<Cow<'a, Planes<T>>> {
        let (cw, ch) = (*self.x.last()?, *self.y.last()?);
        let sw = self.x.len() - 1;
        let mut out = match previous {
            Some(p) => Cow::Borrowed(p),
            None => Cow::Owned(Planes {
                y: vec![T::default(); 4 * cw * ch],
                u: vec![T::default(); cw * ch],
                v: vec![T::default(); cw * ch],
            }),
        };
        for (j, ys) in self.y.windows(2).enumerate() {
            for (i, xs) in self.x.windows(2).enumerate() {
                let c = j * sw + i;
                let y = 4 * j * sw + 2 * i;
                let top = [src.y[y], src.y[y + 1]];
                let bottom = [src.y[y + 2 * sw], src.y[y + 2 * sw + 1]];
                let (u, v) = (src.u[c], src.v[c]);
                if let Some(old) = previous {
                    let a = ys[0] * cw + xs[0];
                    let b = 4 * ys[0] * cw + 2 * xs[0];
                    if old.u[a] == u && old.v[a] == v && old.y[b..b + 2] == top && old.y[b + 2 * cw..][..2] == bottom {
                        continue;
                    }
                }
                let dst = out.to_mut();
                for cy in ys[0]..ys[1] {
                    let chroma = cy * cw + xs[0]..cy * cw + xs[1];
                    dst.u[chroma.clone()].fill(u);
                    dst.v[chroma].fill(v);
                    for (dy, pair) in [top, bottom].into_iter().enumerate() {
                        let start = (2 * cy + dy) * 2 * cw;
                        let row = &mut dst.y[start + 2 * xs[0]..start + 2 * xs[1]];
                        row.as_chunks_mut::<2>().0.fill(pair);
                    }
                }
            }
        }
        Some(out)
    }

    fn picture(&self, small: Pixels, previous: Option<&Arc<Pixels>>) -> Option<Arc<Pixels>> {
        fn finish<T: Clone>(p: Cow<'_, Planes<T>>, wrap: impl FnOnce(Planes<T>) -> Pixels) -> Option<Pixels> {
            match p {
                Cow::Borrowed(_) => None,
                Cow::Owned(p) => Some(wrap(p)),
            }
        }
        let old = previous.map(Arc::as_ref);
        let next = match small {
            Pixels::Yuv420(to, Frame420::Bits8(src)) => {
                let prior = match old {
                    Some(Pixels::Yuv420(_, Frame420::Bits8(p))) => Some(p),
                    None => None,
                    _ => return None,
                };
                finish(self.expand(&src, prior)?, |p| Pixels::Yuv420(to, Frame420::Bits8(p)))
            }
            Pixels::Yuv420(to, Frame420::Bits10(src)) => {
                let prior = match old {
                    Some(Pixels::Yuv420(_, Frame420::Bits10(p))) => Some(p),
                    None => None,
                    _ => return None,
                };
                finish(self.expand(&src, prior)?, |p| Pixels::Yuv420(to, Frame420::Bits10(p)))
            }
            Pixels::Hevc10(src) => {
                let prior = match old {
                    Some(Pixels::Hevc10(p)) => Some(p.as_ref()),
                    None => None,
                    _ => return None,
                };
                finish(self.expand(&src, prior)?, |p| Pixels::Hevc10(Arc::new(p)))
            }
            _ => return None,
        };
        next.map(Arc::new).or_else(|| previous.cloned())
    }
}

impl Cx<'_> {
    pub(super) fn tile_movie(
        &self,
        comp: &Comp,
        ks: &[u64],
        tail: Option<Last<Pixels>>,
        (channels, w, h): (Channels, u32, u32),
        input: Input,
    ) -> Option<(Mode, Vec<Arc<Pixels>>)> {
        let mode = Mode::new(self.project.settings.bit_depth, input)?;
        if !self.can_hold()
            || !self.job.options.strict_footage
            || self.frame_times.is_some()
            || self.kept.is_some()
            || self.choice()?.renderer != crate::JobRenderer::Cpu
            || !std::ptr::eq(comp, self.comp()?)
            || (w, h) != (comp.width, comp.height)
            || channels != Channels::Rgb
        {
            return None;
        }
        let first = *ks.first()?;
        let tail = tail.filter(|b| {
            b.proof == Some(Proof::Tiles(self.number, mode)) && b.frame.checked_add(1) == Some(first) && mode.accepts(&b.picture, w, h)
        });
        // Validate every requested sample before allocating any full planes.
        let poses = cards(self.job, tail.as_ref().map(|b| b.frame), ks)?;
        let mut old = tail.as_ref().map(|_| poses[0].as_slice());
        let mut picture = tail.map(|b| b.picture);
        let mut out = Vec::with_capacity(ks.len());
        for now in poses.iter().skip(usize::from(old.is_some())) {
            if !self.can_hold() {
                return None;
            }
            if old != Some(now.as_slice()) {
                let grid = Grid::new(w, h, old.unwrap_or_default(), now);
                let img = grid.image(now);
                let small = input.pack(self, comp, &img, channels, img.width, img.height);
                if !mode.accepts(&small, img.width, img.height) {
                    return None;
                }
                picture = Some(grid.picture(small, picture.as_ref())?);
            }
            out.push(Arc::clone(picture.as_ref()?));
            old = Some(now);
        }
        self.can_hold().then_some((mode, out))
    }
}
