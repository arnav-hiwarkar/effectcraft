//! Resolve compact nested pictures from actual deferred draw bounds.
//! Each Echo request gets its own plan at the resolved source time.

use super::{Buf, Canvas, FrameBlend, ItemId, Region, Renderer, Tick, blend_frames, color::PxRect, frame_size};

impl Renderer<'_> {
    /// Called on the nested renderer, after proxy, time and instance resolution.
    /// Frame Mix is pointwise. Its inputs must share the union of their actual
    /// extents, including any layer which is active at just one endpoint.
    pub(super) fn sparse_nested(&self, item: ItemId, first: Tick, mix: Option<(Tick, f32)>) -> Option<Buf> {
        if self.depth == 0 || self.depth > 16 || self.clip.is_some() || self.profile.is_some() || self.active_accel().is_some() || self.pipe.linear_blend {
            return None;
        }
        let comp = self.project.comp(item)?;
        let scale = self.opts.scale;
        let size = frame_size(comp.width, comp.height, scale);
        // As in comp_frame_cpu, with no ROI or output conversion at depth.
        // From here on even a declined crop must consume these canvases:
        // replaying a draw could re-evaluate expressions or re-read media.
        let draw = |time| self.draw_on(item, comp, time, Canvas::compact(size.0, size.1));
        let a = draw(first);
        let b = mix.map(|(second, w)| (draw(second), w));
        let bounds = match &b {
            Some((b, _)) => a.compact_bounds().and_then(|a| b.compact_bounds().map(|b| crate::layers::join_rect(a, b))),
            None => a.compact_bounds(),
        };
        let window = bounds.and_then(|r| Buf::trim_window(size, [r.x0, r.y0, r.x1, r.y1]));
        let finish = |canvas: Canvas| {
            let mut img = match window {
                Some([x0, y0, x1, y1]) => canvas.finish_part(PxRect { x0, y0, x1, y1 }),
                None => canvas.finish(),
            };
            self.pipe.quantize_region(&mut img, Region::Empty, None);
            img
        };
        let a = finish(a);
        let img = match b {
            Some((b, w)) => blend_frames(FrameBlend::FrameMix, &a, &finish(b), w),
            None => a,
        };
        Some(match window {
            Some([x, y, ..]) => Buf::from_trim_window(img, (x, y), size, scale),
            None => Buf { img, offset: [0.0; 2], scale },
        })
    }
}
