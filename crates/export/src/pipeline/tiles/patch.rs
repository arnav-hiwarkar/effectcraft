//! A released movie tail can donate its plane storage. A picture still in
//! the current batch or owned by the encoder always stays immutable.

use std::sync::Arc;

use effectcraft_raster::yuv::{Frame420, Planes};

use super::{Grid, Pixels};

struct Dirty {
    tiles: Vec<(usize, usize)>,
    cells: usize,
}

impl Grid {
    /// Only a joint grid, including both dither footprints, can supply a
    /// predecessor. An independent expansion after a cut always starts fresh.
    pub(super) fn deliver(&self, small: Pixels, mut previous: Option<Arc<Pixels>>) -> Option<(Arc<Pixels>, bool)> {
        // The count is just an admission hint. try_unwrap arbitrates races
        // with a weak observer and retires the encoder's old identity.
        if let Some(old) = previous.take_if(|p| Arc::strong_count(p) == 1)
            && let Some(result) = self.patch(&small, old)
        {
            return Some(result);
        }
        let next = self.picture(small, previous.as_ref())?;
        let held = previous.as_ref().is_some_and(|old| Arc::ptr_eq(old, &next));
        Some((next, held))
    }

    fn patch(&self, small: &Pixels, previous: Arc<Pixels>) -> Option<(Arc<Pixels>, bool)> {
        let dirty = match (small, previous.as_ref()) {
            (Pixels::Yuv420(_, Frame420::Bits8(src)), Pixels::Yuv420(_, Frame420::Bits8(old))) => self.dirty(src, old)?,
            (Pixels::Yuv420(_, Frame420::Bits10(src)), Pixels::Yuv420(_, Frame420::Bits10(old))) => self.dirty(src, old)?,
            (Pixels::Hevc10(src), Pixels::Hevc10(old)) => self.dirty(src, old)?,
            _ => return None,
        };
        if dirty.tiles.is_empty() {
            return Some((previous, true));
        }

        // Do not use make_mut: it could clone three full planes. Weak keys
        // can refer to the outer picture or to the inner HEVC planes.
        let next = match (small, Arc::try_unwrap(previous).ok()?) {
            (Pixels::Yuv420(to, Frame420::Bits8(src)), Pixels::Yuv420(_, Frame420::Bits8(mut dst))) => {
                self.write(src, &mut dst, &dirty);
                Pixels::Yuv420(*to, Frame420::Bits8(dst))
            }
            (Pixels::Yuv420(to, Frame420::Bits10(src)), Pixels::Yuv420(_, Frame420::Bits10(mut dst))) => {
                self.write(src, &mut dst, &dirty);
                Pixels::Yuv420(*to, Frame420::Bits10(dst))
            }
            (Pixels::Hevc10(src), Pixels::Hevc10(dst)) => {
                let mut planes = Arc::try_unwrap(dst).ok()?;
                self.write(src, &mut planes, &dirty);
                Pixels::Hevc10(Arc::new(planes))
            }
            _ => return None,
        };
        Some((Arc::new(next), false))
    }

    /// Cap work before changing any sample. A dense miss keeps the regular
    /// band expander, including its repeated-row and full-width fast paths.
    fn dirty<T: Eq>(&self, src: &Planes<T>, old: &Planes<T>) -> Option<Dirty> {
        let cw = *self.x.last()?;
        let mut dirty = Dirty { tiles: Vec::new(), cells: 0 };
        for (j, y) in self.y.windows(2).enumerate() {
            for (i, x) in self.x.windows(2).enumerate() {
                if self.matches_cell(src, old, i, j, cw) {
                    continue;
                }
                dirty.cells += (x[1] - x[0]) * (y[1] - y[0]);
                if dirty.cells > old.u.len() / 4 || dirty.tiles.len() == 64 {
                    return None;
                }
                dirty.tiles.push((i, j));
            }
        }
        Some(dirty)
    }

    fn write<T: Copy>(&self, src: &Planes<T>, dst: &mut Planes<T>, dirty: &Dirty) {
        let cw = self.x[self.x.len() - 1];
        let sw = self.x.len() - 1;
        let y = dst.y.as_chunks_mut::<2>().0;
        let rows = src.y.as_chunks::<2>().0;
        for &(i, j) in &dirty.tiles {
            let c = j * sw + i;
            let (left, right) = (self.x[i], self.x[i + 1]);
            for cy in self.y[j]..self.y[j + 1] {
                let start = cy * cw;
                dst.u[start + left..start + right].fill(src.u[c]);
                dst.v[start + left..start + right].fill(src.v[c]);
                for dy in 0..2 {
                    let line = (2 * cy + dy) * cw;
                    y[line + left..line + right].fill(rows[(2 * j + dy) * sw + i]);
                }
            }
        }
        log::trace!(target: "effectcraft_export", "tiles420 cells={} representatives={} written={} copied=false", dst.u.len(), src.u.len(), dirty.cells);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_raster::yuv::Codes420;

    #[test]
    fn released_main10_tail_keeps_storage_but_retires_both_weak_identities_on_a_change() {
        let grid = Grid { x: vec![0, 2, 18, 21], y: vec![0, 3, 14, 16] };
        let mut cell = Planes { y: (400u16..436).collect(), u: (500..509).collect(), v: (600..609).collect() };
        let old = Arc::new(grid.expand(&cell, None).unwrap().into_owned());
        let storage = [old.y.as_ptr(), old.u.as_ptr(), old.v.as_ptr()];
        let deep = Arc::downgrade(&old);
        let picture = Arc::new(Pixels::Hevc10(old));
        let serial = Arc::downgrade(&picture);
        let (same, held) = grid.deliver(Pixels::Hevc10(Arc::new(cell.clone())), Some(picture)).unwrap();
        assert!(held && Arc::ptr_eq(&same, &serial.upgrade().unwrap()));
        // Change only chroma at one corner and the last luma phase at the
        // opposite corner. Both cover several output rows and columns.
        cell.u[0] += 1;
        *cell.y.last_mut().unwrap() += 1;
        let expected = grid.expand(&cell, None).unwrap().into_owned();
        let (next, held) = grid.deliver(Pixels::Hevc10(Arc::new(cell)), Some(same)).unwrap();
        assert!(!held && serial.upgrade().is_none() && deep.upgrade().is_none());
        let Pixels::Hevc10(p) = next.as_ref() else { panic!() };
        assert_eq!(storage, [p.y.as_ptr(), p.u.as_ptr(), p.v.as_ptr()]);
        assert_eq!(p.as_ref(), &expected);
    }

    #[test]
    fn a_retained_encoder_input_or_movie_picture_cannot_be_patched() {
        let grid = Grid { x: vec![0, 12, 13], y: vec![0, 10] };
        let mut cell = Planes { y: vec![500u16; 8], u: vec![511; 2], v: vec![513; 2] };
        let before = grid.expand(&cell, None).unwrap().into_owned();
        cell.v[1] += 1;
        let after = grid.expand(&cell, None).unwrap().into_owned();
        let encoder = Arc::new(before.clone());
        let picture = Arc::new(Pixels::Hevc10(Arc::clone(&encoder)));
        let (next, held) = grid.deliver(Pixels::Hevc10(Arc::new(cell.clone())), Some(picture)).unwrap();
        let Pixels::Hevc10(p) = next.as_ref() else { panic!() };
        assert!(!held);
        assert_eq!(p.as_ref(), &after);
        assert_eq!(encoder.as_ref(), &before);

        let packed = |p| Pixels::Yuv420(Codes420::Ten.into(), Frame420::Bits10(p));
        let movie = Arc::new(packed(before.clone()));
        let (changed, held) = grid.deliver(packed(cell), Some(Arc::clone(&movie))).unwrap();
        assert!(!held);
        assert!(matches!(movie.as_ref(), Pixels::Yuv420(_, Frame420::Bits10(p)) if p == &before));
        assert!(matches!(changed.as_ref(), Pixels::Yuv420(_, Frame420::Bits10(p)) if p == &after));
    }
}
