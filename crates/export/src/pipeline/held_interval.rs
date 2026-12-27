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
        // Prefer a held tail after an intro. When the tail is already
        // moving out, the earliest lane may still be on the title.
        let last = *ks.iter().max()?;
        let frames = self.settings.frame_count(comp);
        if last >= frames {
            return None;
        }
        let candidate = |k| {
            let at = self.settings.frame_time(comp, k);
            let times = spans.interval(at)?;
            if !times.contains(&at) {
                return None;
            }
            let span = Interval { times, frames, to };
            let neighbour = span.contains(self, comp, k + 1) || (k > 0 && span.contains(self, comp, k - 1));
            neighbour.then_some(span)
        };
        if let Some(span) = candidate(last) {
            return Some(span);
        }
        let first = ks.iter().copied().min().filter(|&k| k != last)?;
        if let Some(span) = candidate(first) {
            return Some(span);
        }
        // A sparse pass can straddle both ramps of a long title. Probe
        // at most one more requested lane. An unsampled midpoint cannot
        // seed the retained picture.
        if ks.len() < 3 || !self.can_hold() {
            return None;
        }
        let middle = first.midpoint(last);
        let k = ks.iter().copied().filter(|&k| first < k && k < last).min_by_key(|k| k.abs_diff(middle))?;
        candidate(k)
    }
}

impl Interval {
    pub(super) fn contains(&self, cx: &Cx<'_>, comp: &Comp, k: u64) -> bool {
        k < self.frames && self.times.contains(&cx.settings.frame_time(comp, k))
    }

    pub(super) fn reference(&self, cx: &Cx<'_>, comp: &Comp) -> Option<(Arc<Frame420>, Option<ReadFiles>)> {
        let slot = cx.retained_gop_picture.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let last = slot.as_ref()?;
        if !cx.can_hold() || last.to != self.to || !last.picture.fits(comp.width, comp.height) || !self.contains(cx, comp, last.index) {
            return None;
        }
        Some((Arc::clone(&last.picture), last.files.clone()))
    }

    pub(super) fn retain(&self, cx: &Cx<'_>, index: u64, picture: &Pixels, files: Option<ReadFiles>) {
        let Pixels::Held420(planes) = picture else { return };
        let Some(comp) = cx.comp() else { return };
        if !cx.can_hold()
            || !self.contains(cx, comp, index)
            || !planes.fits(comp.width, comp.height)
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
    use effectcraft_project::{Footage, FootageKind, ItemId, ItemKind, Keyframe, LayerSource, Project, Solid, Value, build};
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

    fn with_soundtrack() -> (Project, ItemId, ItemId) {
        let rate = FrameRate::FPS_25;
        let mut project = Project::default();
        let mut comp = Comp::new(32, 16, rate, rate.tick_of(10));
        let solid = Solid { width: 12, height: 8, pixel_aspect: 1.0, color: [1.0, 0.0, 0.0] };
        let item = project.add_item("Card", Label::Red, None, ItemKind::Solid(solid));
        let mut card = build::layer(&mut project, &comp, "Card", LayerSource::Solid { item }, (12, 8), None);
        card.props.prop_mut("transform/opacity").unwrap().keys =
            [(0, 100.0), (5, 0.0), (6, 100.0)].map(|(k, v)| Keyframe::new(rate.tick_of(k), Value::Scalar(v)).hold()).into();
        comp.layers.push(card);
        let sound = Footage { kind: FootageKind::Audio, duration: comp.duration, has_audio: true, has_video: false, ..Default::default() };
        let audio = project.add_item("Audio", Label::Aqua, None, ItemKind::Footage(sound));
        let mut track = build::layer(&mut project, &comp, "Audio", LayerSource::Footage { item: audio }, (0, 0), None);
        track.in_point = rate.tick_of(2);
        track.out_point = rate.tick_of(8);
        track.props.prop_mut("audio/levels").unwrap().keys =
            [(2, -12.0), (4, 0.0)].map(|(k, v)| Keyframe::new(rate.tick_of(k), Value::Vec2([v; 2]))).into();
        comp.layers.push(track);
        let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        (project, id, audio)
    }

    fn movie_job<'a>(project: &'a Project, comp: ItemId, settings: &'a RenderSettings, output: &'a OutputModule) -> Job<'a> {
        Job {
            project,
            comp,
            settings,
            output,
            path: "card.mp4",
            expr: None,
            footage: &NoFootage,
            accel: None,
            nested_switches: true,
            sink: None,
            options: JobOptions { strict_footage: true, ..Default::default() },
        }
    }

    #[test]
    fn audio_trims_and_levels_preserve_the_picture_but_a_visual_pulse_breaks_the_hold() {
        let (project, id, _) = with_soundtrack();
        let settings = RenderSettings::default();
        for format in [OutputFormat::H264, OutputFormat::Hevc, OutputFormat::Av1] {
            let output = OutputModule::for_format(format);
            let job = movie_job(&project, id, &settings, &output);
            let cx = ordinary(&job);
            let comp = cx.comp().unwrap();
            let size = (Channels::Rgb, comp.width, comp.height);
            let input = Input::Yuv420(Yuv420::default());
            let pass = |k| block_on(cx.gop_frames(comp, vec![k], size, input, false)).pop().unwrap();
            let seed = pass(1);
            let Pixels::Held420(reference) = &seed else { panic!("missing card reference") };
            let after_fade = pass(4);
            assert!(matches!(&after_fade, Pixels::Held420(p) if Arc::ptr_eq(p, reference)));
            let pulse = pass(5);
            let tail = pass(9);
            let reverse = pass(7);
            assert!(matches!((&tail, &reverse), (Pixels::Held420(a), Pixels::Held420(b)) if Arc::ptr_eq(a, b)));
            let fresh = block_on(cx.draw_gop(comp, vec![4, 5, 9, 7], size, input, false));
            let actual = [after_fade, pulse, tail, reverse];
            assert_eq!(actual.len(), fresh.len());
            for (picture, expected) in actual.iter().zip(&fresh) {
                assert_eq!(picture.planes(8, size.1, size.2).unwrap(), expected.planes(8, size.1, size.2).unwrap());
            }
            assert_ne!(actual[0].planes(8, size.1, size.2).unwrap(), actual[1].planes(8, size.1, size.2).unwrap());
        }
    }

    #[test]
    fn dense_opacity_keys_share_one_picture_per_plateau_across_sound_changes() {
        let rate = FrameRate::FPS_25;
        let (mut project, id, _) = with_soundtrack();
        let card = &mut project.comp_mut(id).unwrap().layers[0];
        card.props.prop_mut("transform/opacity").unwrap().keys = (0..10)
            .map(|k| {
                let key = Keyframe::new(rate.tick_of(k), Value::Scalar(if k == 5 { 0.0 } else { 80.0 }));
                if (4..=6).contains(&k) { key.hold() } else { key }
            })
            .collect();
        let settings = RenderSettings::default();
        let output = OutputModule::for_format(OutputFormat::Hevc);
        let job = movie_job(&project, id, &settings, &output);
        let cx = ordinary(&job);
        let comp = cx.comp().unwrap();
        let size = (Channels::Rgb, comp.width, comp.height);
        let input = Input::Yuv420(Yuv420::default());
        let pass = |k| block_on(cx.gop_frames(comp, vec![k], size, input, false)).pop().unwrap();
        // Seed from the middle. Both directions must find the same
        // interval, even through a linear segment ending at a Hold key.
        let seed = pass(3);
        let Pixels::Held420(reference) = &seed else { panic!("missing plateau") };
        let ks = [0, 4, 5, 6, 9];
        let actual = ks.map(pass);
        let fresh = block_on(cx.draw_gop(comp, ks.to_vec(), size, input, false));
        assert_eq!(fresh.len(), actual.len());
        for ((picture, expected), k) in actual.iter().zip(&fresh).zip(ks) {
            assert_eq!(picture.planes(8, size.1, size.2).unwrap(), expected.planes(8, size.1, size.2).unwrap());
            assert_eq!(matches!(picture, Pixels::Held420(p) if Arc::ptr_eq(p, reference)), k < 5);
        }
        assert!(matches!((&actual[3], &actual[4]), (Pixels::Held420(a), Pixels::Held420(b)) if Arc::ptr_eq(a, b)));
        assert_ne!(actual[1].planes(8, size.1, size.2).unwrap(), actual[2].planes(8, size.1, size.2).unwrap());
        // Whole-group planning keeps the original per-key boundary.
        assert_eq!(StillSpans::new(&job, comp).unwrap().until(Tick::ZERO), Some(rate.tick_of(1)));
    }

    #[test]
    fn motion_under_zero_opacity_keeps_the_backdrop_cut_reveal_and_trim() {
        let rate = FrameRate::FPS_25;
        let (mut project, id, _) = with_soundtrack();
        let layout = project.comp(id).unwrap().clone();
        for (start, end, color) in [(0, 3, [0.0, 0.0, 1.0]), (3, 10, [0.0, 1.0, 0.0])] {
            let solid = Solid { width: 32, height: 16, pixel_aspect: 1.0, color };
            let item = project.add_item("Backdrop", Label::Aqua, None, ItemKind::Solid(solid));
            let mut base = build::layer(&mut project, &layout, "Backdrop", LayerSource::Solid { item }, (32, 16), None);
            base.in_point = rate.tick_of(start);
            base.out_point = rate.tick_of(end);
            project.comp_mut(id).unwrap().layers.push(base);
        }
        let card = &mut project.comp_mut(id).unwrap().layers[0];
        let offset = Tick(rate.tick_of(1).0 / 2);
        card.start_time = offset;
        card.in_point = rate.tick_of(1);
        card.out_point = rate.tick_of(9);
        card.props.prop_mut("transform/position").unwrap().keys =
            [(0, 10.0), (10, 22.0)].map(|(k, x)| Keyframe::new(rate.tick_of(k), Value::Vec3([x, 8.0, 0.0]))).into();
        card.props.prop_mut("transform/rotation").unwrap().keys =
            [(0, 0.0), (10, 90.0)].map(|(k, angle)| Keyframe::new(rate.tick_of(k), Value::Scalar(angle))).into();
        card.props.prop_mut("transform/opacity").unwrap().keys =
            [(0, 0.0), (2, 0.0), (5, 100.0), (6, 0.0)].map(|(k, v)| Keyframe::new(rate.tick_of(k), Value::Scalar(v)).hold()).into();
        let settings = RenderSettings::default();
        let output = OutputModule::for_format(OutputFormat::Hevc);
        let job = movie_job(&project, id, &settings, &output);
        let cx = ordinary(&job);
        let comp = cx.comp().unwrap();
        let size = (Channels::Rgb, comp.width, comp.height);
        let input = Input::Yuv420(Yuv420::default());
        let ks = [1, 2, 5, 3, 6, 8, 7, 9];
        let actual = ks.map(|k| block_on(cx.gop_frames(comp, vec![k], size, input, false)).pop().unwrap());
        let fresh = block_on(cx.draw_gop(comp, ks.to_vec(), size, input, false));
        assert_eq!(actual.len(), fresh.len());
        for (picture, expected) in actual.iter().zip(&fresh) {
            assert_eq!(picture.planes(8, 32, 16).unwrap(), expected.planes(8, 32, 16).unwrap());
        }
        let shared = |i: usize, j: usize| matches!((&actual[i], &actual[j]), (Pixels::Held420(a), Pixels::Held420(b)) if Arc::ptr_eq(a, b));
        assert!(shared(0, 1) && shared(2, 3) && shared(5, 6));
        assert!(!shared(1, 2) && !shared(3, 5) && !shared(6, 7));
        assert_ne!(actual[1].planes(8, 32, 16).unwrap(), actual[2].planes(8, 32, 16).unwrap());
        assert_ne!(actual[3].planes(8, 32, 16).unwrap(), actual[4].planes(8, 32, 16).unwrap());
        let spans = cx.gop_spans.get().unwrap().as_ref().unwrap();
        let reveal = offset + rate.tick_of(5);
        assert_eq!(spans.until(reveal - Tick(1)), Some(reveal));
        assert_eq!(spans.until(reveal), Some(reveal));
        assert_eq!(spans.until(rate.tick_of(7)), Some(rate.tick_of(9)));
        assert_eq!(StillSpans::new(&job, comp).unwrap().until(rate.tick_of(2)), Some(rate.tick_of(2)));
    }

    #[test]
    fn static_zero_alone_hides_motion_and_a_foreign_composition_cannot_claim_it() {
        let rate = FrameRate::FPS_25;
        let (mut project, id, _) = with_soundtrack();
        project.comp_mut(id).unwrap().layers[0].props.prop_mut("transform/position").unwrap().keys =
            [(0, 8.0), (9, 24.0)].map(|(k, x)| Keyframe::new(rate.tick_of(k), Value::Vec3([x, 8.0, 0.0]))).into();
        let settings = RenderSettings::default();
        let output = OutputModule::for_format(OutputFormat::H264);
        for alpha in [0.0, 0.001] {
            let opacity = project.comp_mut(id).unwrap().layers[0].props.prop_mut("transform/opacity").unwrap();
            opacity.keys.clear();
            opacity.value = Value::Scalar(alpha);
            let job = movie_job(&project, id, &settings, &output);
            let cx = ordinary(&job);
            let comp = cx.comp().unwrap();
            let size = (Channels::Rgb, comp.width, comp.height);
            let input = Input::Yuv420(Yuv420::default());
            assert_eq!(cx.gop_interval(comp, &[2, 4], size, input, false).is_some(), alpha == 0.0);
            let foreign = comp.clone();
            assert!(cx.gop_interval(&foreign, &[2, 4], size, input, false).is_none());
        }
    }

    #[test]
    fn plateau_cannot_bridge_an_eased_excursion_or_admit_time_remap() {
        use effectcraft_project::keyframe::{Ease, Interp};

        let rate = FrameRate::FPS_25;
        let (mut project, id, _) = with_soundtrack();
        let opacity = project.comp_mut(id).unwrap().layers[0].props.prop_mut("transform/opacity").unwrap();
        opacity.keys = [0, 2, 4, 6, 8].map(|k| Keyframe::new(rate.tick_of(k), Value::Scalar(50.0))).into();
        opacity.keys[2].out_interp = Interp::Bezier;
        opacity.keys[2].out_ease = vec![Ease { speed: 100.0, influence: 0.5 }];
        assert_ne!(opacity.value_at(rate.tick_of(5)), opacity.keys[2].value);
        let settings = RenderSettings::default();
        let output = OutputModule::for_format(OutputFormat::H264);
        let job = movie_job(&project, id, &settings, &output);
        let spans = StillSpans::for_gop(&job).unwrap();
        assert_eq!(spans.until(rate.tick_of(1)), Some(rate.tick_of(4)));
        assert_eq!(spans.until(rate.tick_of(5)), Some(rate.tick_of(5)));
        assert_eq!(spans.interval(rate.tick_of(9)).unwrap().start, rate.tick_of(6));

        let remap = build::Ids(&mut project.next_id).prop("timeRemap", "Time Remap", Value::Scalar(0.0));
        project.comp_mut(id).unwrap().layers[0].props.children.push(remap.into());
        assert!(StillSpans::for_gop(&movie_job(&project, id, &settings, &output)).is_none());
    }

    #[test]
    fn long_trimmed_hold_walks_once_across_forward_and_reverse_batches() {
        use effectcraft_project::render_queue::TimeSpan;
        use std::sync::atomic::Ordering;

        let rate = FrameRate::FPS_25;
        let (mut project, id, _) = with_soundtrack();
        let comp = project.comp_mut(id).unwrap();
        comp.duration = rate.tick_of(100_010);
        let card = &mut comp.layers[0];
        let start = rate.tick_of(3) + Tick(1);
        let end = rate.tick_of(100_002);
        card.in_point = start;
        card.out_point = end;
        card.props.prop_mut("transform/opacity").unwrap().keys =
            [0, 100_005].map(|k| Keyframe::new(rate.tick_of(k), Value::Scalar(100.0))).into();
        // Output frame zero lands on composition frame two.
        let time_span = TimeSpan::Custom { start: rate.tick_of(1) + Tick(1), end: comp.duration };
        let settings = RenderSettings { time_span, ..Default::default() };
        let output = OutputModule::for_format(OutputFormat::H264);
        let job = movie_job(&project, id, &settings, &output);
        let cx = ordinary(&job);
        let comp = cx.comp().unwrap();
        let size = (Channels::Rgb, comp.width, comp.height);
        let input = Input::Yuv420(Yuv420::default());
        let batch = |ks: &[u64]| cx.gop_interval(comp, ks, size, input, false).unwrap();
        let span = batch(&[2, 3]);
        assert!(!span.contains(&cx, comp, 1));
        assert!(!span.contains(&cx, comp, 100_000));
        for ks in [[4, 5], [99_998, 99_999], [60, 59], [3, 2]] {
            assert_eq!(batch(&ks).times, start..end);
        }
        let spans = cx.gop_spans.get().unwrap().as_ref().unwrap();
        assert_eq!(spans.until(start), Some(end));
        assert_eq!(spans.until(end - Tick(1)), Some(end));
        assert_eq!(spans.proof_walks.load(Ordering::Relaxed), 1);
        assert_eq!(spans.until(start - Tick(1)), Some(start));
        assert_eq!(spans.until(end), Some(comp.duration));
        assert!(spans.interval(Tick(-1)).is_none());
        assert!(spans.interval(comp.duration).is_none());
        assert!(cx.gop_interval(comp, &[2, settings.frame_count(comp)], size, input, false).is_none());
    }

    #[test]
    fn cancellation_blocks_a_warm_proof_and_an_already_selected_reference() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let (project, id, _) = with_soundtrack();
        let settings = RenderSettings::default();
        let output = OutputModule::for_format(OutputFormat::H264);
        let stop = AtomicBool::new(false);
        let mut job = movie_job(&project, id, &settings, &output);
        job.options.stop = Some(&stop);
        let cx = ordinary(&job);
        let comp = cx.comp().unwrap();
        let size = (Channels::Rgb, comp.width, comp.height);
        let input = Input::Yuv420(Yuv420::default());
        let seed = block_on(cx.gop_frames(comp, vec![1], size, input, false));
        let next = || cx.gop_interval(comp, &[4], size, input, false);
        let span = next().unwrap();
        assert!(span.reference(&cx, comp).is_some());
        stop.store(true, Ordering::Relaxed);
        assert!(next().is_none());
        assert!(span.reference(&cx, comp).is_none());
        *cx.retained_gop_picture.lock().unwrap() = None;
        span.retain(&cx, 1, &seed[0], None);
        assert!(cx.retained_gop_picture.lock().unwrap().is_none());
    }

    #[test]
    fn soundtrack_exception_refuses_hidden_picture_inputs_and_dependencies() {
        use effectcraft_project::{Expression, MatteKind, TrackMatte};

        let (project, id, audio) = with_soundtrack();
        let settings = RenderSettings::default();
        let output = OutputModule::for_format(OutputFormat::H264);
        let eligible = |p: &Project| StillSpans::for_gop(&movie_job(p, id, &settings, &output)).is_some();
        assert!(eligible(&project));
        let mut solo = project.clone();
        solo.comp_mut(id).unwrap().layers[1].switches.solo = true;
        assert!(!eligible(&solo));
        let mut expression = project.clone();
        expression.comp_mut(id).unwrap().layers[1].props.prop_mut("audio/levels").unwrap().expr = Some(Expression { text: "time".into(), enabled: true });
        assert!(!eligible(&expression));
        let mut video = project.clone();
        video.comp_mut(id).unwrap().layers[1].switches.video = false;
        let ItemKind::Footage(f) = &mut video.items.get_mut(&audio).unwrap().kind else { panic!() };
        f.has_video = true;
        assert!(!eligible(&video));
        let provider = project.comp(id).unwrap().layers[1].id;
        let mut matte = project.clone();
        matte.comp_mut(id).unwrap().layers[0].track_matte = Some(TrackMatte { layer: provider, kind: MatteKind::Alpha });
        assert!(!eligible(&matte));
        let mut linked = project;
        let spec = effectcraft_effects::find("ec.channel.setmatte").unwrap();
        let mut fx = effectcraft_effects::instantiate(spec, &mut build::Ids(&mut linked.next_id), "Matte", [12.0, 8.0]);
        fx.get_mut("takeMatteFromLayer").unwrap().value = Value::Layer(Some(provider.0));
        linked.comp_mut(id).unwrap().layers[0].props.sub_mut("effects").unwrap().children.push(fx.into());
        assert!(!eligible(&linked));
    }

    #[test]
    fn equal_linear_title_keys_hold_between_subframe_boundaries_even_beside_a_moving_outro() {
        let rate = FrameRate::FPS_25;
        let mut project = Project::default();
        let mut comp = Comp::new(128, 64, rate, rate.tick_of(12));
        let mut title = build::layer(&mut project, &comp, "Title", LayerSource::Text, (128, 64), None);
        let Value::Text(doc) = &mut title.props.prop_mut("text/sourceText").unwrap().value else { panic!() };
        doc.text = "Title".into();
        doc.size = 16.0;
        let offset = Tick(rate.tick_of(1).0 / 2);
        title.start_time = offset;
        title.props.prop_mut("transform/position").unwrap().keys = [(0, 8.0), (2, 40.0), (7, 40.0), (10, 112.0)]
            .map(|(k, x)| Keyframe::new(rate.tick_of(k), Value::Vec3([x, 32.0, 0.0])))
            .into();
        title.props.prop_mut("transform/opacity").unwrap().keys = [2, 7].map(|k| Keyframe::new(rate.tick_of(k), Value::Scalar(80.0))).into();
        comp.layers.push(title);
        let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let settings = RenderSettings::default();
        let output = OutputModule::for_format(OutputFormat::Hevc);
        let job = movie_job(&project, id, &settings, &output);
        let cx = ordinary(&job);
        let comp = cx.comp().unwrap();
        let size = (Channels::Rgb, comp.width, comp.height);
        let input = Input::Yuv420(Yuv420::default());
        let spans = StillSpans::new(&job, comp).unwrap();
        let exit = offset + rate.tick_of(7);
        assert_eq!(spans.until(rate.tick_of(3)), Some(exit));
        let span = spans.interval(exit - Tick(1)).unwrap();
        assert!(span.contains(&(offset + rate.tick_of(2))) && !span.contains(&exit));
        let seed = block_on(cx.gop_frames(comp, vec![7], size, input, false));
        let [Pixels::Held420(reference)] = seed.as_slice() else { panic!("missing title reference") };
        let ks = vec![9, 3, 6];
        let actual = block_on(cx.gop_frames(comp, ks.clone(), size, input, false));
        let fresh = block_on(cx.draw_gop(comp, ks, size, input, false));
        assert_eq!(actual.len(), fresh.len());
        for (picture, expected) in actual.iter().zip(&fresh) {
            assert_eq!(picture.planes(8, size.1, size.2).unwrap(), expected.planes(8, size.1, size.2).unwrap());
        }
        assert_ne!(actual[0].planes(8, size.1, size.2).unwrap(), actual[1].planes(8, size.1, size.2).unwrap());
        for p in &actual[1..] {
            assert!(matches!(p, Pixels::Held420(a) if Arc::ptr_eq(a, reference)));
        }
    }

    #[test]
    fn sparse_pass_carries_an_interior_plateau_between_moving_ends() {
        let rate = FrameRate::FPS_25;
        let (mut project, id, _) = with_soundtrack();
        project.comp_mut(id).unwrap().layers[0].props.prop_mut("transform/opacity").unwrap().keys =
            [(0, 0.0), (3, 100.0), (7, 100.0), (9, 0.0)].map(|(k, v)| Keyframe::new(rate.tick_of(k), Value::Scalar(v))).into();
        let settings = RenderSettings::default();
        let output = OutputModule::for_format(OutputFormat::H264);
        let job = movie_job(&project, id, &settings, &output);
        let cx = ordinary(&job);
        let comp = cx.comp().unwrap();
        let size = (Channels::Rgb, comp.width, comp.height);
        let input = Input::Yuv420(Yuv420::default());
        let pass = |ks| block_on(cx.gop_frames(comp, ks, size, input, false));
        let seed = pass(vec![8, 1, 4, 2]);
        let Pixels::Held420(reference) = &seed[2] else { panic!("missing interior reference") };
        // The midpoint is held but none of these requests is on it.
        assert!(cx.gop_interval(comp, &[1, 2, 8], size, input, false).is_none());
        let ks = vec![5, 1, 8, 6];
        let actual = pass(ks.clone());
        let fresh = block_on(cx.draw_gop(comp, ks.clone(), size, input, false));
        assert_eq!(actual.len(), ks.len());
        assert_eq!(fresh.len(), ks.len());
        for ((picture, expected), k) in actual.iter().zip(&fresh).zip(ks) {
            assert_eq!(picture.planes(8, size.1, size.2).unwrap(), expected.planes(8, size.1, size.2).unwrap());
            assert_eq!(matches!(picture, Pixels::Held420(p) if Arc::ptr_eq(p, reference)), (3..7).contains(&k));
        }
    }

    #[test]
    fn equal_endpoints_do_not_certify_spatial_loops_temporal_ease_or_expressions() {
        use effectcraft_project::keyframe::{Ease, Interp};

        let (mut project, id, _) = with_soundtrack();
        let settings = RenderSettings::default();
        let output = OutputModule::for_format(OutputFormat::Hevc);
        let rate = FrameRate::FPS_25;
        let middle = rate.tick_of(2);
        let holds = |project: &Project| {
            let job = movie_job(project, id, &settings, &output);
            StillSpans::for_gop(&job).and_then(|s| s.interval(middle)).is_some_and(|span| span.contains(&middle))
        };
        let props = &mut project.comp_mut(id).unwrap().layers[0].props;
        let position = props.prop_mut("transform/position").unwrap();
        position.keys = [0, 4].map(|k| Keyframe::new(rate.tick_of(k), Value::Vec3([16.0, 8.0, 0.0]))).into();
        position.keys[1].spatial_auto = false;
        position.keys[1].spatial_in = [12.0, 0.0, 0.0];
        assert_ne!(position.value_at(middle), position.keys[0].value);
        assert!(!holds(&project));

        let props = &mut project.comp_mut(id).unwrap().layers[0].props;
        props.prop_mut("transform/position").unwrap().keys.clear();
        let opacity = props.prop_mut("transform/opacity").unwrap();
        opacity.keys = [0, 4].map(|k| Keyframe::new(rate.tick_of(k), Value::Scalar(50.0))).into();
        opacity.keys[1].in_interp = Interp::Bezier;
        opacity.keys[1].in_ease = vec![Ease { speed: 100.0, influence: 0.5 }];
        assert_ne!(opacity.value_at(middle), opacity.keys[0].value);
        assert!(!holds(&project));

        let opacity = project.comp_mut(id).unwrap().layers[0].props.prop_mut("transform/opacity").unwrap();
        opacity.keys[1].in_interp = Interp::Linear;
        assert!(holds(&project));
        project.comp_mut(id).unwrap().layers[0].props.prop_mut("transform/opacity").unwrap().expr =
            Some(effectcraft_project::Expression { text: "time * 100".into(), enabled: true });
        assert!(!holds(&project));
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
