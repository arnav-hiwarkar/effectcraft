//! The renderer sees only real source pixels. Transparent padding is in
//! output coordinates and must never participate in field selection.

use craft_video::prores::ChromaFormat;
use effectcraft_project::render_queue::{Channels, OutputFormat, Resize, ResizeQuality};
use effectcraft_raster::yuv::{Codes420, Frame420, Planes};
use std::sync::Arc;

use super::{BitDepth, Comp, Cx, Image, Input, Pixels, PxRect, Stage};
use crate::deep::{Crop, Filtered, Source};

type Edges = (i32, i32, i32, i32);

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
        // Charge the padded result too. Larger draws retain the existing
        // whole-canvas optimizations that a renderer clip disables.
        if u64::from(width) * u64::from(height) > u64::from(w) * u64::from(h) / 4 {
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
        crate::deep::sink::main10_region(img, bg, resize, self.margins(img), visible, coded)
    }

    // The renderer already removed all positive edges. Reconstruct only
    // the transparent margins for the filter, in compact image space.
    fn margins(self, img: &Image) -> Edges {
        let (left, top) = self.origin();
        let right = img.width as i32 - left - self.size.0 as i32;
        let bottom = img.height as i32 - top - self.size.1 as i32;
        (top, left, bottom, right)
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
    fn deep_geometry(&self, comp: &Comp, img: &Image, window: Option<Window>) -> (Edges, (u32, u32)) {
        if let Some(window) = window {
            (window.margins(img), self.visible_size(comp))
        } else {
            let scale = self.output_scale();
            (self.output.crop.edges(img.width, img.height, scale), self.output.frame_size(img.width, img.height, scale))
        }
    }

    fn staged_crop(&self, img: Image, window: Option<Window>, visible: (u32, u32)) -> Image {
        match window {
            Some(window) => self.resize_cropped(window.finish(img), visible.0, visible.1),
            None => self.crop_resize(img),
        }
    }

    /// Count successful plane writes, never requests, holds or a failed plan.
    pub(super) fn note_deep_crop(&self) {
        if self.output.crop.enabled {
            self.deep_crop_pictures.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    pub(super) fn use_matte_crop(&self, channels: Channels) -> bool {
        self.deep_crop_sink
            && channels == Channels::Alpha
            && self.frame_times.is_none()
            && !self.deferred()
            && self.choice().is_some_and(|c| c.renderer == crate::JobRenderer::Cpu)
    }

    /// Keep matte admission separate from the RGB packer. A declined
    /// filter must still use coverage from the very same woven render.
    pub(super) fn cropped_mattes(&self, comp: &Comp, ks: Vec<u64>, coded: (u32, u32), share_with_gop: bool) -> Vec<Pixels> {
        let draw = |k, on| {
            let (img, window) = effectcraft_render::passes::block_on(self.render_window(comp, k, on));
            let (edges, visible) = self.deep_geometry(comp, &img, window);
            if let Some(p) = crate::deep::sink::matte(&img, self.output.resize, edges, visible, coded) {
                self.note_deep_crop();
                return if share_with_gop { Pixels::Hevc10(Arc::new(p)) } else { Pixels::Yuv420(Codes420::Ten.into(), Frame420::Bits10(p)) };
            }
            let img = self.staged_crop(img, window, visible);
            Input::Main10 { share_with_gop }.pack(self, comp, &img, Channels::Alpha, coded.0, coded.1)
        };
        self.timed(Stage::Render, || {
            self.draw_nested(comp, &ks);
            self.render_frames(ks, draw, |_, pixels| pixels)
        })
    }

    pub(super) fn use_master_crop(&self) -> bool {
        (self.cpu_sink || self.deep_crop_sink)
            && self.output.format == OutputFormat::ProRes
            && self.output.crop.enabled
            && (!self.output.resize.enabled || self.output.resize.quality == ResizeQuality::High)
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
            let (edges, visible) = self.deep_geometry(comp, &img, window);
            let (top, left, _, _) = edges;
            let (mode, bg) = (self.output.alpha_mode, comp.background);
            let frame = if visible != super::crop_extent(&img, edges) {
                let Some(plan) = super::cropped_bicubic(&img, edges, visible) else {
                    let staged = self.staged_crop(img, window, visible);
                    return Input::ProRes(chroma).pack(self, comp, &staged, channels, w, h);
                };
                let filtered = Filtered { plan, visible };
                Source { img: &filtered, channels, mode, bg }.prores(w, h, chroma)
            } else if (left, top) == (0, 0) && visible == (img.width, img.height) {
                return Input::ProRes(chroma).pack(self, comp, &img, channels, w, h);
            } else {
                let crop = Crop { img: &img, origin: (left, top), visible };
                Source { img: &crop, channels, mode, bg }.prores(w, h, chroma)
            };
            if frame.is_ok() {
                self.note_deep_crop();
            }
            Pixels::ProRes(frame)
        };
        self.timed(Stage::Render, || {
            self.draw_nested(comp, &ks);
            self.render_frames(ks, draw, |_, pixels| pixels)
        })
    }
}
