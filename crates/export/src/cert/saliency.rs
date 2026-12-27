//! Frame-local proposals for protecting generated artwork. This is advisory,
//! never evidence of pixel equality or permission to change the bitstream.

use effectcraft_project::{Comp, ItemKind, Layer, LayerSource, Value, render_queue::FrameSample};
use effectcraft_raster::yuv::{Frame420, Planes};
use effectcraft_render::{EvalCtx, color::PxRect, content_bounds};
use effectcraft_time::Tick;

use crate::Job;
use crate::jnd::{BLOCK, FrameKey};
use crate::plan::ExportPlan;

/// Fixed local bounds only. Placement, visibility and pixel evidence are
/// re-evaluated independently for each submission, including out-of-order GOPs.
pub struct Plan<'a> {
    job: &'a Job<'a>,
    comp: &'a Comp,
    output: ExportPlan<'a>,
    bounds: Vec<[f64; 4]>,
}

/// Signed QP steps in raster order on the JND grid. Text takes precedence
/// over artwork. A zero makes no request, including for unsupported detail.
#[derive(Debug)]
pub struct Map {
    key: FrameKey,
    deltas: Vec<i8>,
}

impl Map {
    /// Decline stale display indices and matching-length grids of another size.
    pub fn deltas(&self, key: FrameKey) -> Option<&[i8]> {
        (key == self.key).then_some(&self.deltas)
    }
}

impl<'a> Plan<'a> {
    /// Only plain native artwork with fixed local content. No footage reads,
    /// fallback fonts, shutter samples, effects, crop, proxy or resampling.
    pub fn new(job: &'a Job<'a>) -> Option<Self> {
        let comp = job.project.comp(job.comp)?;
        let size = (comp.width, comp.height);
        if !super::detached(job) || !super::eligible(job, comp) || job.expr.is_some() || !job.output.format.is_movie() {
            return None;
        }
        let output = ExportPlan::compile(job).ok()?;
        if output.requested_size() != size || output.coded_size() != size {
            return None;
        }
        FrameKey { index: 0, width: size.0, height: size.1 }.grid().ok()?;
        let ctx = EvalCtx::new(job.project, job.comp, comp, Tick::ZERO);
        let mut bounds = Vec::with_capacity(comp.layers.len());
        for (i, layer) in comp.layers.iter().enumerate() {
            if super::cancelled(job.options.stop)
                || comp.layers.iter().take(i).any(|other| other.id == layer.id)
                || !super::independent(layer)
                || !super::transform_properties(layer, true, true)
                || !layer.effects()?.children.is_empty()
            {
                return None;
            }
            match layer.source {
                LayerSource::Text if super::fixed_title(job, comp, layer) => {
                    let Value::Text(doc) = &layer.props.prop("text/sourceText")?.value else { return None };
                    if doc.text.len() > 1024 {
                        return None;
                    }
                }
                LayerSource::Shape if super::fixed_shape(layer.props.sub("contents")?, 8, &mut 256) => {}
                LayerSource::Solid { item } => {
                    let source = job.project.item(item)?;
                    let ItemKind::Solid(solid) = &source.kind else { return None };
                    if source.proxy.is_some() || solid.pixel_aspect != 1.0 {
                        return None;
                    }
                }
                _ => return None,
            }
            Tick::ZERO.0.checked_sub(layer.start_time.0)?;
            let rect @ [l, t, r, b] = content_bounds(&ctx, layer)?;
            if !rect.iter().all(|n| n.is_finite()) || l >= r || t >= b {
                return None;
            }
            bounds.push(rect);
        }
        Some(Self { job, comp, output, bounds })
    }

    /// Supply the actual packed picture for this display sample. The caller
    /// owns picture identity. No map or image is retained across calls.
    pub fn propose(&self, key: FrameKey, picture: &Frame420) -> Option<Map> {
        match picture {
            Frame420::Bits8(p) => self.raster(key, p, 8),
            Frame420::Bits10(p) => self.deep(key, p),
        }
    }

    pub(crate) fn deep(&self, key: FrameKey, planes: &Planes<u16>) -> Option<Map> {
        if self.output.storage_bits() != 10 || !self.fits(key, planes) || planes.y.iter().chain(&planes.u).chain(&planes.v).any(|&v| v > 1023) {
            return None;
        }
        self.raster(key, planes, 10)
    }

    fn fits<T>(&self, key: FrameKey, planes: &Planes<T>) -> bool {
        (key.width, key.height) == self.output.coded_size() && planes.fits(key.width, key.height)
    }

    fn raster<T: Copy + Into<u16>>(&self, key: FrameKey, planes: &Planes<T>, bits: u32) -> Option<Map> {
        if self.output.storage_bits() != bits || !self.fits(key, planes) {
            return None;
        }
        let FrameSample::Progressive(time) = self.output.sample(key.index)? else { return None };
        if time < Tick::ZERO || time >= self.comp.duration {
            return None;
        }
        let ctx = EvalCtx::new(self.job.project, self.job.comp, self.comp, time);
        let (cols, rows) = key.grid().ok()?;
        let mut deltas = Vec::new();
        deltas.try_reserve_exact((cols * rows) as usize).ok()?;
        deltas.resize((cols * rows) as usize, 0);
        for (layer, &bounds) in self.comp.layers.iter().zip(&self.bounds) {
            if super::cancelled(self.job.options.stop) {
                return None;
            }
            if !layer.is_active_at(time) {
                continue;
            }
            time.0.checked_sub(layer.start_time.0)?;
            let opacity = ctx.opacity(layer);
            if !(0.0..=1.0).contains(&opacity) {
                return None;
            }
            if opacity > 0.0 {
                let rect = placed(&ctx, layer, bounds)?;
                let delta = if matches!(layer.source, LayerSource::Text) { -2 } else { -1 };
                mark(&mut deltas, key, rect, delta);
            }
        }
        // A box can include whitespace, a flat fill or an occluded title.
        // Require visible contrast, including isoluminant chroma and edges
        // exactly on a block boundary. No claim about which layer made it.
        for (i, delta) in deltas.iter_mut().enumerate() {
            if *delta != 0 {
                let x = i as u32 % cols * BLOCK;
                let y = i as u32 / cols * BLOCK;
                if !contrast(planes, key, x, y, 12 << (bits - 8)) {
                    *delta = 0;
                }
            }
        }
        Some(Map { key, deltas })
    }
}

fn placed(ctx: &EvalCtx<'_>, layer: &Layer, [l, t, r, b]: [f64; 4]) -> Option<PxRect> {
    let (matrix, _) = ctx.layer_to_comp(layer);
    matrix.inverse()?;
    let [[a, b0, tx], [c, d, ty], _] = matrix.0;
    let (mut left, mut top, mut right, mut bottom) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for (x, y) in [(l, t), (r, t), (l, b), (r, b)] {
        let (u, v) = (a * x + b0 * y + tx, c * x + d * y + ty);
        if !u.is_finite() || !v.is_finite() {
            return None;
        }
        left = left.min(u);
        top = top.min(v);
        right = right.max(u);
        bottom = bottom.max(v);
    }
    PxRect::covering(left, top, right, bottom, 1.0)
}

fn mark(deltas: &mut [i8], key: FrameKey, rect: PxRect, delta: i8) {
    let cols = key.width.div_ceil(BLOCK);
    let end = rect.x1.min(key.width).div_ceil(BLOCK);
    for row in rect.y0 / BLOCK..rect.y1.min(key.height).div_ceil(BLOCK) {
        for col in rect.x0 / BLOCK..end {
            let v = &mut deltas[(row * cols + col) as usize];
            *v = (*v).min(delta);
        }
    }
}

fn contrast<T: Copy + Into<u16>>(planes: &Planes<T>, key: FrameKey, x: u32, y: u32, threshold: u16) -> bool {
    let visible = |plane: &[T], scale: u32| {
        let stride = key.width.div_ceil(scale);
        let x0 = (x / scale).saturating_sub(1);
        let x1 = ((x + BLOCK) / scale + 1).min(stride);
        let y0 = (y / scale).saturating_sub(1);
        let y1 = ((y + BLOCK) / scale + 1).min(key.height.div_ceil(scale));
        let (mut lo, mut hi) = (u16::MAX, 0);
        for row in y0..y1 {
            for &sample in &plane[(row * stride + x0) as usize..(row * stride + x1) as usize] {
                let value = sample.into();
                lo = lo.min(value);
                hi = hi.max(value);
                if hi - lo >= threshold {
                    return true;
                }
            }
        }
        false
    };
    visible(&planes.y, 1) || visible(&planes.u, 2) || visible(&planes.v, 2)
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_color::Label;
    use effectcraft_project::render_queue::{Channels, CodecProfile, OutputFormat, OutputModule, RenderSettings};
    use effectcraft_project::{ItemId, Keyframe, Project, Solid, build};
    use effectcraft_raster::yuv::Yuv420;
    use effectcraft_time::FrameRate;

    fn job<'a>(project: &'a Project, comp: ItemId, settings: &'a RenderSettings, output: &'a OutputModule) -> Job<'a> {
        Job {
            project,
            comp,
            settings,
            output,
            path: "map.mp4",
            expr: None,
            footage: &effectcraft_render::NoFootage,
            accel: None,
            nested_switches: true,
            sink: None,
            options: Default::default(),
        }
    }

    #[test]
    fn rendered_title_tracks_layer_time_and_ignores_empty_pixels() {
        let rate = FrameRate::FPS_25;
        let mut project = Project::default();
        let mut comp = Comp::new(320, 96, rate, rate.tick_of(10));
        let mut title = build::layer(&mut project, &comp, "Title", LayerSource::Text, (320, 96), None);
        let Value::Text(doc) = &mut title.props.prop_mut("text/sourceText").unwrap().value else { panic!() };
        doc.text = "HI".into();
        doc.size = 32.0;
        title.start_time = rate.tick_of(2);
        title.in_point = title.start_time;
        title.props.prop_mut("transform/position").unwrap().keys =
            [(0, 32.0), (2, 224.0)].into_iter().map(|(i, x)| Keyframe::new(rate.tick_of(i), Value::Vec3([x, 64.0, 0.0]))).collect();
        comp.layers.push(title);
        let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let settings = RenderSettings::default();
        let output = OutputModule::for_format(OutputFormat::Hevc);
        let stop = std::sync::atomic::AtomicBool::new(false);
        let mut source = job(&project, id, &settings, &output);
        source.options.stop = Some(&stop);
        let plan = Plan::new(&source).unwrap();
        let key = |index| FrameKey { index, width: 320, height: 96 };
        let render = |index| {
            let image = effectcraft_render::render_frame(&project, id, rate.tick_of(index), 1.0);
            Yuv420::default().convert(&image.to_rgba8_over([0.25; 3]), 320, 96)
        };
        let left = render(2);
        let right = render(4);
        for (i, pic, side) in [(4, &right, true), (2, &left, false)] {
            let map = plan.propose(key(i), pic).unwrap();
            let d = map.deltas(key(i)).unwrap();
            assert!(d.iter().any(|&v| v < -1));
            assert!(d.iter().enumerate().all(|(k, &v)| v == 0 || (k % 20 >= 10) == side));
            assert!(map.deltas(key(i + 1)).is_none());
            assert!(map.deltas(FrameKey { width: 318, ..key(i) }).is_none());
        }
        for (i, pic) in [(1, &left), (4, &left)] {
            assert!(plan.propose(key(i), pic).unwrap().deltas(key(i)).unwrap().iter().all(|&v| v == 0));
        }
        // Reuse one picture across seeks. Only samples with the title on
        // the right should protect its pixels, even after a rewind.
        for i in [8, 4, 2, 1, 6, 4, 1] {
            let map = plan.propose(key(i), &right).unwrap();
            let d = map.deltas(key(i)).unwrap();
            if i >= 4 {
                assert!(d.iter().any(|&v| v < -1));
            } else {
                assert!(d.iter().all(|&v| v == 0));
            }
        }
        assert!(plan.propose(key(10), &left).is_none());
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(plan.propose(key(1), &right).is_none());
    }

    #[test]
    fn clipped_4k_bounds_preserve_text_across_overlaps_in_either_order() {
        let key = FrameKey { index: 0, width: 3841, height: 2161 };
        let (cols, rows) = key.grid().unwrap();
        let text = PxRect { x0: 3839, y0: 2159, x1: 3850, y1: 2170 };
        let card = PxRect { x0: 3808, y0: 2144, x1: 3841, y1: 2161 };
        let mut d = vec![0; (cols * rows) as usize];
        mark(&mut d, key, text, -2);
        mark(&mut d, key, card, -1);
        let mut reverse = vec![0; d.len()];
        mark(&mut reverse, key, card, -1);
        mark(&mut reverse, key, text, -2);
        assert_eq!(d, reverse);
        let last = d.len() - 1;
        assert!(d[last] < d[last - 2] && d[last - 2] < 0 && d[last - 3] == 0);
        assert!(d[last - cols as usize - 1] == d[last]);
        assert!(d[..(cols * (rows - 2)) as usize].iter().all(|&q| q == 0));
    }

    #[test]
    fn deep_chroma_on_a_block_seam_and_refusals() {
        let mut project = Project::default();
        let rate = FrameRate::FPS_25;
        let mut comp = Comp::new(66, 34, rate, rate.tick_of(4));
        let item = project.add_item("Solid", Label::Red, None, ItemKind::Solid(Solid { width: 12, height: 12, pixel_aspect: 1.0, color: [1.0, 0.0, 0.0] }));
        let layer = build::layer(&mut project, &comp, "Card", LayerSource::Solid { item }, (12, 12), None);
        comp.layers.push(layer);
        let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let settings = RenderSettings::default();
        let mut output = OutputModule::for_format(OutputFormat::Hevc);
        output.codec.profile = CodecProfile::Main10;
        let source = job(&project, id, &settings, &output);
        let plan = Plan::new(&source).unwrap();
        let key = FrameKey { index: 0, width: 66, height: 34 };
        let mut p = Planes { y: vec![64u16; 66 * 34], u: vec![512; 33 * 17], v: vec![512; 33 * 17] };
        assert!(plan.deep(key, &p).unwrap().deltas(key).unwrap().iter().all(|&v| v == 0));
        p.v[8 * 33 + 16] += 128;
        let map = plan.propose(key, &Frame420::Bits10(p.clone())).unwrap();
        let d = map.deltas(key).unwrap();
        assert!(d[1] < 0 && d[2] < 0 && d[6] < 0 && d[7] < 0);
        assert!(d.iter().enumerate().all(|(i, &v)| v == 0 || matches!(i, 1 | 2 | 6 | 7)));
        let next = FrameKey { index: 1, ..key };
        assert_eq!(plan.deep(next, &p).unwrap().deltas(next), Some(d));
        p.v.fill(512);
        assert!(plan.deep(next, &p).unwrap().deltas(next).unwrap().iter().all(|&v| v == 0));
        p.u[0] = 1024;
        assert!(plan.propose(key, &Frame420::Bits10(p.clone())).is_none());
        p.u[0] = 512;
        p.v.pop();
        assert!(plan.propose(key, &Frame420::Bits10(p)).is_none());
        output.channels = Channels::Alpha;
        assert!(Plan::new(&job(&project, id, &settings, &output)).is_none());
        output.channels = Channels::Rgb;
        output.crop.enabled = true;
        assert!(Plan::new(&job(&project, id, &settings, &output)).is_none());
        output.crop.enabled = false;
        project.comp_mut(id).unwrap().layers[0].switches.motion_blur = true;
        assert!(Plan::new(&job(&project, id, &settings, &output)).is_none());
    }
}
