use super::setup;
use crate::eval::EvalCtx;
use crate::{FootageSource, Image, LayerCache, RenderOpts, Renderer};
use effectcraft_color::Label;
use effectcraft_project::{Footage, FootageKind, ItemId, ItemKind, LayerSource, Proxy, build, render_queue::ProxyUse};
use effectcraft_time::Tick;
use std::sync::Arc;

/// A source and its proxy deliberately have different pixels.
struct Pictures;
impl FootageSource for Pictures {
    fn frame(&self, _: ItemId, footage: &Footage, _: Tick) -> Option<Arc<Image>> {
        let color = if footage.path == "proxy" { [0.0, 1.0, 0.0, 1.0] } else { [1.0, 0.0, 0.0, 1.0] };
        Some(Arc::new(Image::filled(16, 16, color)))
    }
}

/// A queue run reuses its layer cache across jobs with different Proxy Use settings.
/// Time effects read layer_input, which must never serve another job's source pixels.
#[test]
fn shared_layer_cache_separates_proxy_use() {
    let (mut p, cid, comp) = setup();
    let footage = Footage { path: "original".into(), kind: FootageKind::Still, width: 16, height: 16, has_video: true, ..Default::default() };
    let item = p.add_item("Footage", Label::Red, None, ItemKind::Footage(footage.clone()));
    p.item_mut(item).unwrap().proxy = Some(Box::new(Proxy { footage: Footage { path: "proxy".into(), ..footage }, enabled: false }));
    let layer = build::layer(&mut p, &comp, "Footage", LayerSource::Footage { item }, (16, 16), None);
    p.comp_mut(cid).unwrap().layers.push(layer);
    for enabled in [false, true] {
        p.item_mut(item).unwrap().proxy.as_mut().unwrap().enabled = enabled;
        let cache = LayerCache::default();
        let ctx = EvalCtx::new(&p, cid, p.comp(cid).unwrap(), Tick::ZERO);
        let layer = &ctx.comp.layers[0];
        for proxy in [ProxyUse::UseAll, ProxyUse::UseNone, ProxyUse::CurrentSettings, ProxyUse::UseCompOnly, ProxyUse::UseAll] {
            let mut r = Renderer::new(&p, &Pictures, RenderOpts { proxy, ..Default::default() });
            let input = r.layer_input(&ctx, layer, 0).unwrap();
            let content = r.content_buf(&ctx, layer).unwrap();
            r.cache = Some(&cache);
            assert_eq!(r.layer_input(&ctx, layer, 0).unwrap().img.data, input.img.data, "{proxy:?}, enabled={enabled}");
            assert_eq!(r.content_buf(&ctx, layer).unwrap().img.data, content.img.data, "{proxy:?}, enabled={enabled}");
            let hits = cache.stats().hits;
            r.layer_input(&ctx, layer, 0).unwrap();
            assert!(cache.stats().hits > hits, "unchanged proxy settings still reuse inputs");
        }
    }
}

/// A Set Matte owner can survive across project revisions. The hidden precomp's
/// template and the instance's replacement ID stay fixed throughout these edits.
#[test]
fn nested_matte_tracks_replacement_media_edits() {
    use effectcraft_project::essential::{self, EgControl, EgKind, EssentialGraphics};
    use effectcraft_project::{Comp, Project, Value};
    use effectcraft_time::FrameRate;

    let mut p = Project::default();
    let mut inner = Comp::new(16, 16, FrameRate::FPS_30, Tick::from_seconds_f64(1.0));
    let mut outer = inner.clone();
    let footage = Footage { path: "original".into(), kind: FootageKind::Still, width: 16, height: 16, has_video: true, ..Default::default() };
    let original = p.add_item("Original", Label::Red, None, ItemKind::Footage(footage.clone()));
    let selected = p.add_item("Selected", Label::Red, None, ItemKind::Footage(Footage { path: "selected".into(), ..footage.clone() }));
    p.item_mut(selected).unwrap().proxy = Some(Box::new(Proxy { footage: Footage { path: "proxy".into(), ..footage.clone() }, enabled: false }));
    let slot = build::layer(&mut p, &inner, "Slot", LayerSource::Footage { item: original }, (16, 16), None);
    let control = p.alloc();
    inner.essential = Some(EssentialGraphics {
        controls: vec![EgControl { id: control, name: "Media".into(), kind: EgKind::Media { layer: slot.id }, as_type: None }],
        ..Default::default()
    });
    inner.layers.push(slot);
    let item = p.add_item("Template", Label::Red, None, ItemKind::Comp(inner.into()));
    let mut matte = build::layer(&mut p, &outer, "Matte", LayerSource::Comp { item }, (16, 16), None);
    matte.switches.video = false;
    let mut owner = super::solid(&mut p, &outer, [1.0; 3], 16, 16);
    super::add_effect(
        &mut p,
        &mut owner,
        "ec.channel.setmatte",
        [16.0, 16.0],
        &[("takeMatteFromLayer", Value::Layer(Some(matte.id.0))), ("takeMatteFrom", Value::Enum(0))],
    );
    outer.layers = vec![owner, matte].into();
    let cid = p.add_item("Outer", Label::Red, None, ItemKind::Comp(outer.into()));
    essential::sync_project(&Project::default(), &mut p);
    let template = p.clone();
    let group = p.comp_mut(cid).unwrap().layers[1].props.sub_mut(essential::GROUP).unwrap();
    group.prop_mut(&essential::match_id(control)).unwrap().value = Value::Scalar(selected.0 as f64);
    essential::sync_project(&template, &mut p);

    let render = |project: &Project, cache: Option<&LayerCache>| {
        let mut r = Renderer::new(project, &Pictures, RenderOpts { proxy: ProxyUse::CurrentSettings, ..Default::default() });
        r.cache = cache;
        r.comp_frame(cid, Tick::ZERO).data
    };
    let before = render(&p, None);
    let mut unrelated = p.clone();
    unrelated.add_item("Unused", Label::Red, None, ItemKind::Footage(footage));
    for edit in ["proxy", "path"] {
        let cache = LayerCache::default();
        assert!(render(&p, Some(&cache)) == before);
        let mut changed = p.clone();
        let replacement = changed.item_mut(selected).unwrap();
        if edit == "proxy" {
            replacement.proxy.as_mut().unwrap().enabled = true;
        } else {
            let ItemKind::Footage(f) = &mut replacement.kind else { panic!("expected footage for proxy replacement") };
            f.path = "proxy".into();
        }
        let cold = render(&changed, None);
        assert!(cold != before, "{edit} must change the matte");
        assert!(render(&changed, Some(&cache)) == cold, "stale nested replacement after {edit}");
        for (revision, expected) in [(&changed, &cold), (&p, &before), (&unrelated, &before)] {
            let stats = cache.stats();
            assert!(&render(revision, Some(&cache)) == expected);
            assert!(cache.stats().hits > stats.hits, "repeat, undo and unrelated edits should hit after {edit}");
        }
    }
}
