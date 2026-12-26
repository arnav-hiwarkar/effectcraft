//! The renderer sees only real source pixels. Transparent padding is in
//! output coordinates and must never participate in field selection.

use craft_video::prores::ChromaFormat;
use effectcraft_project::render_queue::{Channels, OutputFormat, Resize};
use effectcraft_raster::yuv::Planes;

use super::{BitDepth, Comp, Cx, Image, Input, Pixels, PxRect, Stage};
use crate::deep::{Crop, Source};

#[derive(Clone, Copy)]
pub(super) struct Window {
    pub(super) source: PxRect,
    offset: (u32, u32),
    size: (u32, u32),
}

impl Window {
    pub(super) fn new((w, h): (u32, u32), (top, left, bottom, right): (i32, i32, i32, i32), depth: BitDepth) -> Option<Self> {
        // Retain the packed 8-bit path's existing admission. Only float
        // renders at deep project depths opt into the extra placement.
        if depth == BitDepth::Bpc8 && [top, left, bottom, right].iter().any(|&edge| edge < 0) {
            return None;
        }
        let window = Self::readback((w, h), (top, left, bottom, right))?;
        let (width, height) = window.size;
        // Charge the padded result too. Larger draws retain the existing
        // whole-canvas optimizations that a renderer clip disables.
        if u64::from(width) * u64::from(height) > u64::from(w) * u64::from(h) / 4 {
            return None;
        }
        Some(window)
    }

    /// A final transfer window leaves the compositor unclipped, so even large
    /// crops can reduce the transfer without disabling whole-frame rendering.
    pub(super) fn readback((w, h): (u32, u32), (top, left, bottom, right): (i32, i32, i32, i32)) -> Option<Self> {
        let axis = |side: u32, near: i32, far: i32| {
            let start = near.max(0) as u32;
            let end = side.checked_sub(far.max(0) as u32)?;
            if start >= end {
                // A collapsed crop has special one-pixel semantics. Also
                // decline a window entirely outside the composition.
                return None;
            }
            let offset = near.min(0).unsigned_abs();
            let size = (end - start).checked_add(offset)?.checked_add(far.min(0).unsigned_abs())?;
            Some((start, end, offset, size))
        };
        let (x0, x1, x, width) = axis(w, left, right)?;
        let (y0, y1, y, height) = axis(h, top, bottom)?;
        // Avoid materializing an enlarged padded image that the full-frame
        // bicubic sampler may be able to skip entirely.
        if width > i32::MAX as u32 || height > i32::MAX as u32 || u64::from(width) * u64::from(height) >= u64::from(w) * u64::from(h) {
            return None;
        }
        Some(Self { source: PxRect { x0, y0, x1, y1 }, offset: (x, y), size: (width, height) })
    }

    pub(super) fn matches(self, img: &Image) -> bool {
        img.width == self.source.x1 - self.source.x0 && img.height == self.source.y1 - self.source.y0
    }

    fn origin(self) -> (i32, i32) {
        let (x, y) = self.offset;
        (-(x as i32), -(y as i32))
    }

    /// Place the source directly in the visible grid. Chroma phase is
    /// anchored to the output, including an odd left or top pad.
    pub(super) fn main10(self, img: &Image, bg: [f32; 3], resize: Resize, visible: (u32, u32), coded: (u32, u32)) -> Option<Planes<u16>> {
        if visible == self.size {
            return crate::deep::sink::unscaled(img, bg, self.origin(), self.size, coded);
        }
        // The renderer already removed all positive edges. Reconstruct only
        // the transparent margins for the filter, in compact image space.
        let (left, top) = self.origin();
        let right = img.width as i32 - left - self.size.0 as i32;
        let bottom = img.height as i32 - top - self.size.1 as i32;
        crate::deep::sink::main10_region(img, bg, resize, (top, left, bottom, right), visible, coded)
    }

    pub(super) fn finish(self, img: Image) -> Image {
        if self.size == (img.width, img.height) {
            return img;
        }
        // Preserve all four premultiplied components, including HDR colour
        // above alpha. Background flattening belongs to the channel writer.
        let (x, y) = self.offset;
        let (width, height) = self.size;
        let mut out = Image::new(width, height);
        let rows = out.data.chunks_exact_mut(width as usize).skip(y as usize);
        for (dst, src) in rows.zip(img.data.chunks_exact(img.width as usize)) {
            dst[x as usize..][..src.len()].copy_from_slice(src);
        }
        out
    }
}

impl Cx<'_> {
    pub(super) fn use_master_crop(&self) -> bool {
        self.cpu_sink
            && self.output.format == OutputFormat::ProRes
            && self.output.crop.enabled
            && !self.output.resize.enabled
            && self.project.settings.bit_depth != BitDepth::Bpc8
            && self.frame_times.is_none()
            && !self.deferred()
            && self.choice().is_some_and(|c| c.renderer == crate::JobRenderer::Cpu)
    }

    /// Keep the original source and alpha precision until the existing
    /// 4:2:2 or 4:4:4:4 conversion. Only packed planes leave the render slot.
    pub(super) fn cropped_masters(&self, comp: &Comp, ks: Vec<u64>, (channels, w, h): (Channels, u32, u32), chroma: ChromaFormat) -> Vec<Pixels> {
        let draw = |k, on| {
            let (img, window) = effectcraft_render::passes::block_on(self.render_window(comp, k, on));
            let (origin, visible) = match window {
                Some(window) => (window.origin(), window.size),
                None => {
                    // A full draw can include adjustments, effects and footage.
                    // Crop only after the renderer has resolved those inputs.
                    let scale = self.output_scale();
                    let (top, left, _, _) = self.output.crop.edges(img.width, img.height, scale);
                    ((left, top), self.output.frame_size(img.width, img.height, scale))
                }
            };
            if origin == (0, 0) && visible == (img.width, img.height) {
                return Input::ProRes(chroma).pack(self, comp, &img, channels, w, h);
            }
            let crop = Crop { img: &img, origin, visible };
            let source = Source { img: &crop, channels, mode: self.output.alpha_mode, bg: comp.background };
            Pixels::ProRes(source.prores(w, h, chroma))
        };
        self.timed(Stage::Render, || {
            self.draw_nested(comp, &ks);
            self.render_frames(ks, draw, |_, pixels| pixels)
        })
    }
}
