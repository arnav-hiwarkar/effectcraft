//! Only for complete 8-bpc CPU canvases. Wait until the shape and input
//! are known before drawing even one row or allocating the destination.
use std::ops::Range;

use effectcraft_raster::whole;
use effectcraft_raster::yuv::{Codes420, Frame420, Planes, Yuv420, mean_rows, yuv420_row_pair_strided};
use effectcraft_render::ByteRows;
use rayon::prelude::*;

use super::{Input, Pixels};

fn complete_cells(rows: &ByteRows<'_>, (w, h): (u32, u32)) -> bool {
    rows.size() == (w, h) && w > 0 && h > 0 && w.is_multiple_of(2) && h.is_multiple_of(2)
}

/// VP9 averages RGB before computing chroma. Never send it through the
/// difference-averaging matrix, even for the one-cell background fill.
pub(super) fn pack_mean(to: Yuv420, rows: &ByteRows<'_>, size: (u32, u32)) -> Option<Pixels> {
    if to.codes != Codes420::EightMean || to.dither || !complete_cells(rows, size) {
        return None;
    }
    Some(Pixels::Yuv420(to, Frame420::Bits8(write_planes(rows, mean_rows)?)))
}

pub(super) fn pack(input: Input, rows: &ByteRows<'_>, size: (u32, u32)) -> Option<Pixels> {
    if !complete_cells(rows, size) {
        return None;
    }
    match input {
        Input::ByteSurface(layout) => Some(Pixels::ByteSurface(layout, layout.pack_rows(rows)?)),
        Input::Yuv420(to) if !to.dither => {
            let frame = match to.codes {
                Codes420::Eight => Frame420::Bits8(planar(rows, |v| whole(v + 0.5) as u8)?),
                Codes420::Ten => Frame420::Bits10(planar(rows, |v| whole(4.0 * v + 0.5) as u16)?),
                Codes420::EightMean => return None,
            };
            Some(Pixels::Yuv420(to, frame))
        }
        _ => None,
    }
}

/// The first pair precedes the second in the same allocation. Split before
/// trimming so a relocation can never clobber the other span.
pub(super) fn packed_runs<'a>(
    rows: &ByteRows<'_>,
    pair: usize,
    scratch: &'a mut Vec<[u8; 4]>,
    fill: [u8; 4],
) -> impl Iterator<Item = (Range<usize>, &'a [[u8; 4]])> {
    let [a, b] = rows.draw_pair_runs(pair, scratch);
    let (left, right) = scratch.split_at_mut(2 * a.len());
    [(a, left), (b, right)].into_iter().map(move |(cols, pixels)| trim_pair(pixels, cols, fill)).filter(|(cols, _)| !cols.is_empty())
}

/// A flushed or cached background can be flat even under a moving
/// overlay. Prove each omitted block against the packed fill pixel on
/// BOTH rows. On dense images the first and last blocks usually differ
/// immediately, so there is no interior scan or extra copy.
fn trim_pair(scratch: &mut [[u8; 4]], cols: Range<usize>, fill: [u8; 4]) -> (Range<usize>, &[[u8; 4]]) {
    let width = cols.len();
    if width < 16 {
        return (cols, scratch);
    }
    let changed = effectcraft_raster::warp::byte_pair_content(scratch, fill);
    if changed.is_empty() {
        return (0..0, &[]);
    }
    let (start, end) = (changed.start, changed.end);
    let len = end - start;
    // Limit relocation to at most the number of pixels saved.
    if len > width / 2 {
        return (cols, scratch);
    }
    scratch.copy_within(start..end, 0);
    scratch.copy_within(width + start..width + end, len);
    (cols.start + start..cols.start + end, &scratch[..2 * len])
}

fn planar<T: Default + Copy + Send + Sync>(rows: &ByteRows<'_>, code: impl Fn(f32) -> T + Sync) -> Option<Planes<T>> {
    write_planes(rows, |pixels, _, stride, [y, u, v]| yuv420_row_pair_strided(pixels.as_flattened(), y, stride, u, v, &code))
}

fn write_planes<T: Default + Copy + Send + Sync>(rows: &ByteRows<'_>, write: impl Fn(&[[u8; 4]], usize, usize, [&mut [T]; 3]) + Sync) -> Option<Planes<T>> {
    write_planes_mode(rows, write, std::env::var_os("EFFECTCRAFT_PLANAR_GAPS").is_some_and(|v| v == "1"))
}

fn write_planes_mode<T: Default + Copy + Send + Sync>(
    rows: &ByteRows<'_>,
    write: impl Fn(&[[u8; 4]], usize, usize, [&mut [T]; 3]) + Sync,
    gaps: bool,
) -> Option<Planes<T>> {
    let (w, h) = rows.size();
    let w = w as usize;
    let n = w.checked_mul(h as usize)?;
    // Convert one actual 2×2 cell, including the four chroma additions.
    let (mut luma, mut cb, mut cr) = ([T::default(); 4], [T::default()], [T::default()]);
    let fill = rows.background();
    write(&[fill; 4], 2, 2, [&mut luma, &mut cb, &mut cr]);
    // For u8/u16 zeroed allocations can use demand-zero pages. Avoid
    // touching every page serially before the worker that owns its rows.
    let plane = |value, len| if gaps { vec![T::default(); len] } else { vec![value; len] };
    let mut p = Planes { y: plane(luma[0], n), u: plane(cb[0], n / 4), v: plane(cr[0], n / 4) };
    let pairs = p.y.par_chunks_exact_mut(2 * w).zip(p.u.par_chunks_exact_mut(w / 2)).zip(p.v.par_chunks_exact_mut(w / 2));
    pairs.enumerate().for_each_init(Vec::new, |scratch, (i, ((y, u), v))| {
        let mut end = 0;
        let background = |start: usize, stop: usize, y: &mut [T], u: &mut [T], v: &mut [T]| {
            if gaps && start < stop {
                y[start..stop].fill(luma[0]);
                y[w + start..w + stop].fill(luma[0]);
                u[start / 2..stop / 2].fill(cb[0]);
                v[start / 2..stop / 2].fill(cr[0]);
            }
        };
        for (cols, pixels) in packed_runs(rows, i, scratch, fill) {
            background(end, cols.start, y, u, v);
            end = cols.end;
            let uv = cols.start / 2..cols.end / 2;
            write(pixels, cols.len(), w, [&mut y[cols.start..], &mut u[uv.clone()], &mut v[uv]]);
        }
        background(end, w, y, u, v);
    });
    Some(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encode::ByteSurface;
    use effectcraft_color::Label;
    use effectcraft_project::{Comp, ItemKind, LayerSource, Project, Solid, Value, build};
    use effectcraft_raster::Pack;
    use effectcraft_render::{NoFootage, RenderOpts, Renderer};
    use effectcraft_time::{FrameRate, Tick};

    #[test]
    fn flat_margins_keep_single_byte_changes_on_either_row_and_in_the_short_tail() {
        let fill = [166, 168, 0, 255];
        let width = 130;
        for x in [0, 63, 129] {
            for row in 0..2 {
                let mut pair = vec![fill; 2 * width];
                pair[row * width + x][0] += 1;
                let original = pair.clone();
                let (cols, pair) = trim_pair(&mut pair, 6..6 + width, fill);
                assert!(cols.contains(&(6 + x)) && cols.len() < width);
                assert!(cols.start.is_multiple_of(2) && cols.end.is_multiple_of(2));
                let mut restored = vec![fill; 2 * width];
                for (dst, src) in restored.chunks_exact_mut(width).zip(pair.chunks_exact(cols.len())) {
                    dst[cols.start - 6..cols.end - 6].copy_from_slice(src);
                }
                assert_eq!(restored, original);
            }
        }
        let mut blank = vec![fill; 2 * width];
        let (cols, blank) = trim_pair(&mut blank, 0..width, fill);
        assert!(cols.is_empty());
        assert!(blank.is_empty());
    }

    #[test]
    fn disjoint_cards_preserve_both_spans_and_the_fill_between_them() {
        let mut project = Project::default();
        let (w, h) = (514, 34);
        let mut comp = Comp::new(w, h, FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let bg = [166.0 / 255.0, 168.0 / 255.0, 0.0];
        let solid = Solid { width: 21, height: 9, color: [0.1, 0.4, 1.0], pixel_aspect: 1.0 };
        let item = project.add_item("Card", Label::Red, None, ItemKind::Solid(solid));
        for (x, y) in [(487.25, 15.5), (25.5, 18.5)] {
            let mut layer = build::layer(&mut project, &comp, "Card", LayerSource::Solid { item }, (21, 9), None);
            layer.props.prop_mut("transform/position").unwrap().value = Value::Vec3([x, y, 0.0]);
            layer.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(63.0);
            comp.layers.push(layer);
        }
        let id = project.add_item("Comp", Label::Red, None, ItemKind::Comp(comp.into()));
        let renderer = Renderer::new(&project, &NoFootage, RenderOpts::default());
        let rgba = renderer.comp_frame_cpu_packed(id, Tick::ZERO, Pack::Over(bg));
        // The opaque WebM caller dispatches to a separate mean-colour kernel.
        let mean = Yuv420::from(Codes420::EightMean);
        let vp9 = renderer.comp_frame_cpu_packed_with(id, Tick::ZERO, Pack::Over(bg), |rows| {
            <Pixels as crate::pipeline::Picture>::from_rows(Input::Yuv420(mean), rows, (w, h))
        });
        let Ok(Pixels::Yuv420(mode, got)) = vp9 else { panic!("expected VP9 row input") };
        assert_eq!(mode, mean);
        assert_eq!(got, mean.convert(&rgba, w as usize, h as usize));
        for input in [
            Input::Yuv420(Codes420::Eight.into()),
            Input::Yuv420(Codes420::Ten.into()),
            Input::ByteSurface(ByteSurface::Nv12),
            Input::ByteSurface(ByteSurface::P010Le),
        ] {
            let result = renderer.comp_frame_cpu_packed_with(id, Tick::ZERO, Pack::Over(bg), |rows| {
                let mut scratch = Vec::new();
                let [a, b] = rows.draw_pair_runs(8, &mut scratch);
                assert!(!a.is_empty() && !b.is_empty() && a.end < b.start);
                assert!(scratch.len() < 2 * (b.end - a.start));
                if let Input::Yuv420(to) = input {
                    let candidate = match to.codes {
                        Codes420::Eight => Frame420::Bits8(write_planes_mode(
                            rows,
                            |px, _, stride, [y, u, v]| yuv420_row_pair_strided(px.as_flattened(), y, stride, u, v, |c| whole(c + 0.5) as u8),
                            true,
                        )?),
                        Codes420::Ten => Frame420::Bits10(write_planes_mode(
                            rows,
                            |px, _, stride, [y, u, v]| yuv420_row_pair_strided(px.as_flattened(), y, stride, u, v, |c| whole(4.0 * c + 0.5) as u16),
                            true,
                        )?),
                        Codes420::EightMean => panic!("mean codes are checked separately"),
                    };
                    assert_eq!(candidate, to.convert(&rgba, w as usize, h as usize));
                    let vp9 = write_planes_mode(rows, mean_rows, true)?;
                    assert_eq!(Frame420::Bits8(vp9), mean.convert(&rgba, w as usize, h as usize));
                }
                pack(input, rows, (w, h))
            });
            match (result.unwrap(), input.of_rgba8(rgba.clone(), w, h)) {
                (Pixels::Yuv420(_, got), Pixels::Yuv420(_, want)) => assert_eq!(got, want),
                (Pixels::ByteSurface(_, got), Pixels::ByteSurface(_, want)) => assert_eq!(got, want),
                _ => panic!("changed plane layout"),
            }
        }
    }

    #[test]
    fn deferred_card_and_blank_pairs_match_full_draw_at_both_depths() {
        use std::sync::Arc;

        use effectcraft_render::{disk_cache::PreviewCache, reads::ReadLog};

        let mut project = Project::default();
        let (w, h) = (66, 50);
        let mut comp = Comp::new(w, h, FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let bg = [166.0 / 255.0, 168.0 / 255.0, 0.0];
        let solid = Solid { width: 20, height: 7, color: [0.1, 0.4, 1.0], pixel_aspect: 1.0 };
        let item = project.add_item("Card", Label::Red, None, ItemKind::Solid(solid));
        let mut layer = build::layer(&mut project, &comp, "Card", LayerSource::Solid { item }, (20, 7), None);
        layer.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(63.0);
        comp.layers.push(layer);
        let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let renderer = Renderer::new(&project, &NoFootage, RenderOpts::default());
        let rgba = renderer.comp_frame_cpu_packed(id, Tick::ZERO, Pack::Over(bg));
        assert!(rgba.as_chunks::<4>().0.iter().any(|p| p[2] > 0));
        let cache = PreviewCache::default();
        let reads = ReadLog::new();
        let mut viewer = Renderer::new(&project, &NoFootage, RenderOpts::default());
        viewer.reads = Some(&reads);
        let live = cache.render(&viewer, id, Tick::ZERO, |img| Arc::new(img.packed(Pack::Premultiplied)), Vec::as_slice).unwrap();
        let hit = cache.get(&renderer, id, Tick::ZERO).unwrap();
        drop(live);
        for input in [
            Input::Yuv420(Codes420::Eight.into()),
            Input::Yuv420(Codes420::Ten.into()),
            Input::ByteSurface(ByteSurface::Nv12),
            Input::ByteSurface(ByteSurface::P010Le),
        ] {
            let result = renderer.comp_frame_cpu_packed_with(id, Tick::ZERO, Pack::Over(bg), |rows| pack(input, rows, (w, h)));
            let preview = hit.packed_with(Pack::Over(bg), |rows| pack(input, rows, (w, h)));
            for result in [result, preview] {
                let expected = input.of_rgba8(rgba.clone(), w, h);
                match (result.unwrap(), expected) {
                    (Pixels::Yuv420(_, actual), Pixels::Yuv420(_, full)) => assert_eq!(actual, full),
                    (Pixels::ByteSurface(layout, actual), Pixels::ByteSurface(_, full)) => {
                        assert_eq!(actual, full);
                        if layout == ByteSurface::P010Le {
                            let y = u16::from_le_bytes([actual[0], actual[1]]);
                            // Y8 rounds up at this tie. Rounding in ten-bit units retains two extra codes.
                            assert_eq!(y, 598 << 6);
                            assert!(actual.as_chunks::<2>().0.iter().all(|word| word[0] & 63 == 0));
                        }
                    }
                    _ => panic!("changed plane layout"),
                }
            }
        }
        for input in [Input::Main10 { share_with_gop: false }, Input::Yuv420(Codes420::EightMean.into())] {
            let result = renderer.comp_frame_cpu_packed_with(id, Tick::ZERO, Pack::Over(bg), |rows| pack(input, rows, (w, h)));
            assert!(matches!(result, Err(bytes) if bytes == rgba));
            let preview = hit.packed_with(Pack::Over(bg), |rows| pack(input, rows, (w, h)));
            assert!(matches!(preview, Err(bytes) if bytes == rgba));
        }
    }
}
