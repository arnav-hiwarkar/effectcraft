//! Convert a rectangle of the joint grid. Coordinates stay absolute through
//! composition and dither. Only the packer's contiguous input is smaller.

use std::ops::Range;
use std::sync::Arc;

use super::{Card, Frame420, Grid, Pixels, Planes};

pub(super) struct Window {
    pub(super) grid: Grid,
    cols: Range<usize>,
    rows: Range<usize>,
}

impl Window {
    pub(super) fn changed(grid: &Grid, old: &[Card], now: &[Card]) -> Option<Self> {
        let total = (grid.x.len() - 1) * (grid.y.len() - 1);
        // Budget for a six-code gather per representative on a shared
        // miss. These cost heuristics never relax the split budget.
        if total < 64 {
            return None;
        }
        // Outside the union of both unmatched stacks, all four pixels
        // see the same ordered sequence of evaluated paints. A deletion
        // or insertion can leave one of the middle slices empty.
        let prefix = old.iter().zip(now).take_while(|(a, b)| a == b).count();
        let (a, b) = (&old[prefix..], &now[prefix..]);
        let suffix = a.iter().rev().zip(b.iter().rev()).take_while(|(a, b)| a == b).count();
        let mut rects = a[..a.len() - suffix].iter().chain(&b[..b.len() - suffix]).map(|c| c.rect);
        let mut bounds = rects.next()?;
        for r in rects {
            bounds.x0 = bounds.x0.min(r.x0);
            bounds.y0 = bounds.y0.min(r.y0);
            bounds.x1 = bounds.x1.max(r.x1);
            bounds.y1 = bounds.y1.max(r.y1);
        }
        // Include whole mixed cells at both ends, even for a one-pixel move.
        let span = |axis: &[usize], lo: u32, hi: u32| {
            let start = axis.binary_search(&((lo / 2) as usize)).ok()?;
            let end = axis.binary_search(&(hi.div_ceil(2) as usize)).ok()?;
            (start < end).then_some(start..end)
        };
        let cols = span(&grid.x, bounds.x0, bounds.x1)?;
        let rows = span(&grid.y, bounds.y0, bounds.y1)?;
        if cols.len() * rows.len() > total / 4 {
            return None;
        }
        let grid = Grid { x: grid.x[cols.start..=cols.end].to_vec(), y: grid.y[rows.start..=rows.end].to_vec() };
        Some(Self { grid, cols, rows })
    }

    /// Rebuild the compact representatives after direct patching declines.
    /// The fresh expansion can then release its reference to the old frame.
    pub(super) fn restore(&self, grid: &Grid, part: Pixels, old: &Pixels) -> Option<Pixels> {
        match (part, old) {
            (Pixels::Yuv420(to, Frame420::Bits8(p)), Pixels::Yuv420(_, Frame420::Bits8(prior))) => {
                Some(Pixels::Yuv420(to, Frame420::Bits8(self.planes(grid, &p, prior))))
            }
            (Pixels::Yuv420(to, Frame420::Bits10(p)), Pixels::Yuv420(_, Frame420::Bits10(prior))) => {
                Some(Pixels::Yuv420(to, Frame420::Bits10(self.planes(grid, &p, prior))))
            }
            (Pixels::Hevc10(p), Pixels::Hevc10(prior)) => Some(Pixels::Hevc10(Arc::new(self.planes(grid, &p, prior)))),
            _ => None,
        }
    }

    fn planes<T: Copy>(&self, grid: &Grid, part: &Planes<T>, old: &Planes<T>) -> Planes<T> {
        let (sw, sh) = (grid.x.len() - 1, grid.y.len() - 1);
        let cw = grid.x[sw];
        let cells = sw * sh;
        let mut dst = Planes { y: Vec::with_capacity(4 * cells), u: Vec::with_capacity(cells), v: Vec::with_capacity(cells) };
        for (j, &cy) in grid.y[..sh].iter().enumerate() {
            for dy in 0..2 {
                for (i, &cx) in grid.x[..sw].iter().enumerate() {
                    let (src, stride, x, y) = if self.rows.contains(&j) && self.cols.contains(&i) {
                        (part, self.cols.len(), i - self.cols.start, j - self.rows.start)
                    } else {
                        (old, cw, cx, cy)
                    };
                    let luma = 2 * ((2 * y + dy) * stride + x);
                    dst.y.extend_from_slice(&src.y[luma..luma + 2]);
                    if dy == 0 {
                        dst.u.push(src.u[y * stride + x]);
                        dst.v.push(src.v[y * stride + x]);
                    }
                }
            }
        }
        dst
    }
}
