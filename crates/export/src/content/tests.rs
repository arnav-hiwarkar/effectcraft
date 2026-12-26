use super::*;
use effectcraft_color::Label;
use effectcraft_project::render_queue::{Channels, CodecProfile, FieldRender, OutputFormat, OutputModule, Pulldown, RenderSettings, TimeSpan};
use effectcraft_project::{Footage, ItemId, Project, build};
use effectcraft_time::FrameRate;

fn job<'a>(project: &'a Project, comp: ItemId, settings: &'a RenderSettings, output: &'a OutputModule) -> Job<'a> {
    Job {
        project,
        comp,
        settings,
        output,
        path: "content",
        expr: None,
        footage: &effectcraft_render::NoFootage,
        accel: None,
        nested_switches: true,
        sink: None,
        options: Default::default(),
    }
}

fn effect(project: &mut Project, layer: &mut Layer, id: &str) {
    let mut group = PropGroup::new(project.alloc(), "effect", "Renamed");
    group.kind = GroupKind::Effect { effect: id.into() };
    layer.props.sub_mut("effects").unwrap().children.push(group.into());
}

#[test]
fn mixed_sources_survive_overlaps_and_shot_clipping() {
    let rate = FrameRate::FPS_25;
    let mut project = Project::default();
    let size = (3840, 2160);
    let mut comp = Comp::new(size.0, size.1, rate, rate.tick_of(18));
    let camera = Footage { has_video: true, width: size.0, height: size.1, ..Default::default() };
    let item = project.add_item("Camera", Label::Red, None, ItemKind::Footage(camera));
    let mut footage = build::layer(&mut project, &comp, "Plate", LayerSource::Footage { item }, size, None);
    footage.in_point = rate.tick_of(4);
    effect(&mut project, &mut footage, "ec.noise.addgrain");
    comp.layers.push(footage);
    for (start, end) in [(2, 8), (6, 10)] {
        let mut title = build::layer(&mut project, &comp, "Caption", LayerSource::Text, size, None);
        title.in_point = rate.tick_of(start);
        title.out_point = rate.tick_of(end);
        comp.layers.push(title);
    }
    let mut ramp = build::layer(&mut project, &comp, "Ramp", LayerSource::Shape, size, None);
    ramp.in_point = rate.tick_of(8);
    effect(&mut project, &mut ramp, "ec.generate.gradientramp");
    comp.layers.push(ramp);
    let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    let mut output = OutputModule::for_format(OutputFormat::Hevc);
    output.codec.profile = CodecProfile::Main10;
    let mut settings = RenderSettings { time_span: TimeSpan::Custom { start: rate.tick_of(2), end: rate.tick_of(14) }, ..Default::default() };
    let timeline = Timeline::compile(&job(&project, id, &settings, &output)).unwrap();
    assert!(timeline.at(0).unwrap().screen_only());
    assert!(!timeline.at(2).unwrap().screen_only());
    assert_eq!(timeline.segments()[1].frames, 2..6);
    let shot = timeline.coverage(1..10).unwrap();
    assert_eq!(shot.frames_with(Class::Text), 7);
    assert_eq!(shot.frames_with(Class::Footage), 8);
    assert_eq!(shot.frames_with(Class::Noise), 8);
    assert_eq!(shot.frames_with(Class::Gradient), 4);
    assert!(timeline.at(12).is_none());
    assert!(timeline.coverage(4..13).is_none());
    assert!(timeline.coverage(3..3).is_none());

    settings.effects = EffectsMode::AllOff;
    let clean = Timeline::compile(&job(&project, id, &settings, &output)).unwrap().coverage(1..10).unwrap();
    assert_eq!(clean.frames_with(Class::Noise) + clean.frames_with(Class::Gradient), 0);
    assert_eq!(clean.frames_with(Class::Footage), shot.frames_with(Class::Footage));
}

#[test]
fn each_field_counts_even_if_a_title_is_absent_from_the_other() {
    let rate = FrameRate::FPS_25;
    let mut project = Project::default();
    let mut comp = Comp::new(321, 181, rate, rate.tick_of(22));
    let mut title = build::layer(&mut project, &comp, "Title", LayerSource::Text, (321, 181), None);
    title.in_point = Tick(rate.tick_of(5).0 / 2);
    title.out_point = rate.tick_of(7);
    comp.layers.push(title);
    let id = project.add_item("Odd", Label::Red, None, ItemKind::Comp(comp.into()));
    let comp = project.comp(id).unwrap();
    let mut output = OutputModule::for_format(OutputFormat::WebM);
    output.channels = Channels::Rgba;
    for pulldown in Pulldown::ALL {
        for field_render in [FieldRender::UpperFirst, FieldRender::LowerFirst] {
            let settings = RenderSettings { field_render, pulldown, ..Default::default() };
            let timeline = Timeline::compile(&job(&project, id, &settings, &output)).unwrap();
            let frames = settings.frame_count(comp);
            let mut count = 0;
            for i in 0..frames {
                let FrameSample::Fields { first, second, .. } = settings.sample(comp, i) else { panic!() };
                let active = comp.layers[0].is_active_at(first) || comp.layers[0].is_active_at(second);
                count += u64::from(active);
                assert_eq!(timeline.at(i).unwrap().contains(Class::Text), active);
            }
            assert_eq!(timeline.coverage(0..frames).unwrap().frames_with(Class::Text), count);
        }
    }
}

#[test]
fn precomp_graphics_follow_parent_trim_and_decline_retiming() {
    let rate = FrameRate::FPS_25;
    let mut project = Project::default();
    let size = (320, 180);
    let mut child = Comp::new(size.0, size.1, rate, rate.tick_of(10));
    let mut shape = build::layer(&mut project, &child, "Card", LayerSource::Shape, size, None);
    let stroke = PropGroup::new(project.alloc(), "gstroke", "Renamed");
    let folder = PropGroup::new(project.alloc(), "group", "Lines").with(stroke);
    shape.props.sub_mut("contents").unwrap().children.push(folder.into());
    shape.in_point = rate.tick_of(2);
    child.layers.push(shape);
    let mut guide = build::layer(&mut project, &child, "Guide", LayerSource::Text, size, None);
    guide.switches.guide = true;
    child.layers.push(guide);
    let item = project.add_item("Child", Label::Red, None, ItemKind::Comp(child.into()));
    let mut parent = Comp::new(size.0, size.1, rate, rate.tick_of(20));
    let mut layer = build::layer(&mut project, &parent, "Insert", LayerSource::Comp { item }, size, None);
    layer.start_time = rate.tick_of(4);
    layer.in_point = rate.tick_of(4);
    layer.out_point = rate.tick_of(9);
    parent.layers.push(layer);
    let id = project.add_item("Parent", Label::Red, None, ItemKind::Comp(parent.into()));
    let output = OutputModule::for_format(OutputFormat::Hevc);
    let settings = RenderSettings { guide_layers: CurrentOrOff::Current, ..Default::default() };
    let timeline = Timeline::compile(&job(&project, id, &settings, &output)).unwrap();
    assert_eq!(timeline.segments()[1].frames, 6..9);
    assert!(timeline.at(7).unwrap().contains(Class::Gradient));
    assert_eq!(timeline.coverage(0..20).unwrap().frames_with(Class::Text), 0);
    project.comp_mut(id).unwrap().layers[0].stretch = -100.0;
    let retimed = Timeline::compile(&job(&project, id, &settings, &output)).unwrap();
    assert!(retimed.at(7).unwrap().contains(Class::Unknown));
    assert!(!retimed.at(7).unwrap().screen_only());
    assert!(retimed.at(9).unwrap().screen_only());
}

#[test]
fn selected_proxy_replaces_child_labels_and_cancellation_returns_no_advice() {
    use effectcraft_project::Proxy;
    use effectcraft_project::render_queue::ProxyUse;
    use std::sync::atomic::AtomicBool;

    let rate = FrameRate::FPS_25;
    let mut project = Project::default();
    let size = (1920, 1080);
    let mut child = Comp::new(size.0, size.1, rate, rate.tick_of(10));
    let title = build::layer(&mut project, &child, "Title", LayerSource::Text, size, None);
    child.layers.push(title);
    let item = project.add_item("Child", Label::Red, None, ItemKind::Comp(child.into()));
    let footage = Footage { has_video: true, width: 320, height: 180, ..Default::default() };
    project.item_mut(item).unwrap().proxy = Some(Box::new(Proxy { footage, enabled: false }));
    let mut parent = Comp::new(size.0, size.1, rate, rate.tick_of(10));
    let layer = build::layer(&mut project, &parent, "Insert", LayerSource::Comp { item }, size, None);
    parent.layers.push(layer);
    let id = project.add_item("Parent", Label::Red, None, ItemKind::Comp(parent.into()));
    let output = OutputModule::for_format(OutputFormat::Av1);
    let mut settings = RenderSettings { proxy_use: ProxyUse::CurrentSettings, ..Default::default() };
    let original = Timeline::compile(&job(&project, id, &settings, &output)).unwrap();
    assert!(original.at(0).unwrap().contains(Class::Text));
    settings.proxy_use = ProxyUse::UseCompOnly;
    let stop = AtomicBool::new(false);
    let mut source = job(&project, id, &settings, &output);
    source.options.stop = Some(&stop);
    let proxy = Timeline::compile(&source).unwrap().at(0).unwrap();
    assert!(proxy.contains(Class::Footage));
    assert!(!proxy.contains(Class::Text));
    stop.store(true, Ordering::Relaxed);
    assert!(Timeline::compile(&source).is_none());
}
