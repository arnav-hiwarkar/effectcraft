//! K1. An original 60 s moving-card timeline with 12 internal cuts. No files,
//! fonts or media. Count frame identities before grouping for the encoder.
use std::collections::HashSet;

use effectcraft_render::{NoFootage, RenderOpts, Renderer, cache::FrameKeys};

use super::*;

const RATE: FrameRate = FrameRate::FPS_30;
const INSERT: i64 = 450;
const SHIFT: i64 = 30;
const END: i64 = 1800;

pub(super) fn card(project: &mut Project, comp: &mut Comp, index: usize, start: i64, end: i64) {
    let color = [0.1 + index as f32 / 20.0, 0.25, 0.8];
    let item = project.add_item("Card", Label::Red, None, ItemKind::Solid(Solid { color, width: 12, height: 16, pixel_aspect: 1.0 }));
    let mut layer = build::layer(project, comp, "Card", LayerSource::Solid { item }, (12, 16), None);
    layer.start_time = RATE.tick_of(start);
    layer.in_point = layer.start_time;
    layer.out_point = RATE.tick_of(end);
    layer.props.prop_mut("transform/position").unwrap().keys = [(0, 8.0), (end - start, 55.0)]
        .into_iter()
        .map(|(k, x)| Keyframe::new(RATE.tick_of(k), Value::Vec3([x, 24.0, 0.0])))
        .collect();
    comp.layers.push(layer);
}

fn timeline() -> (Project, ItemId) {
    let mut project = Project::default();
    let mut comp = Comp::new(64, 48, RATE, RATE.tick_of(END));
    let mut start = 0;
    for (i, end) in (1..=11).map(|k| 150 * k).chain([1725, END]).enumerate() {
        card(&mut project, &mut comp, i, start, end);
        start = end;
    }
    let id = project.add_item("Cuts", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    (project, id)
}

pub(super) fn ripple(project: &Project, id: ItemId, insert: i64, shift: i64) -> Project {
    let mut edited = project.clone();
    let mut comp = edited.comp(id).unwrap().clone();
    let offset = RATE.tick_of(shift);
    comp.duration += offset;
    for layer in comp.layers.iter_mut().filter(|l| l.in_point >= RATE.tick_of(insert)) {
        layer.start_time += offset;
        layer.in_point += offset;
        layer.out_point += offset;
    }
    card(&mut edited, &mut comp, 13, insert, insert + shift);
    *edited.comp_mut(id).unwrap() = comp;
    edited
}

fn keys(project: &Project, id: ItemId) -> Vec<u128> {
    let r = Renderer::new(project, &NoFootage, RenderOpts::default());
    let comp = project.comp(id).unwrap();
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let total = settings.frame_count(comp);
    let memo = FrameKeys::for_export(&r, id, total);
    (0..total).map(|k| r.frame_key(id, settings.frame_time(comp, k), &memo).expect("generated pose has an exact key")).collect()
}

#[test]
fn ripple_key_census() {
    let (before, id) = timeline();
    let after = ripple(&before, id, INSERT, SHIFT);
    let original = keys(&before, id);
    let edited = keys(&after, id);
    assert_eq!(original.len(), END as usize);
    assert_eq!(edited.len(), (END + SHIFT) as usize);
    let stored: HashSet<_> = original.iter().copied().collect();
    let hits = edited.iter().filter(|&key| stored.contains(key)).count();
    let (start, length) = (INSERT as usize, SHIFT as usize);
    assert!(edited[start..start + length].iter().all(|key| !stored.contains(key)));
    let aligned = edited[..start].iter().chain(&edited[start + length..]).zip(&original).filter(|(a, b)| a == b).count();
    assert_eq!(hits, aligned, "a different pose matched a cached picture");
    let mut output = OutputModule::for_format(OutputFormat::Hevc);
    output.codec.rate_control = RateControlMode::Quality;
    let group = output.keyint(RATE.as_f64()) as usize;
    let groups: HashSet<_> = original.chunks(group).collect();
    let grouped: usize = edited.chunks(group).filter(|g| groups.contains(*g)).map(<[u128]>::len).sum();
    eprintln!("K1 HEVC quality 12 cuts, insert 1s at 15s: {hits}/{} keys, {aligned}/{} retained poses, {grouped} frames in matching {group}-frame groups",
        edited.len(), original.len());
}
