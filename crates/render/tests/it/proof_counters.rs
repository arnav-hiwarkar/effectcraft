//! Exercise the same trace consumed by the PNG census, including a refusal with no lookup.
use effectcraft_color::Label;
use effectcraft_keyframe::Value;
use effectcraft_project::build::{self, Ids};
use effectcraft_project::{Comp, ItemKind, LayerSource, Project, Solid};
use effectcraft_render::{EvalCtx, LayerCache, NoFootage, Renderer};
use effectcraft_time::{FrameRate, Tick};
use std::cell::RefCell;

struct Trace;

thread_local! {
    static EVENTS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

impl log::Log for Trace {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.target() == "effectcraft_cover"
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            EVENTS.with_borrow_mut(|events| events.push(record.args().to_string()));
        }
    }

    fn flush(&self) {}
}

#[test]
fn proof_counters_separate_refusals_from_lookups() {
    let mut p = Project::default();
    let mut comp = Comp::new(4, 4, FrameRate::FPS_30, Tick::from_seconds_f64(1.0));
    let item = p.add_item("Solid", Label::Red, None, ItemKind::Solid(Solid { color: [0.1, 0.3, 0.6], width: 4, height: 4, pixel_aspect: 1.0 }));
    let mut layer = build::layer(&mut p, &comp, "Leaf", LayerSource::Solid { item }, (4, 4), None);
    let item = p.add_item("Base", Label::Red, None, ItemKind::Solid(Solid { color: [1.0, 0.0, 0.0], width: 4, height: 4, pixel_aspect: 1.0 }));
    // Four ports per stage. Four stages fit the dependency budget, five exceed it.
    let spec = effectcraft_effects::find("ec.channel.setchannels").unwrap();
    for _ in 0..5 {
        let source = layer.id.0;
        comp.layers.push(layer);
        layer = build::layer(&mut p, &comp, "Owner", LayerSource::Solid { item }, (4, 4), None);
        let mut effect = effectcraft_effects::instantiate(spec, &mut Ids(&mut p.next_id), spec.name, [4.0, 4.0]);
        for port in 1..=4 {
            effect.prop_mut(&format!("sourceLayer{port}")).unwrap().value = Value::Layer(Some(source));
            effect.prop_mut(&format!("sourceLayer{port}Source")).unwrap().value = Value::Enum(2);
        }
        layer.props.sub_mut("effects").unwrap().children.push(effect.into());
    }
    comp.layers.push(layer);
    let id = p.add_item("Chain", Label::Red, None, ItemKind::Comp(comp.into()));
    let mut outer = Comp::new(4, 4, FrameRate::FPS_30, Tick::from_seconds_f64(1.0));
    let nested = build::layer(&mut p, &outer, "Nested", LayerSource::Comp { item: id }, (4, 4), Some(outer.duration));
    outer.layers.push(nested);
    let outer_id = p.add_item("Outer", Label::Red, None, ItemKind::Comp(outer.into()));
    let comp = p.comp(id).unwrap();
    let ctx = EvalCtx::new(&p, id, comp, Tick::ZERO);
    let cache = LayerCache::default();
    let mut r = Renderer::new(&p, &NoFootage, Default::default());
    log::set_logger(&Trace).unwrap();
    log::set_max_level(log::LevelFilter::Trace);
    let fresh = r.layer_content(&ctx, &comp.layers[5]).unwrap();
    let take = || EVENTS.with(|events| events.take());
    let uncached = take();
    assert!(uncached.iter().any(|s| s.starts_with("cpu_content_key ") && s.ends_with("outcome=no_cache")));
    assert!(!uncached.iter().any(|s| s.ends_with("outcome=refused")));

    r.cache = Some(&cache);
    r.layer_content(&ctx, &comp.layers[4]).unwrap();
    take();
    let before = cache.stats();
    let actual = r.layer_content(&ctx, &comp.layers[5]).unwrap();
    let events = take();
    let bits = |img: &effectcraft_render::Image| img.data.iter().map(|px| px.map(f32::to_bits)).collect::<Vec<_>>();
    assert_eq!(bits(&actual.img), bits(&fresh.img));
    assert_eq!(cache.stats().misses, before.misses);
    assert!(cache.stats().hits > before.hits);
    let decisions: Vec<_> = events.iter().filter(|s| s.starts_with("cpu_content_key ")).collect();
    assert_eq!(decisions.len(), 2);
    assert!(decisions[0].ends_with("outcome=refused"));
    assert!(decisions[1].ends_with("outcome=direct"));
    assert!(events.iter().any(|s| s.starts_with("cpu_dependency_walk ") && s.ends_with("outcome=refused")));

    // A precomp has no ordinary key but can recover one for a single job.
    r.job = Some(1);
    let outer = p.comp(outer_id).unwrap();
    let ctx = EvalCtx::new(&p, outer_id, outer, Tick::ZERO);
    r.layer_content(&ctx, &outer.layers[0]).unwrap();
    let events = take();
    log::set_max_level(log::LevelFilter::Off);
    assert!(events.iter().any(|s| s.starts_with("cpu_held_walk ") && s.ends_with("outcome=complete")));
    assert!(events.iter().find(|s| s.starts_with("cpu_content_key ")).unwrap().ends_with("outcome=nested"));
}
