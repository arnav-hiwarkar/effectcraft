//! Spatial holds for sparse CPU GOP requests. Unlike the serial movie loop,
//! passes can interleave distant times. Always repaint the old footprint too.

use std::sync::Arc;

use effectcraft_project::render_queue::FrameSample;
use effectcraft_project::{Comp, LayerId};
use effectcraft_raster::Pack;
use effectcraft_raster::yuv::{Codes420, Yuv420};
use effectcraft_time::Tick;

use super::{Cx, GopHold};
use crate::encode::{Pixels, patch_420};

impl Cx<'_> {
    pub(super) fn card_frames(&self, comp: &Comp, ks: &[u64], to: Yuv420, movers: &[LayerId]) -> Option<Vec<Pixels>> {
        let first = *ks.first()?;
        let (w, h) = (comp.width, comp.height);
        let pixels = (w as usize).checked_mul(h as usize)?;
        let sample_bytes = match to.codes {
            Codes420::Eight | Codes420::EightMean => 1,
            Codes420::Ten => 2,
        };
        if pixels.checked_add(pixels / 2)?.checked_mul(sample_bytes)? > GopHold::limit(self.options.cache_budget) {
            return None;
        }
        let renderer = self.part_renderer(comp, w, h)?;
        let slot = || self.retained_gop_picture.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let time = |k| match self.settings.sample(comp, k) {
            FrameSample::Progressive(t) if t >= Tick::ZERO && t < comp.duration => Some(t),
            _ => None,
        };
        let previous = slot().take().filter(|p| p.to == to && p.picture.fits(w, h));
        let reference = previous.as_ref().and_then(|p| Some((time(p.index)?, p.picture.as_ref())));
        let pack = Pack::Over(comp.background);
        self.caches.of(crate::JobRenderer::Cpu).next_batch();
        let draw = |k, _| {
            if !self.can_hold() {
                return None;
            }
            let t = time(k)?;
            let _end = self.job.accel.map(effectcraft_render::passes::CpuFrameEnd);
            let picture = if let Some((before, old)) = reference
                && let Some(rect) = renderer.shape_damage(self.job.comp, before, t, movers)
            {
                let part = self.drawn_noting(k, &renderer, |r| self.packed_region(r, t, rect, pack));
                // The rest of the picture comes from the one held.
                if let Some(kept) = self.kept.get() {
                    match (kept.files(k), previous.as_ref().and_then(|p| p.files.as_ref())) {
                        (Some(mut files), Some(before)) => {
                            files.extend(before);
                            kept.note(k, files);
                        }
                        _ => kept.forget(k),
                    }
                }
                let patched = patch_420(to, old, &part, rect, w)?;
                let drawn = u64::from(rect.x1 - rect.x0) * u64::from(rect.y1 - rect.y0);
                log::debug!(target: "effectcraft_export", "Card frame {k} redrew {drawn} of {} pixels", u64::from(w) * u64::from(h));
                patched
            } else {
                self.drawn_noting(k, &renderer, |r| self.reference_420(r, comp, t, to))
                    .unwrap_or_else(|rgba| to.convert(&rgba, w as usize, h as usize))
            };
            picture.fits(w, h).then(|| Pixels::Held420(Arc::new(picture)))
        };
        let pictures = self.render_frames(ks.to_vec(), draw, |_, p| p).into_iter().collect::<Option<Vec<_>>>()?;
        drop(previous);
        if !self.can_hold() {
            return None;
        }
        // Advance once per pass, never between concurrent draws. The next
        // pass may be reversed, discontiguous or on the other side of a cut.
        let Pixels::Held420(picture) = pictures.first()? else { return None };
        let files = self.kept.get().and_then(|kept| kept.files(first));
        let retained = GopHold::retain(first, to, picture, files, self.options.cache_budget);
        *slot() = retained;
        Some(pictures)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_color::Label;
    use effectcraft_project::render_queue::{Channels, OutputFormat, OutputModule, RenderSettings};
    use effectcraft_project::{ItemKind, Keyframe, LayerSource, Project, Value, build};
    use effectcraft_render::NoFootage;
    use effectcraft_time::FrameRate;

    #[test]
    fn repaint_vacated_pixels_and_both_stars_across_reverse_and_sparse_passes() {
        let mut project = Project::default();
        let rate = FrameRate::FPS_25;
        let (w, h) = (192, 128);
        let mut comp = Comp::new(w, h, rate, rate.tick_of(16));
        for y in [44.0, 80.0] {
            let mut star = build::layer(&mut project, &comp, "Star", LayerSource::Shape, (w, h), None);
            let ids = &mut build::Ids(&mut project.next_id);
            let contents = star.props.sub_mut("contents").unwrap();
            contents.children.push(build::shape_star(ids, true, 5.0, [0.0; 2], 8.0, 4.0).into());
            contents.children.push(build::shape_fill(ids, [1.0, 0.3, 0.1, 1.0]).into());
            star.props.prop_mut("transform/position").unwrap().keys =
                vec![Keyframe::new(Tick::ZERO, Value::Vec3([48.0, y, 0.0])), Keyframe::new(rate.tick_of(15), Value::Vec3([137.0, y, 0.0]))];
            star.props.prop_mut("transform/rotation").unwrap().keys =
                vec![Keyframe::new(Tick::ZERO, Value::Scalar(0.0)), Keyframe::new(rate.tick_of(15), Value::Scalar(90.0))];
            comp.layers.push(star);
        }
        let mut panel = build::layer(&mut project, &comp, "Panel", LayerSource::Shape, (w, h), None);
        let ids = &mut build::Ids(&mut project.next_id);
        let contents = panel.props.sub_mut("contents").unwrap();
        contents.children.push(build::shape_rect(ids, [120.0, 96.0], [0.0; 2], 0.0).into());
        contents.children.push(build::shape_fill(ids, [0.1, 0.2, 0.5, 1.0]).into());
        comp.layers.push(panel);
        let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let job = crate::Job {
            project: &project,
            comp: id,
            settings: &RenderSettings::default(),
            output: &OutputModule::for_format(OutputFormat::Hevc),
            path: "cards.mp4",
            expr: None,
            footage: &NoFootage,
            accel: None,
            nested_switches: true,
            sink: None,
            options: crate::JobOptions { strict_footage: true, ..Default::default() },
        };
        let cx = Cx::new(&job);
        let comp = cx.comp().unwrap();
        let movers = crate::cert::card_movers(&job).unwrap();
        let mut full = cx.renderer();
        full.cache = None;
        let to = Yuv420::default();
        let cold = cx.card_frames(comp, &[3], to, &movers).unwrap();
        assert!(cx.retained_gop_picture.lock().unwrap().is_some());
        let rect = full.shape_damage(id, rate.tick_of(3), rate.tick_of(4), &movers).unwrap();
        assert!(rect.x1 - rect.x0 < w && rect.y1 - rect.y0 < h);
        for ks in [[4, 12], [2, 9], [10, 1]] {
            let actual = cx.card_frames(comp, &ks, to, &movers).unwrap();
            for (k, px) in ks.into_iter().zip(actual) {
                let img = full.comp_frame(id, rate.tick_of(k as i64));
                let expected = to.convert(&img.to_rgba8_over(comp.background), w as usize, h as usize);
                assert_ne!(*cold[0].planes(8, w, h).unwrap(), expected);
                assert_eq!(*px.planes(8, w, h).unwrap(), expected, "frame {k}");
            }
        }
        drop(cx);

        // The sink used to suppress card holds entirely. Exercise both
        // the first full picture and a later pass through GOP admission.
        let mut fused = Cx::new(&job);
        fused.cpu_sink = true;
        fused.exact_holds = true;
        fused.card_movers.set(Some(movers)).unwrap();
        let comp = fused.comp().unwrap();
        for k in [3, 4] {
            let pass = fused.gop_frames(comp, vec![k], (Channels::Rgb, w, h), crate::encode::Input::Yuv420(to), false);
            let pictures = effectcraft_render::passes::block_on(pass);
            let [Pixels::Held420(held)] = pictures.as_slice() else { panic!("expected retained card") };
            let expected = to.over(&fused.renderer().comp_frame_cpu(id, rate.tick_of(k as i64)), comp.background);
            assert_eq!(held.as_ref(), &expected);
            assert!(fused.retained_gop_picture.lock().unwrap().as_ref().is_some_and(|p| p.index == k && Arc::ptr_eq(held, &p.picture)));
        }
        // VP9 also has byte planes, but uses a different chroma rule.
        let mean = Yuv420::from(Codes420::EightMean);
        for k in [4, 6] {
            let pass = fused.gop_frames(comp, vec![k], (Channels::Rgb, w, h), crate::encode::Input::Yuv420(mean), false);
            let pictures = effectcraft_render::passes::block_on(pass);
            let [Pixels::Held420(held)] = pictures.as_slice() else { panic!("expected mean-colour card") };
            let expected = mean.over(&fused.renderer().comp_frame_cpu(id, rate.tick_of(k as i64)), comp.background);
            assert_eq!(held.as_ref(), &expected);
            assert!(fused.retained_gop_picture.lock().unwrap().as_ref().is_some_and(|p| p.to == mean && Arc::ptr_eq(held, &p.picture)));
        }
        // Changing the output profile discards the byte reference. The
        // following nonadjacent pass can then patch the new word planes.
        let mut full = fused.renderer();
        full.cache = None;
        let ten = Yuv420::from(Codes420::Ten);
        for k in [4, 7, 2] {
            let pass = fused.gop_frames(comp, vec![k], (Channels::Rgb, w, h), crate::encode::Input::Yuv420(ten), false);
            let pictures = effectcraft_render::passes::block_on(pass);
            let [Pixels::Held420(held)] = pictures.as_slice() else { panic!("expected retained 10-bit card") };
            let expected = ten.over(&full.comp_frame_cpu(id, rate.tick_of(k as i64)), comp.background);
            assert_eq!(held.as_ref(), &expected);
            let samples = (w * h * 3 / 2) as usize;
            assert!(GopHold::retain(k, ten, held, None, Some(2 * samples - 1)).is_none());
            assert!(GopHold::retain(k, to, held, None, None).is_none());
            assert!(fused.retained_gop_picture.lock().unwrap().as_ref().is_some_and(|p| p.to == ten && Arc::ptr_eq(held, &p.picture)));
        }
        drop(fused);
        let mut trimmed = project.clone();
        trimmed.comp_mut(id).unwrap().layers[2].out_point = rate.tick_of(7);
        assert!(crate::cert::card_movers(&crate::Job { project: &trimmed, ..job }).is_none());
    }
}
