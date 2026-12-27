//! A pass-local interval key and one budgeted reference for the next pass.
//! Never compare render hashes across passes, even for a generated scene.

use std::ops::Range;
use std::sync::Arc;

use super::{Channels, Comp, Cx, Frame420, GopHold, Input, Pixels, ReadFiles, Tick, Yuv420};
use crate::cert::still::StillSpans;

#[derive(PartialEq, Eq, Hash)]
pub(super) enum Key {
    Interval,
    Picture(u64),
}

pub(super) struct Interval {
    times: Range<Tick>,
    frames: u64,
    to: Yuv420,
}

impl Cx<'_> {
    pub(super) fn gop_interval(&self, comp: &Comp, ks: &[u64], size: (Channels, u32, u32), input: Input, packed: bool) -> Option<Interval> {
        // The opt-in pose and card planners own the same retention slot.
        if packed || self.exact_holds {
            return None;
        }
        let to = self.exact_input(comp, size, input)?;
        let spans = self.gop_spans.get_or_init(|| StillSpans::for_gop(self.job)).as_ref()?;
        // Lanes often request an intro and a held tail in the same pass.
        // Pick one interval irrespective of lane order. Other samples still
        // benefit from ordinary within-pass sharing.
        let k = *ks.iter().max()?;
        let frames = self.settings.frame_count(comp);
        if k >= frames {
            return None;
        }
        let times = spans.interval(self.settings.frame_time(comp, k))?;
        let span = Interval { times, frames, to };
        let neighbour = span.contains(self, comp, k + 1) || (k > 0 && span.contains(self, comp, k - 1));
        if !span.contains(self, comp, k) || !neighbour {
            return None;
        }
        Some(span)
    }
}

impl Interval {
    pub(super) fn contains(&self, cx: &Cx<'_>, comp: &Comp, k: u64) -> bool {
        k < self.frames && self.times.contains(&cx.settings.frame_time(comp, k))
    }

    pub(super) fn reference(&self, cx: &Cx<'_>, comp: &Comp) -> Option<(Arc<Frame420>, Option<ReadFiles>)> {
        let slot = cx.retained_gop_picture.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let last = slot.as_ref()?;
        if last.to != self.to || !last.picture.fits(comp.width, comp.height) || !self.contains(cx, comp, last.index) {
            return None;
        }
        Some((Arc::clone(&last.picture), last.files.clone()))
    }

    pub(super) fn retain(&self, cx: &Cx<'_>, index: u64, picture: &Pixels, files: Option<ReadFiles>) {
        let Pixels::Held420(planes) = picture else { return };
        let Some(comp) = cx.comp() else { return };
        if !planes.fits(comp.width, comp.height)
            || (cx.kept.get().is_some() && !files.as_ref().is_some_and(|f| f.is_complete() && f.is_empty() && !f.is_partial() && !f.is_unkeyed()))
        {
            return;
        }
        let slot = || cx.retained_gop_picture.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        *slot() = None;
        let retained = GopHold::retain(index, self.to, planes, files, cx.options.cache_budget);
        *slot() = retained;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Job, JobOptions};
    use effectcraft_color::Label;
    use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
    use effectcraft_project::{ItemKind, Keyframe, LayerSource, Project, Solid, Value, build};
    use effectcraft_raster::yuv::Codes420;
    use effectcraft_render::{NoFootage, passes::block_on};
    use effectcraft_time::FrameRate;

    fn ordinary<'a>(job: &'a Job<'a>) -> Cx<'a> {
        let mut cx = Cx::new(job);
        cx.exact_holds = false;
        cx.keyed_holds = true;
        cx.sparse_tiles = false;
        cx.gop_holds.set(false).unwrap();
        cx
    }

    #[test]
    fn title_and_deep_card_stack_share_the_final_pose_across_singletons() {
        let rate = FrameRate::FPS_30;
        let size = (Channels::Rgb, 128, 64);
        for title in [true, false] {
            let mut project = Project::default();
            let mut comp = Comp::new(size.1, size.2, rate, rate.tick_of(15));
            let solid = Solid { width: 12, height: 8, pixel_aspect: 1.0, color: [1.0, 0.3, 0.0] };
            let item = project.add_item("Card", Label::Red, None, ItemKind::Solid(solid));
            let source = if title { LayerSource::Text } else { LayerSource::Solid { item } };
            let mut lead = build::layer(&mut project, &comp, "Lead", source, (12, 8), None);
            if title {
                let Value::Text(doc) = &mut lead.props.prop_mut("text/sourceText").unwrap().value else { panic!() };
                doc.text = "Title".into();
                doc.size = 16.0;
            } else {
                for _ in 0..39 {
                    let card = build::layer(&mut project, &comp, "Background", LayerSource::Solid { item }, (12, 8), None);
                    comp.layers.push(card);
                }
            }
            lead.props.prop_mut("transform/position").unwrap().keys =
                [(0, 10.0), (10, 40.0)].map(|(k, x)| Keyframe::new(rate.tick_of(k), Value::Vec3([x, 32.0, 0.0]))).into();
            comp.layers.push(lead);
            let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
            let job = Job {
                project: &project,
                comp: id,
                settings: &RenderSettings::default(),
                output: &OutputModule::for_format(OutputFormat::H264),
                path: "holds.mp4",
                expr: None,
                footage: &NoFootage,
                accel: None,
                nested_switches: true,
                sink: None,
                options: JobOptions { strict_footage: true, ..Default::default() },
            };
            let cx = ordinary(&job);
            let comp = cx.comp().unwrap();
            let input = Input::Yuv420(Yuv420::default());
            let ks: Vec<_> = (0..cx.settings.frame_count(comp)).collect();
            let fresh = block_on(cx.draw_gop(comp, ks.clone(), size, input, false));
            assert_eq!(fresh.len(), ks.len());
            assert_ne!(fresh.first().unwrap().planes(8, 128, 64).unwrap(), fresh.last().unwrap().planes(8, 128, 64).unwrap());
            let mut previous = None;
            let mut saved = 0;
            for (&k, expected) in ks.iter().zip(&fresh) {
                let actual = block_on(cx.gop_frames(comp, vec![k], size, input, false)).pop().unwrap();
                assert_eq!(actual.planes(8, size.1, size.2).unwrap(), expected.planes(8, size.1, size.2).unwrap());
                if let Pixels::Held420(p) = actual {
                    if previous.as_ref().is_some_and(|last| Arc::ptr_eq(last, &p)) {
                        saved += 1;
                    }
                    previous = Some(p);
                }
            }
            assert!(saved * 5 >= ks.len(), "title={title}, only {saved} singleton draws avoided");
        }
    }

    #[test]
    fn reverse_pass_respects_layer_time_pulse_trim_and_chroma_mode() {
        let rate = FrameRate::FPS_25;
        let mut project = Project::default();
        let mut comp = Comp::new(32, 16, rate, rate.tick_of(16));
        let solid = Solid { width: 9, height: 5, pixel_aspect: 1.0, color: [1.0, 0.0, 0.0] };
        let item = project.add_item("Card", Label::Red, None, ItemKind::Solid(solid));
        let mut layer = build::layer(&mut project, &comp, "Card", LayerSource::Solid { item }, (9, 5), None);
        layer.start_time = rate.tick_of(2);
        layer.in_point = rate.tick_of(3);
        layer.out_point = rate.tick_of(12);
        layer.props.prop_mut("transform/opacity").unwrap().keys =
            [(0, 100.0), (4, 0.0), (5, 100.0)].map(|(k, v)| Keyframe::new(rate.tick_of(k), Value::Scalar(v)).hold()).into();
        comp.layers.push(layer);
        let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let mut job = Job {
            project: &project,
            comp: id,
            settings: &RenderSettings::default(),
            output: &OutputModule::for_format(OutputFormat::Hevc),
            path: "holds.mp4",
            expr: None,
            footage: &NoFootage,
            accel: None,
            nested_switches: true,
            sink: None,
            options: JobOptions { strict_footage: true, ..Default::default() },
        };
        {
            let cx = ordinary(&job);
            let comp = cx.comp().unwrap();
            let size = (Channels::Rgb, comp.width, comp.height);
            let pass = |ks, mode| block_on(cx.gop_frames(comp, ks, size, Input::Yuv420(mode), false));
            let mode = Yuv420::default();
            let cold = pass(vec![11], mode);
            let [Pixels::Held420(reference)] = cold.as_slice() else { panic!("no seed") };
            let ks = vec![10, 6, 7, 2, 5];
            let next = pass(ks.clone(), mode);
            let fresh = block_on(cx.draw_gop(comp, ks, size, Input::Yuv420(mode), false));
            assert_eq!(next.len(), fresh.len());
            for (actual, expected) in next.iter().zip(&fresh) {
                assert_eq!(actual.planes(8, 32, 16).unwrap(), expected.planes(8, 32, 16).unwrap());
            }
            assert!(matches!(&next[0], Pixels::Held420(p) if Arc::ptr_eq(p, reference)));
            assert!(matches!(&next[2], Pixels::Held420(p) if Arc::ptr_eq(p, reference)));
            assert_ne!(next[0].planes(8, 32, 16).unwrap(), next[1].planes(8, 32, 16).unwrap());
            let repacked = pass(vec![9], Codes420::EightMean.into());
            assert!(matches!(&repacked[0], Pixels::Held420(p) if !Arc::ptr_eq(p, reference)));
            let trimmed = pass(vec![12], mode);
            assert_ne!(trimmed[0].planes(8, 32, 16).unwrap(), next[0].planes(8, 32, 16).unwrap());
        }
        job.options.cache_budget = Some(0);
        let cx = ordinary(&job);
        let _ = block_on(cx.gop_frames(cx.comp().unwrap(), vec![11], (Channels::Rgb, 32, 16), Input::Yuv420(Yuv420::default()), false));
        assert!(cx.retained_gop_picture.lock().unwrap().is_none());
    }
}
