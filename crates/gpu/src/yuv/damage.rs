//! Reuse only a completed slot's own pixels. Repack whole 64×16 groups:
//! no chroma cell, packed word or dither coordinate straddles the boundary.

use std::sync::Arc;

use effectcraft_raster::yuv::Codes420;

use super::{Buffers, Layout, MovieKernel, Target};
use crate::damage::{Change, Frame, Snapshot};

// The stamp follows this allocation through the pool. It is visible only
// after successful completion, view release and unmap. A Weak does not keep
// the old canvas (or a texture pool lease) alive.
pub(super) struct Packed {
    source: Snapshot,
    pipeline: wgpu::ComputePipeline,
    // Canonical parameters, excluding the transient dispatch offset.
    params: [u8; 32],
}

pub(super) enum Work {
    Full,
    Hold,
    Patch(Patch),
}

pub(super) struct Patch {
    pub extent: Layout,
    first_col: u32,
    first_row: u32,
    pub second_row: Option<u32>,
    footprint: Footprint,
    pub params: [u8; 32],
    pub writes: u64,
    pub active: u64,
    pub loads: u64,
}

/// Native kernels own whole output words in 64×16 groups. The coverage
/// plane follows Cr and has the luma pitch. Only 4:2:0 halves the row count.
#[derive(Clone, Copy)]
pub(super) enum Footprint {
    Yuv420 { codes: Codes420, interleaved: bool },
    Rgba,
    Vp9Alpha,
    Master { full: bool, alpha: bool, origin: (u32, u32) },
}

impl Footprint {
    /// (byte stride, luma rows per output row) in physical buffer order.
    /// Unused planes have zero pitch.
    fn planes(self, layout: Layout) -> [(u64, u64); 4] {
        let (row, chroma) = layout.strides();
        let y = (u64::from(row), 1);
        let c = (u64::from(chroma), 2);
        let none = (0, 1);
        match self {
            Self::Yuv420 { interleaved: true, .. } => [y, (y.0, 2), none, none],
            Self::Yuv420 { interleaved: false, .. } => [y, c, c, none],
            Self::Rgba => [(4 * u64::from(layout.w), 1), none, none, none],
            Self::Vp9Alpha => [y, c, c, y],
            Self::Master { full, alpha, .. } => {
                let uv = if full { y } else { (c.0, 1) };
                [y, uv, uv, if alpha { y } else { none }]
            }
        }
    }

    fn bytes(self, layout: Layout) -> u64 {
        self.planes(layout).into_iter().map(|(pitch, step)| pitch * u64::from(layout.h).div_ceil(step)).sum()
    }

    /// Active bytes and logical RGBA32F taps. Odd edge taps are repeated
    /// only for the colour mean. Master 422 uses the last left pixel twice.
    fn traffic(self, extent: Layout) -> (u64, u64) {
        let (w, h) = (u64::from(extent.w), u64::from(extent.h));
        let pixels = w * h;
        let cells = w.div_ceil(2) * h.div_ceil(2);
        match self {
            Self::Yuv420 { codes, .. } => {
                let taps = if codes == Codes420::EightMean { 4 * cells } else { pixels };
                ((pixels + 2 * cells) * u64::from(extent.sample), taps)
            }
            Self::Rgba => (4 * pixels, pixels),
            Self::Vp9Alpha => (2 * (pixels + cells), 4 * cells),
            Self::Master { full, alpha, .. } => {
                let chroma = if full { pixels } else { w.div_ceil(2) * h };
                (2 * (pixels * (1 + u64::from(alpha)) + 2 * chroma), pixels)
            }
        }
    }
}

impl Work {
    /// A completed slot already contains identical clean rows in storage
    /// and staging. Copy the union of the touched rows once per plane.
    pub(super) fn bands(&self, full: Layout, target: Target) -> Option<Vec<(u64, u64)>> {
        let Self::Patch(p) = self else { return None };
        if !target.staged() || p.extent.h >= full.h {
            return None;
        }
        let range = |y: u32| (y, (y + p.extent.h).min(full.h));
        let mut rows = [range(p.first_row), (0, 0)];
        if let Some(second) = p.second_row {
            rows[1] = range(second);
            rows.sort_unstable();
            if rows[0].1 >= rows[1].0 {
                rows[0].1 = rows[0].1.max(rows[1].1);
                rows[1] = (0, 0);
            }
        }
        let mut base = 0;
        let mut bands = Vec::with_capacity(4);
        for (pitch, step) in p.footprint.planes(full) {
            if pitch != 0 {
                for (y, end) in rows {
                    if y < end {
                        let start = base + u64::from(y) / step * pitch;
                        bands.push((start, u64::from(end - y).div_ceil(step) * pitch));
                    }
                }
                base += u64::from(full.h).div_ceil(step) * pitch;
            }
        }
        Some(bands)
    }
}

pub(super) fn plan(frame: Option<Arc<Frame>>, cached: Option<&Buffers>, kernel: &MovieKernel) -> (Option<Packed>, Work) {
    let Some(frame) = frame else { return (None, Work::Full) };
    let stamp = Packed { source: frame.snapshot(), pipeline: kernel.pipe.clone(), params: kernel.params };
    // Direct planar and semiplanar buffers can share a size, usage and
    // uniforms but have entirely different word layouts.
    let prior = cached.and_then(|b| b.packed.as_ref()).filter(|p| p.pipeline == stamp.pipeline && p.params == stamp.params);
    let work = match prior.map(|p| frame.changed_since(&p.source)) {
        Some(Change::Same) => Work::Hold,
        Some(Change::Bounds(rect)) => match changed(kernel, rect) {
            Work::Full => prior
                .and_then(|p| frame.separate_landings(&p.source))
                .and_then(|pair| split_patch(kernel, pair))
                .map_or(Work::Full, Work::Patch),
            work => work,
        },
        Some(Change::Unknown) | None => Work::Full,
    };
    (Some(stamp), work)
}

fn changed(kernel: &MovieKernel, rect: [u32; 4]) -> Work {
    let l = kernel.layout;
    let mut local = rect;
    if let Some(Footprint::Master { origin: (x, y), .. }) = kernel.patch {
        // Damage covers the old and new landings in source space. Translate
        // before rounding to words or groups. An odd left crop changes which
        // two luma samples own each chroma cell.
        let [left, top, right, bottom] = rect;
        if left >= right || top >= bottom || x.saturating_add(l.w) > kernel.input_size.0 || y.saturating_add(l.h) > kernel.input_size.1 {
            return Work::Full;
        }
        let x_at = |i: u32| i.saturating_sub(x).min(l.w);
        let y_at = |i: u32| i.saturating_sub(y).min(l.h);
        local = [x_at(left), y_at(top), x_at(right), y_at(bottom)];
        if local[0] == local[2] || local[1] == local[3] {
            return Work::Hold;
        }
    } else if kernel.input_size != (l.w, l.h) {
        return Work::Full;
    }
    patch(kernel, local).map_or(Work::Full, Work::Patch)
}

// One dispatch, two Z slices of equal size. Expand each window in output
// space after crop translation. Reject even a single shared workgroup:
// racing stores to the same word are invalid even for identical values.
fn split_patch(kernel: &MovieKernel, [old, new]: [[u32; 4]; 2]) -> Option<Patch> {
    let (Work::Patch(a), Work::Patch(b)) = (changed(kernel, old), changed(kernel, new)) else { return None };
    let (x, y) = kernel.layout.groups();
    let w = a.extent.w.max(b.extent.w).next_multiple_of(64);
    let h = a.extent.h.max(b.extent.h).next_multiple_of(16);
    if 4 * u64::from(w / 64) * u64::from(h / 16) >= u64::from(x) * u64::from(y)
        || (a.first_col.abs_diff(b.first_col) < w && a.first_row.abs_diff(b.first_row) < h)
        || kernel.params[28..32] != 1.0f32.to_le_bytes()
    {
        return None;
    }
    // Account for clipped final groups separately, including row padding.
    let expanded = |p: Patch| patch(kernel, [p.first_col, p.first_row, p.first_col + w, p.first_row + h]);
    let mut first = expanded(a)?;
    let second = expanded(b)?;
    first.extent.w = w;
    first.extent.h = h;
    first.second_row = Some(second.first_row);
    first.params[28..31].copy_from_slice(&second.params[13..16]);
    first.params[31] = 0;
    first.writes += second.writes;
    first.active += second.active;
    first.loads += second.loads;
    Some(first)
}

fn patch(kernel: &MovieKernel, [left, top, right, bottom]: [u32; 4]) -> Option<Patch> {
    let footprint = kernel.patch?;
    let l = kernel.layout;
    if footprint.bytes(l) != kernel.size {
        return None;
    }
    let (x, y) = (left / 64, top / 16);
    // The original flags occupy the low byte. Two 12-bit group offsets
    // leave the output dimensions, strides and background untouched.
    if x >= 4096 || y >= 4096 || kernel.params[13..16] != [0; 3] {
        return None;
    }
    let w = right.next_multiple_of(64).min(l.w).checked_sub(x * 64)?;
    let h = bottom.next_multiple_of(16).min(l.h).checked_sub(y * 16)?;
    let pixels = u64::from(w) * u64::from(h);
    if pixels == 0 || pixels * 2 >= u64::from(l.w) * u64::from(l.h) {
        return None;
    }
    let mut params = kernel.params;
    params[13..16].copy_from_slice(&(x | (y << 12)).to_le_bytes()[..3]);
    // All interior edges are whole workgroups. At the right or bottom
    // edge the partial extent has exactly the full image's row padding.
    let extent = Layout { w, h, ..l }.movie();
    let writes = footprint.bytes(extent);
    let (active, loads) = footprint.traffic(extent);
    Some(Patch { extent, first_col: x * 64, first_row: y * 16, second_row: None, footprint, params, writes, active, loads })
}

#[cfg(test)]
mod tests {
    use effectcraft_keyframe::Keyframe;
    use effectcraft_project::BitDepth;
    use effectcraft_raster::yuv::{Codes420, Yuv420};
    use effectcraft_render::{Accelerator, Backend, LayerCache, RenderOpts, Renderer};
    use effectcraft_time::Tick;

    use crate::Gpu;
    use crate::tests::{Pattern, Scene, gpu, v3};

    // One lower-right workgroup in the 97×61 test comp. A full pack after
    // clearing both histories is independent of the patch and its staging bands.
    fn compare_corner<T: PartialEq>(g: &Gpu, active: u64, render: impl Fn(Tick) -> T) {
        g.ctx.clear_uploads();
        let t = Tick::from_seconds_f64(0.5);
        let first = render(Tick::ZERO);
        let before = g.ctx.packed_movie_traffic();
        let moved = render(t);
        let after = g.ctx.packed_movie_traffic();
        assert!(moved != first);
        let written = after.storage_writes - before.storage_writes;
        let mapped = after.map_bytes - before.map_bytes;
        let staged = after.staging_writes - before.staging_writes;
        assert_eq!(written - (after.padding - before.padding), active);
        assert!(written < mapped && staged < mapped);
        if !g.device().features().contains(wgpu::Features::MAPPABLE_PRIMARY_BUFFERS) {
            assert!(staged >= written);
        }
        assert!(render(t) == moved);
        assert_eq!(g.ctx.packed_movie_traffic().submissions, after.submissions);
        g.ctx.clear_uploads();
        assert!(render(t) == moved, "damaged output differs from a fresh full pack");
    }

    #[test]
    fn sparse_byte_and_master_outputs_keep_odd_chroma_coverage_and_absolute_dither() {
        use crate::tests::set;
        use effectcraft_keyframe::Value;
        use effectcraft_project::render_queue::AlphaMode;
        use effectcraft_render::{MasterFormat, MasterPlanes, MovieBytes, MoviePack};

        let Some(g) = gpu() else { return };
        let mut ctx = g.ctx.without_kernel("pointwise");
        ctx.damage = Some(Default::default());
        let tiled = Gpu::from_context(ctx);
        let mut s = Scene::new(BitDepth::Bpc32);
        let mut base = s.solid([0.37, 0.15, 0.7], 97, 61);
        set(&mut base, "transform/opacity", Value::Scalar(22.0));
        s.push(base);
        let mut card = s.solid([0.95, 0.32, 0.14], 5, 5);
        set(&mut card, "transform/opacity", Value::Scalar(73.0));
        card.props.prop_mut("transform/position").unwrap().keys =
            vec![Keyframe::new(Tick::ZERO, v3(72.5, 55.5)), Keyframe::new(Tick::from_seconds_f64(0.5), v3(96.5, 60.5))];
        s.push(card);
        let cache = LayerCache::new(8 << 20);
        let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, motion_blur: false, ..Default::default() });
        r.cache = Some(&cache);
        let pixels = 33 * 13;
        let over = MoviePack::Over([0.4, 0.3, 0.9]);
        for to in [
            MoviePack::Rgba(AlphaMode::Straight),
            MoviePack::Rgba(AlphaMode::Premultiplied),
            MoviePack::Matte,
            over,
            MoviePack::Vp9Alpha(AlphaMode::Straight),
            MoviePack::Vp9Alpha(AlphaMode::Premultiplied),
        ] {
            let active = if matches!(to, MoviePack::Vp9Alpha(_)) { 2 * (pixels + 17 * 7) } else { 4 * pixels };
            compare_corner(&tiled, active, |t| match tiled.render_movie8(&r, s.cid, t, to, true).unwrap() {
                MovieBytes::Rgba(bytes) => (bytes, None),
                MovieBytes::Vp9Alpha(colour, coverage) => (coverage, Some(colour)),
            });
        }
        for (format, to, active) in [
            (MasterFormat::Yuv422p10, over, 2 * (pixels + 2 * 17 * 13)),
            (MasterFormat::Yuv444p12, over, 6 * pixels),
            (MasterFormat::Yuv444p12, MoviePack::Rgba(AlphaMode::Straight), 8 * pixels),
            (MasterFormat::Yuv444p12, MoviePack::Rgba(AlphaMode::Premultiplied), 8 * pixels),
        ] {
            compare_corner(&tiled, active, |t| {
                let cw = if format == MasterFormat::Yuv422p10 { 49 } else { 97 };
                let mut y = vec![0; 97 * 61];
                let mut cb = vec![0; cw * 61];
                let mut cr = cb.clone();
                let mut alpha = matches!(to, MoviePack::Rgba(_)).then(|| y.clone());
                let dst = MasterPlanes { size: (97, 61), format, y: &mut y, cb: &mut cb, cr: &mut cr, alpha: alpha.as_deref_mut() };
                tiled.render_master(&r, s.cid, t, to, dst).unwrap();
                (y, cb, cr, alpha)
            });
        }

        // An odd crop moves the old landing across a workgroup boundary.
        // The first changed 422 cell must include its unchanged neighbour.
        let pack = |t, origin, (w, h): (u32, u32)| {
            let crop = effectcraft_render::MasterCrop { source: (97, 61), origin };
            let mut y = vec![0; (w * h) as usize];
            let mut cb = vec![0; (w.div_ceil(2) * h) as usize];
            let mut cr = cb.clone();
            let dst = MasterPlanes { size: (w, h), format: MasterFormat::Yuv422p10, y: &mut y, cb: &mut cb, cr: &mut cr, alpha: None };
            tiled.render_master_window(&r, s.cid, t, over, Some(crop), dst).unwrap();
            (y, cb, cr)
        };
        let t = Tick::from_seconds_f64(0.5);
        tiled.ctx.clear_uploads();
        let first = pack(Tick::ZERO, (9, 1), (87, 59));
        let before = tiled.ctx.packed_movie_traffic();
        let moved = pack(t, (9, 1), (87, 59));
        let after = tiled.ctx.packed_movie_traffic();
        assert_ne!(first, moved);
        assert!(after.storage_writes - before.storage_writes < after.map_bytes - before.map_bytes);
        tiled.ctx.clear_uploads();
        assert_eq!(moved, pack(t, (9, 1), (87, 59)));

        // Motion wholly outside the window can reuse the completed planes.
        // Moving the window over the same canvas must invalidate that hold.
        tiled.ctx.clear_uploads();
        let blank = pack(Tick::ZERO, (1, 1), (31, 25));
        let before = tiled.ctx.packed_movie_traffic();
        assert_eq!(blank, pack(t, (1, 1), (31, 25)));
        assert_eq!(tiled.ctx.packed_movie_traffic().submissions, before.submissions);
        assert_ne!(blank, pack(t, (66, 36), (31, 25)));
    }

    #[test]
    fn returning_to_a_completed_slot_skips_packing_but_still_maps_and_reads_it() {
        let Some(g) = gpu() else { return };
        let mut s = Scene::new(BitDepth::Bpc32);
        let mut card = s.solid([0.9, 0.25, 0.7], 5, 5);
        let other = Tick::from_seconds_f64(0.5);
        card.props.prop_mut("transform/position").unwrap().keys = vec![Keyframe::new(Tick::ZERO, v3(12.5, 55.5)), Keyframe::new(other, v3(96.5, 60.5))];
        s.push(card);
        let cache = LayerCache::new(8 << 20);
        let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, motion_blur: false, ..Default::default() });
        r.cache = Some(&cache);
        for codes in [Codes420::EightMean, Codes420::Ten] {
            let mut ctx = g.ctx.without_kernel("pointwise");
            ctx.damage = Some(Default::default());
            let tiled = Gpu::from_context(ctx);
            let to = Yuv420 { codes, dither: true };
            let submit = |t| tiled.comp_frame_yuv420(&r, s.cid, t, [0.1, 0.4, 0.6], to).unwrap();
            let a = submit(Tick::ZERO);
            let b = submit(other);
            let expected = a.finish().unwrap();
            // B still owns its mapping. Only A's original slot can return.
            let before = tiled.ctx.packed_movie_traffic();
            assert_eq!(submit(Tick::ZERO).finish().unwrap(), expected);
            let after = tiled.ctx.packed_movie_traffic();
            assert_eq!(after.submissions, before.submissions);
            assert_eq!(after.storage_writes, before.storage_writes);
            assert_eq!(after.staging_writes, before.staging_writes);
            assert!(after.map_bytes > before.map_bytes && after.held_pixels > before.held_pixels);
            assert_eq!(after.map_requests - before.map_requests, 1);
            assert_eq!(after.acquired_views - before.acquired_views, 1);
            let samples = 97 * 61 + 2 * 49 * 31;
            let bytes = if codes == Codes420::Ten { 2 * samples } else { samples };
            assert_eq!(after.host_reads - before.host_reads, bytes);
            assert_ne!(b.finish().unwrap(), expected);
        }
    }

    #[test]
    fn an_empty_stack_needs_neither_quantization_nor_a_second_pack() {
        let Some(g) = gpu() else { return };
        let mut ctx = g.ctx.without_kernel("pointwise");
        ctx.damage = Some(Default::default());
        let tiled = Gpu::from_context(ctx);
        let s = Scene::new(BitDepth::Bpc8);
        let cache = LayerCache::new(1 << 20);
        let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, motion_blur: false, ..Default::default() });
        r.cache = Some(&cache);
        let mut encoder = crate::context::Enc::new(&tiled.ctx);
        let canvas = crate::walk::render(&mut encoder, &r, s.cid, Tick::ZERO).unwrap();
        assert_eq!(encoder.pending_dispatches(), 0);
        assert!(encoder.download(&canvas).unwrap().data.iter().all(|px| *px == [0.0; 4]));
        let render = |bg| tiled.comp_frame_main10(&r, s.cid, Tick::ZERO, bg).unwrap().finish().unwrap();
        let bg = [0.1, 0.4, 0.6];
        let first = render(bg);
        let before = tiled.ctx.packed_movie_traffic();
        assert_eq!(render(bg), first);
        let after = tiled.ctx.packed_movie_traffic();
        assert!(after.held_pixels > before.held_pixels);
        assert_eq!(after.submissions, before.submissions);
        assert_ne!(render([0.7, 0.5, 0.9]), first);
    }

    #[test]
    fn distant_landings_repack_both_ends_without_writing_the_gap() {
        let Some(g) = gpu() else { return };
        let full = Gpu::from_context(g.ctx.without_kernel("warp_tiles"));
        let mut s = Scene::new(BitDepth::Bpc16);
        s.comp = effectcraft_project::Comp::new(513, 257, effectcraft_time::FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
        *s.p.comp_mut(s.cid).unwrap() = s.comp.clone();
        let base = s.solid([0.13, 0.72, 0.4], 513, 257);
        s.push(base);
        let mut card = s.solid([0.95, 0.21, 0.49], 5, 5);
        let t = Tick::from_seconds_f64(0.5);
        card.props.prop_mut("transform/position").unwrap().keys = vec![Keyframe::new(Tick::ZERO, v3(8.5, 8.5)), Keyframe::new(t, v3(512.5, 256.5))];
        s.push(card);
        let cache = LayerCache::new(8 << 20);
        let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, motion_blur: false, ..Default::default() });
        r.cache = Some(&cache);
        r.gpu_export = true;
        for codes in [Codes420::EightMean, Codes420::Ten] {
            let mut ctx = g.ctx.without_kernel("pointwise");
            ctx.damage = Some(Default::default());
            ctx.damage_export_only = true;
            let tiled = Gpu::from_context(ctx);
            let to = Yuv420 { codes, dither: true };
            let render = |gpu: &Gpu, time| gpu.comp_frame_yuv420(&r, s.cid, time, [0.1, 0.4, 0.6], to).unwrap().finish().unwrap();
            let start = render(&full, Tick::ZERO);
            let end = render(&full, t);
            assert_ne!(start, end);
            assert_eq!(render(&tiled, Tick::ZERO), start);
            for (time, expected) in [(t, &end), (Tick::ZERO, &start)] {
                // The return trip has the packed slot but no canvas ancestry.
                if time == Tick::ZERO {
                    *tiled.ctx.damage.as_ref().unwrap().lock().unwrap() = None;
                }
                let before = tiled.ctx.packed_movie_traffic();
                assert_eq!(&render(&tiled, time), expected);
                let after = tiled.ctx.packed_movie_traffic();
                let writes = after.storage_writes - before.storage_writes;
                let mapped = after.map_bytes - before.map_bytes;
                let staged = after.staging_writes - before.staging_writes;
                assert!(writes > 0 && writes < mapped / 4);
                assert!(staged < mapped);
                if !tiled.device().features().contains(wgpu::Features::MAPPABLE_PRIMARY_BUFFERS) {
                    assert!(staged >= writes);
                }
                assert_eq!(&render(&tiled, time), expected);
                assert_eq!(tiled.ctx.packed_movie_traffic().submissions, after.submissions);
            }
        }
    }

    #[test]
    fn rotated_slot_includes_intervening_damage_at_odd_and_dithered_edges() {
        let Some(g) = gpu() else { return };
        let full = Gpu::from_context(g.ctx.without_kernel("warp_tiles"));
        let mut s = Scene::new(BitDepth::Bpc32);
        let base = s.solid([0.19, 0.51, 0.72], 97, 61);
        s.push(base);
        let mut card = s.solid([0.95, 0.21, 0.49], 5, 5);
        let times = [0.0, 0.25, 0.5].map(Tick::from_seconds_f64);
        card.props.prop_mut("transform/position").unwrap().keys = vec![
            Keyframe::new(times[0], v3(10.5, 55.5)),
            Keyframe::new(times[1], v3(72.5, 55.5)),
            Keyframe::new(times[2], v3(96.5, 60.5)),
        ];
        s.push(card);
        let cache = LayerCache::new(8 << 20);
        let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, motion_blur: false, ..Default::default() });
        r.cache = Some(&cache);
        let bg = [0.1, 0.5, 0.3];
        for codes in [Codes420::EightMean, Codes420::Ten] {
            let mut ctx = g.ctx.without_kernel("pointwise");
            ctx.damage = Some(Default::default());
            let tiled = Gpu::from_context(ctx);
            let to = Yuv420 { codes, dither: true };
            let submit = |t| tiled.comp_frame_yuv420(&r, s.cid, t, bg, to).unwrap();
            let want = times.map(|t| full.comp_frame_yuv420(&r, s.cid, t, bg, to).unwrap().finish().unwrap());
            assert_ne!(want[0], want[1]);
            let a = submit(times[0]);
            let b = submit(times[1]);
            assert_eq!(a.finish().unwrap(), want[0]);
            // Only A is free. Repacking B→C alone leaves A's card at the left.
            let before = tiled.ctx.packed_movie_traffic();
            let c = submit(times[2]);
            assert_eq!(c.finish().unwrap(), want[2]);
            let after = tiled.ctx.packed_movie_traffic();
            let writes = after.storage_writes - before.storage_writes;
            let mapped = after.map_bytes - before.map_bytes;
            assert!(writes > 0 && writes < mapped);
            let staged = after.staging_writes - before.staging_writes;
            assert!(staged < mapped);
            if !tiled.device().features().contains(wgpu::Features::MAPPABLE_PRIMARY_BUFFERS) {
                assert!(staged >= writes, "staged device missed the changed rows");
            }
            // C→B has a nonzero origin in both axes. B's original mapping
            // must stay immutable throughout both partial dispatches.
            assert_eq!(submit(times[1]).finish().unwrap(), want[1]);
            let cropped = tiled.ctx.packed_movie_traffic();
            assert!(cropped.texture_reads - after.texture_reads < after.texture_reads - before.texture_reads);
            assert_eq!(submit(times[1]).finish().unwrap(), want[1]);
            assert!(tiled.ctx.packed_movie_traffic().held_pixels > cropped.held_pixels);

            // Lose all compositor history while the returned slot still contains B.
            // The old and new card bounds both fit the final 64×16 group, clipped
            // to 33×13 luma pixels and 17×7 chroma cells at the odd corner.
            *tiled.ctx.damage.as_ref().unwrap().lock().unwrap() = None;
            let lost = tiled.ctx.packed_movie_traffic();
            assert_eq!(submit(times[2]).finish().unwrap(), want[2]);
            let recovered = tiled.ctx.packed_movie_traffic();
            let written = recovered.storage_writes - lost.storage_writes;
            let padding = recovered.padding - lost.padding;
            let sample_bytes = if codes == Codes420::Ten { 2 } else { 1 };
            assert_eq!(written - padding, sample_bytes * (33 * 13 + 2 * 17 * 7));
            assert_eq!(recovered.map_bytes - lost.map_bytes, mapped);
            assert_eq!(b.finish().unwrap(), want[1]);
        }
    }
}
