//! Exercise the same trace consumed by the PNG census, including a refusal with no lookup.
use effectcraft_color::Label;
use effectcraft_keyframe::{ShapePath, Value};
use effectcraft_project::build::{self, Ids};
use effectcraft_project::{Comp, ItemKind, LayerSource, MaskMode, Project, Solid};
use effectcraft_render::{Backend, EvalCtx, LayerCache, NoFootage, RenderOpts, Renderer, disk_cache::DiskCache};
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

fn start_trace() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        log::set_logger(&Trace).unwrap();
        log::set_max_level(log::LevelFilter::Trace);
    });
    EVENTS.with(|events| events.take());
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
    start_trace();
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
    assert!(events.iter().any(|s| s.starts_with("cpu_held_walk ") && s.ends_with("outcome=complete")));
    assert!(events.iter().find(|s| s.starts_with("cpu_content_key ")).unwrap().ends_with("outcome=nested"));
}

#[test]
fn warm_layer_hits_bypass_cpu_sharpen_even_after_headless_fallback() {
    start_trace();
    for id in ["ec.blur.sharpen", "ec.blur.unsharp"] {
        let mut p = Project::default();
        let mut comp = Comp::new(32, 32, FrameRate::FPS_30, Tick::from_seconds_f64(1.0));
        let solid = Solid { color: [0.2, 0.4, 0.6], width: 32, height: 32, pixel_aspect: 1.0 };
        let item = p.add_item("Card", Label::Red, None, ItemKind::Solid(solid));
        let mut layer = build::layer(&mut p, &comp, "Card", LayerSource::Solid { item }, (32, 32), None);
        let mut ids = Ids(&mut p.next_id);
        let mask = build::mask(&mut ids, "Inset", ShapePath::rect([16.0, 16.0], 18.0, 20.0), MaskMode::Add, [255, 0, 0]);
        layer.props.sub_mut("masks").unwrap().children.push(mask.into());
        let spec = effectcraft_effects::find(id).unwrap();
        let mut effect = effectcraft_effects::instantiate(spec, &mut ids, spec.name, [32.0, 32.0]);
        effect.prop_mut("amount").unwrap().value = Value::Scalar(75.0);
        layer.props.sub_mut("effects").unwrap().children.push(effect.into());
        comp.layers.push(layer);
        let item = p.add_item("Comp", Label::Red, None, ItemKind::Comp(comp.into()));
        let mut reference = None;
        let callback = format!("cpu_effect id={id}");
        for backend in [RenderOpts::default().backend, Backend::Auto, Backend::Gpu] {
            let dir = tempfile::tempdir().unwrap();
            let disk = DiskCache::open(dir.path(), 1 << 20).unwrap();
            // Admit even this tiny layer without relying on render speed.
            disk.set_min_layer_ms(0);
            let cache = LayerCache::default();
            let reopened = LayerCache::default();
            for (stage, layers) in [("cold", &cache), ("ram", &cache), ("disk", &reopened)] {
                layers.set_disk(Some(disk.clone()));
                let mut r = Renderer::new(&p, &NoFootage, RenderOpts { backend, ..Default::default() });
                r.cache = Some(layers);
                assert!(r.accel.is_none());
                let before = (layers.stats().hits, disk.stats().hits);
                let frame = r.comp_frame(item, Tick::ZERO);
                disk.flush();
                let ram_hits = layers.stats().hits - before.0;
                let disk_hits = disk.stats().hits - before.1;
                let events = EVENTS.with(|events| events.take());
                let calls = events.iter().filter(|e| **e == callback).count();
                let fallback = events.iter().filter(|e| e.ends_with("outcome=no_accelerator")).count();
                eprintln!("{id} {backend:?} {stage} no_accelerator={fallback} ram={ram_hits} disk={disk_hits} cpu_calls={calls}");
                assert_eq!(fallback, usize::from(backend != Backend::Cpu));
                assert_eq!(ram_hits > 0, stage == "ram");
                assert_eq!(disk_hits > 0, stage == "disk");
                assert_eq!(calls, usize::from(stage == "cold"));
                let bits = frame.data.iter().map(|px| px.map(f32::to_bits)).collect::<Vec<_>>();
                assert_eq!(&bits, reference.get_or_insert_with(|| bits.clone()));
            }
        }
    }
}
