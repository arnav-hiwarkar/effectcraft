//! Sparse HEVC search proposals in visible picture coordinates. Only a live
//! codec can decide whether a proposal describes its reconstructed reference.

use effectcraft_render::cache::Damage;

use super::{Confidence, Priors, PxRect, SolidPrior, Transition};
use crate::cert::{Certifier, ExactBatch};

/// Half-open visible bounds, current-to-previous qpel vector, proposed QP
/// protection. The wavefront extension takes primitives across the crate boundary.
pub(crate) type Region = ([usize; 4], [i16; 2], i8);

impl Priors {
    pub(crate) fn follows(&self, size: (u32, u32), index: u64, previous: Option<u64>, keyint: u32) -> bool {
        self.size == size
            && self.index == index
            && previous.and_then(|i| i.checked_add(1)) == Some(index)
            && keyint != 0
            && !index.is_multiple_of(u64::from(keyint))
    }

    pub(crate) fn regions(&self, size: (u32, u32), index: u64, previous: Option<u64>, keyint: u32) -> &[Region] {
        if self.follows(size, index, previous, keyint) { &self.search } else { &[] }
    }
}

fn push(out: &mut Vec<Region>, r: PxRect, mv: [i16; 2], delta: i8) {
    if r.x1.saturating_sub(r.x0) >= 8 && r.y1.saturating_sub(r.y0) >= 8 {
        out.push(([r.x0 as usize, r.y0 as usize, r.x1 as usize, r.y1 as usize], mv, delta));
    }
}

/// Four disjoint bands. A vacated corner is just as uncertain as the
/// destination. No rectangle straddling this exclusion gets advice.
fn surround(out: &mut Vec<Region>, (w, h): (u32, u32), r: PxRect) {
    for band in
        [PxRect { x0: 0, y0: 0, x1: w, y1: r.y0 }, PxRect { x0: 0, y0: r.y1, x1: w, y1: h }, PxRect { x0: 0, x1: r.x0, ..r }, PxRect { x0: r.x1, x1: w, ..r }]
    {
        push(out, band, [0, 0], 0);
    }
}

fn solid(out: &mut Vec<Region>, size: (u32, u32), source: SolidPrior, before: PxRect) {
    let (Some(r), Some(-1), Confidence::Analytic) = (source.region, source.qp_delta, source.confidence) else { return };
    let mv = match source.transition {
        Some(Transition::Still) if r == before => [0, 0],
        Some(Transition::Motion { dx, dy }) if (dx, dy) != (0, 0) && dx.unsigned_abs() <= 256 && dy.unsigned_abs() <= 256 => [dx, dy],
        _ => return,
    };
    // On a 4:2:0 grid a protected candidate must land on whole chroma.
    // Nonintegral motion can still leave useful stationary background.
    let [dx, dy] = mv.map(|v| i32::from(v) / 4);
    if mv.iter().all(|v| v % 8 == 0)
        && r.x0.checked_add_signed(dx) == Some(before.x0)
        && r.x1.checked_add_signed(dx) == Some(before.x1)
        && r.y0.checked_add_signed(dy) == Some(before.y0)
        && r.y1.checked_add_signed(dy) == Some(before.y1)
    {
        push(out, r, mv, -1);
    }
    surround(out, size, PxRect { x0: r.x0.min(before.x0), y0: r.y0.min(before.y0), x1: r.x1.max(before.x1), y1: r.y1.max(before.y1) });
}

pub(super) fn plane(producer: &super::Producer<'_>, index: u64, pair: Option<(SolidPrior, PxRect)>) -> Vec<Region> {
    let mut out = Vec::new();
    let (Some(job), Some(previous), Some(end)) = (producer.search_job, index.checked_sub(1), index.checked_add(1)) else { return out };
    if producer.translation.is_some() {
        if let Some((source, before)) = pair {
            solid(&mut out, producer.size, source, before);
        }
        return out;
    }
    // Reuse the renderer's bounded walk (at most 16 layers). A region
    // occluded at either end cannot borrow the moving layer's vector.
    let (w, h) = producer.size;
    let Some(proof) = Certifier::new(job, previous, index..end) else {
        // ExactBatch also understands fixed shapes. The two slot IDs
        // must come from one walk over this pair of display samples.
        if let Some(batch) = ExactBatch::new(job, None, &[previous, index])
            && let [a, b] = batch.slots.as_slice()
            && a == b
        {
            push(&mut out, PxRect { x0: 0, y0: 0, x1: w, y1: h }, [0, 0], -1);
        }
        return out;
    };
    match proof.damage() {
        Damage::Nothing => {
            push(&mut out, PxRect { x0: 0, y0: 0, x1: w, y1: h }, [0, 0], -1);
            return out;
        }
        Damage::Whole => return out,
        Damage::Rect(r) => surround(&mut out, producer.size, r),
    }
    for r in proof.destinations() {
        let Some(old) = proof.tile(r).and_then(|tile| tile.exact_source(index)) else { continue };
        let qpel = |a: u32, b: u32| i16::try_from((i64::from(a) - i64::from(b)) * 4).ok().filter(|v| v.unsigned_abs() <= 256 && v % 8 == 0);
        if let (Some(dx), Some(dy)) = (qpel(old.x0, r.x0), qpel(old.y0, r.y0))
            && (dx, dy) != (0, 0)
        {
            push(&mut out, r, [dx, dy], -1);
        }
    }
    out
}

/// Only fill a gap in the analytic oracle. Zero motion is a candidate, never
/// an assertion about the reference. Both strengths require exact Y, Cb and Cr.
/// The codec accepts at most twenty regions and has no regional QP syntax.
pub(super) fn protect(plan: &crate::cert::saliency::Plan<'_>, pixels: &super::Pixels, (width, height): (u32, u32), index: u64, out: &mut Vec<Region>) {
    use super::Pixels;
    let key = crate::jnd::FrameKey { index, width, height };
    let map = match pixels {
        Pixels::Yuv420(_, p) => plan.propose(key, p),
        Pixels::Held420(p) => plan.held(key, p),
        Pixels::Hevc10(p) => plan.shared_deep(key, p),
        _ => None,
    };
    if let Some(deltas) = map.as_ref().and_then(|m| m.deltas(key)) {
        runs(out, key, deltas);
        log::debug!(target: "effectcraft_export", "saliency index={index} protected_search_regions={} regional_qp_applied=false", out.len());
    }
}

const MAX_REGIONS: usize = 20;

fn runs(out: &mut Vec<Region>, key: crate::jnd::FrameKey, deltas: &[i8]) {
    use crate::jnd::BLOCK;
    let Ok((cols, rows)) = key.grid() else { return };
    if deltas.len() != (cols * rows) as usize {
        return;
    }
    // Text gets first use of the limited slots. Never bridge a neutral cell.
    for priority in [-2, -1] {
        // Both priorities become -1 at the codec boundary. Keep their
        // partitions separate while deciding which slots to extend.
        let first = out.len();
        for (row, line) in deltas.chunks_exact(cols as usize).enumerate() {
            let y0 = row as u32 * BLOCK;
            // At capacity only runs ending on the preceding row can grow.
            if out.len() >= MAX_REGIONS && !out[first..].iter().any(|&([_, _, _, b], _, _)| b == y0 as usize) {
                return;
            }
            let mut start = 0;
            while start < line.len() {
                if line[start] != priority {
                    start += 1;
                    continue;
                }
                let mut end = start + 1;
                while end < line.len() && line[end] == priority {
                    end += 1;
                }
                let rect = PxRect { x0: start as u32 * BLOCK, y0, x1: (end as u32 * BLOCK).min(key.width), y1: (y0 + BLOCK).min(key.height) };
                if let Some((bounds, _, _)) =
                    out[first..].iter_mut().find(|([l, _, r, b], _, _)| *l == rect.x0 as usize && *r == rect.x1 as usize && *b == y0 as usize)
                {
                    bounds[3] = rect.y1 as usize;
                } else if out.len() < MAX_REGIONS {
                    push(out, rect, [0, 0], -1);
                }
                start = end;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_card_without_a_previous_footprint_preserves_hevc_packets() {
        use super::super::{Pixels, Producer, Translation};
        use crate::encode::{VideoEncoder, output_codes};
        use effectcraft_color::Label;
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        use effectcraft_project::{Comp, ItemKind, LayerSource, Project, Solid, build};
        use effectcraft_raster::yuv::Yuv420;
        use effectcraft_time::FrameRate;

        let mut project = Project::default();
        let rate = FrameRate::FPS_25;
        let size = (64, 64);
        let mut comp = Comp::new(size.0, size.1, rate, rate.tick_of(3));
        let solid = Solid { width: 20, height: 20, pixel_aspect: 1.0, color: [1.0, 0.0, 0.0] };
        let item = project.add_item("Red", Label::Red, None, ItemKind::Solid(solid));
        let mut card = build::layer(&mut project, &comp, "Card", LayerSource::Solid { item }, (20, 20), None);
        card.in_point = rate.tick_of(1);
        comp.layers.push(card);
        let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let mut output = OutputModule::for_format(OutputFormat::Hevc);
        output.keyframe_interval = 3;
        let job = crate::Job {
            project: &project,
            comp: id,
            settings: &RenderSettings::default(),
            output: &output,
            path: "card.mp4",
            expr: None,
            footage: &effectcraft_render::NoFootage,
            accel: None,
            nested_switches: true,
            sink: None,
            options: Default::default(),
        };
        let cx = crate::Cx::new(&job);
        let producer = Producer {
            size,
            pair_content: None,
            translation: Some(Translation::new(&cx, cx.comp().unwrap(), size).unwrap()),
            still: None,
            search_job: Some(&job),
            saliency: Some(crate::cert::saliency::Plan::new(&job).unwrap()),
        };
        let codes = output_codes(&project.settings, output.channels);
        let encoder = || crate::hevc_av1::Hevc::new(size.0, size.1, rate, &output, codes, 3, None).unwrap();
        let (mut reference, mut trial) = (encoder(), encoder());
        for index in 0..3 {
            let image = effectcraft_render::render_frame(&project, id, rate.tick_of(index as i64), 1.0);
            let to = Yuv420::default();
            let pixels = Pixels::Yuv420(to, to.convert(&image.to_rgba8_over([0.0; 3]), 64, 64));
            let hints = producer.for_frame(&pixels, index).unwrap();
            if index == 1 {
                assert_eq!(hints.source.unwrap().transition, Some(Transition::PossibleCut));
                assert!(!hints.regions(size, index, Some(0), 3).is_empty());
                assert!(hints.regions(size, index, None, 3).is_empty());
            }
            let expected = reference.encode(&pixels, index).unwrap();
            let actual = trial.encode_with_priors(&pixels, index, Some(&hints)).unwrap();
            assert_eq!(actual.len(), expected.len());
            for (a, b) in actual.iter().zip(&expected) {
                assert_eq!((&a.data, a.key, a.cto), (&b.data, b.key, b.cto));
            }
        }
        assert!(reference.flush().unwrap().is_empty() && trial.flush().unwrap().is_empty());
    }

    #[test]
    fn rotated_title_fallback_tracks_cuts_even_on_one_held_picture() {
        use std::sync::Arc;

        use super::super::{Pixels, Producer};
        use crate::cert::saliency::Plan;
        use crate::jnd::FrameKey;
        use effectcraft_color::Label;
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        use effectcraft_project::{Comp, ItemKind, Keyframe, LayerSource, Project, Value, build};
        use effectcraft_raster::yuv::{Frame420, Planes, Yuv420};
        use effectcraft_time::FrameRate;

        let rate = FrameRate::FPS_25;
        let size = (256, 256);
        let mut project = Project::default();
        let mut comp = Comp::new(size.0, size.1, rate, rate.tick_of(8));
        let mut title = build::layer(&mut project, &comp, "Title", LayerSource::Text, size, None);
        let Value::Text(doc) = &mut title.props.prop_mut("text/sourceText").unwrap().value else { panic!() };
        doc.text = "HHHH".into();
        doc.size = 28.0;
        title.start_time = rate.tick_of(2);
        title.in_point = title.start_time;
        title.out_point = rate.tick_of(6);
        title.props.prop_mut("transform/rotation").unwrap().keys =
            [(0, 0.0), (1, 90.0), (2, 90.0), (3, 0.0)].into_iter().map(|(i, angle)| Keyframe::new(rate.tick_of(i), Value::Scalar(angle))).collect();
        comp.layers.push(title);
        let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let job = crate::Job {
            project: &project,
            comp: id,
            settings: &RenderSettings::default(),
            output: &OutputModule::for_format(OutputFormat::Hevc),
            path: "title.mp4",
            expr: None,
            footage: &effectcraft_render::NoFootage,
            accel: None,
            nested_switches: true,
            sink: None,
            options: Default::default(),
        };
        let producer = Producer { size, pair_content: None, translation: None, still: None, search_job: Some(&job), saliency: Some(Plan::new(&job).unwrap()) };
        let fresh = Plan::new(&job).unwrap();
        // Contrast everywhere exposes stale boxes even after the glyphs vanish.
        let held = Arc::new(Frame420::Bits8(Planes { y: [16, 235].repeat(256 * 128), u: vec![128; 128 * 128], v: vec![128; 128 * 128] }));
        for index in [2, 3, 4, 6, 5, 1, 3, 2] {
            let key = FrameKey { index, width: size.0, height: size.1 };
            let pixels = Pixels::Held420(Arc::clone(&held));
            let hints = producer.for_frame(&pixels, index).unwrap();
            let mut expected = Vec::new();
            let map = fresh.propose(key, &held).unwrap();
            runs(&mut expected, key, map.deltas(key).unwrap());
            assert_eq!(hints.regions(size, index, Some(index - 1), 8), expected.as_slice());
            assert!(hints.regions(size, index, None, 8).is_empty());
            assert!(hints.regions(size, index, Some(index - 1), index as u32).is_empty());
            if !(2..6).contains(&index) {
                assert!(expected.is_empty());
                continue;
            }
            let [([l, t, r, b], _, _)] = expected.as_slice() else { panic!("expected one contiguous title box") };
            assert_eq!(b - t > r - l, matches!(index, 3 | 4));
        }
        // Cross-check actual rendered glyphs against the all-contrast boxes.
        for index in [2, 3] {
            let image = effectcraft_render::render_frame(&project, id, rate.tick_of(index as i64), 1.0);
            let frame = Yuv420::default().convert(&image.to_rgba8_over([0.25; 3]), 256, 256);
            let hints = producer.for_frame(&Pixels::Held420(Arc::new(frame)), index).unwrap();
            let envelope = producer.for_frame(&Pixels::Held420(Arc::clone(&held)), index).unwrap();
            let [([l, t, r, b], _, _)] = envelope.search.as_slice() else { panic!("missing envelope") };
            assert!(!hints.search.is_empty());
            for ([x0, y0, x1, y1], _, _) in &hints.search {
                assert!(l <= x0 && t <= y0 && x1 <= r && y1 <= b);
            }
        }
    }

    #[test]
    fn sparse_slots_prioritize_text_and_never_span_a_neutral_block() {
        let key = crate::jnd::FrameKey { index: 1, width: 72, height: 16 * 24 };
        let mut cells = [-1; 5 * 24];
        cells[115..].copy_from_slice(&[-2, -2, 0, -2, -2]);
        let mut out = Vec::new();
        runs(&mut out, key, &cells);
        assert!(out.len() <= 20);
        let edge = 23 * 16;
        assert!(out.iter().any(|&([l, t, r, _], _, q)| t == edge && l == 0 && r == 32 && q < 0));
        assert!(out.iter().any(|&([l, t, r, _], _, q)| t == edge && l == 48 && r == 72 && q < 0));
        assert!(out.iter().all(|&([l, t, r, _], mv, _)| mv == [0, 0] && (t != edge || l >= 48 || r <= 32)));
    }

    #[test]
    fn saturated_title_slots_grow_to_the_clipped_bottom_without_crossing_a_gap() {
        let key = crate::jnd::FrameKey { index: 1, width: 640, height: 2162 };
        let (cols, rows) = key.grid().unwrap();
        let mut cells = vec![0; (cols * rows) as usize];
        for line in cells.chunks_exact_mut(cols as usize) {
            for cell in line.iter_mut().step_by(2) {
                *cell = -2;
            }
        }
        // One vertical stroke ends early. A different priority, then a
        // reappearance, must not reconnect it or steal another stroke's slot.
        cells[cols as usize] = -1;
        let mut out = Vec::new();
        runs(&mut out, key, &cells);
        assert_eq!(out.len(), MAX_REGIONS);
        for (i, &([l, t, r, b], mv, delta)) in out.iter().enumerate() {
            assert_eq!((l, t, r), (32 * i, 0, 32 * i + 16));
            assert_eq!(b, if i == 0 { 16 } else { key.height as usize });
            assert_eq!(mv, [0, 0]);
            assert!(delta < 0);
        }
    }

    #[test]
    fn coalescing_preserves_the_exact_cell_mask_and_priority_boundaries() {
        let key = crate::jnd::FrameKey { index: 1, width: 56, height: 56 };
        let cells = [-2, -2, 0, -1, -2, -2, 0, -1, -1, -1, 0, -1, -1, 0, -1, -1];
        let mut out = Vec::new();
        runs(&mut out, key, &cells);
        let mut covered = [0; 16];
        for ([l, t, r, b], _, _) in out {
            assert!(r <= key.width as usize && b <= key.height as usize);
            let priority = cells[t / 16 * 4 + l / 16];
            assert!(priority < 0);
            for y in t / 16..b.div_ceil(16) {
                for x in l / 16..r.div_ceil(16) {
                    let i = y * 4 + x;
                    assert_eq!(covered[i], 0);
                    covered[i] = priority;
                }
            }
        }
        assert_eq!(covered, cells);
    }

    #[test]
    fn motion_avoids_vacated_pixels_and_does_not_cross_a_lane_gap() {
        let size = (128, 96);
        let before = PxRect { x0: 16, y0: 16, x1: 48, y1: 64 };
        let now = PxRect { x0: 32, y0: 16, x1: 64, y1: 64 };
        let source = SolidPrior {
            layer: effectcraft_project::LayerId(1),
            region: Some(now),
            transition: Transition::between([16.0, 16.0], [32.0, 16.0]),
            qp_delta: Some(-1),
            confidence: Confidence::Analytic,
        };
        let mut search = Vec::new();
        solid(&mut search, size, source, before);
        let hints = Priors { index: 7, size, source: Some(source), repeated_rows: None, still_input: false, search };
        let valid = hints.regions(size, 7, Some(6), 12);
        assert!(valid.iter().any(|&([x, ..], [dx, _], q)| x as i32 + i32::from(dx) / 4 == before.x0 as i32 && dx < 0 && q < 0));
        assert!(valid.iter().any(|&(_, mv, _)| mv == [0, 0]));
        for &([l, t, r, b], mv, _) in valid {
            if mv == [0, 0] {
                assert!(r <= before.x0 as usize || l >= now.x1 as usize || b <= now.y0 as usize || t >= now.y1 as usize);
            }
        }
        for previous in [None, Some(5), Some(7), Some(u64::MAX)] {
            assert!(hints.regions(size, 7, previous, 12).is_empty());
        }
        assert!(hints.regions(size, 7, Some(6), 7).is_empty());
        assert!(hints.regions(size, 8, Some(7), 12).is_empty());
        assert!(hints.regions((128, 94), 7, Some(6), 12).is_empty());
    }

    #[test]
    fn matching_rounded_boxes_do_not_turn_fractional_motion_into_chroma_aligned_motion() {
        let previous = [16.25, 8.25];
        let current = [18.3125, 8.25];
        let before = PxRect { x0: 16, y0: 8, x1: 49, y1: 33 };
        let source = SolidPrior {
            layer: effectcraft_project::LayerId(1),
            region: Some(PxRect { x0: 18, x1: 51, ..before }),
            transition: Transition::between(previous, current),
            qp_delta: Some(-1),
            confidence: Confidence::Analytic,
        };
        let mut out = Vec::new();
        solid(&mut out, (96, 64), source, before);
        assert!(out.iter().all(|&(_, mv, _)| mv == [0, 0]));
        assert!(Transition::between(previous, [16.3125, 8.25]).is_none());
        assert!(matches!(Transition::between(previous, [18.5, 8.25]), Some(Transition::Motion { .. })));
    }

    #[test]
    fn cuts_and_misaligned_chroma_cannot_authorize_foreground_search() {
        let size = (96, 64);
        let before = PxRect { x0: 16, y0: 8, x1: 48, y1: 32 };
        let source = SolidPrior {
            layer: effectcraft_project::LayerId(1),
            region: Some(PxRect { x0: 17, x1: 49, ..before }),
            transition: Some(Transition::PossibleCut),
            qp_delta: Some(-1),
            confidence: Confidence::Analytic,
        };
        let mut out = Vec::new();
        solid(&mut out, size, source, before);
        assert!(out.is_empty());
        let moving = SolidPrior { transition: Transition::between([16.0, 8.0], [17.0, 8.0]), ..source };
        solid(&mut out, size, moving, before);
        assert!(!out.is_empty() && out.iter().all(|&(_, mv, q)| mv == [0, 0] && q == 0));
    }
}
