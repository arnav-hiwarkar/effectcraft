use effectcraft_color::Label;
use effectcraft_project::render_queue::{AlphaMode, Channels, OutputFormat, OutputModule, ProResProfile, RenderSettings};
use effectcraft_project::{BitDepth, ColorSpace, Comp, ItemId, ItemKind, LayerSource, Project, Solid, Value, build};
use effectcraft_render::NoFootage;
use effectcraft_time::{FrameRate, Tick};

use super::key::Keys;
use crate::{Cx, Job, JobOptions};

#[derive(Clone)]
struct Scene {
    project: Project,
    comp: ItemId,
    solid: ItemId,
    settings: RenderSettings,
    output: OutputModule,
    size: (u32, u32),
    build: [u8; 32],
    nested: bool,
}

impl Scene {
    fn new() -> Self {
        let mut project = Project::default();
        let rate = FrameRate::new(24, 1);
        let mut comp = Comp::new(64, 32, rate, rate.tick_of(7));
        let solid = project.add_item("Card", Label::Red, None, ItemKind::Solid(Solid { color: [1., 0., 0.], width: 32, height: 32, pixel_aspect: 1. }));
        let mut card = build::layer(&mut project, &comp, "Card", LayerSource::Solid { item: solid }, (32, 32), None);
        card.in_point = rate.tick_of(3);
        comp.layers.push(card);
        let comp = project.add_item("Test", Label::Red, None, ItemKind::Comp(comp.into()));
        Self {
            project,
            comp,
            solid,
            settings: RenderSettings::default(),
            output: OutputModule::for_format(OutputFormat::ProRes),
            size: (64, 32),
            build: [1; 32],
            nested: true,
        }
    }

    fn job<'a>(&'a self, path: &'a str) -> Job<'a> {
        Job {
            project: &self.project,
            comp: self.comp,
            output: &self.output,
            settings: &self.settings,
            path,
            footage: &NoFootage,
            expr: None,
            accel: None,
            nested_switches: self.nested,
            sink: None,
            options: JobOptions { strict_footage: true, ..Default::default() },
        }
    }

    fn keys(&self) -> Keys {
        let job = self.job("out.mov");
        let cx = Cx::new(&job);
        Keys::new(&cx, cx.comp().unwrap(), self.size, self.build).unwrap()
    }
}

#[test]
fn config_and_all_four_channels_key_the_sample() {
    let base = Scene::new();
    let bytes = [1, 2, 3, 4];
    let key = base.keys().pixels(&bytes);
    assert_eq!(key, base.keys().pixels(&bytes));
    for i in 0..4 {
        let mut changed = bytes;
        changed[i] += 1;
        assert_ne!(key, base.keys().pixels(&changed));
    }
    let edits: &[fn(&mut Scene)] = &[
        |s| s.size.0 += 2,
        |s| s.size.1 += 2,
        |s| s.settings.resolution = 0.5,
        |s| s.settings.frame_rate = Some(FrameRate::new(24000, 1001)),
        |s| s.output.format = OutputFormat::H264,
        |s| s.output.bitrate_kbps += 1,
        |s| s.output.keyframe_interval += 1,
        |s| s.output.codec.quality -= 1,
        |s| s.output.codec.level = Some(42),
        |s| s.output.prores_profile = ProResProfile::Proxy,
        |s| s.output.channels = Channels::Alpha,
        |s| s.output.alpha_mode = AlphaMode::Premultiplied,
        |s| s.project.settings.working_space = Some(ColorSpace::Rec2020),
        |s| s.project.settings.output_space = Some(ColorSpace::DisplayP3),
        |s| s.project.settings.bit_depth = BitDepth::Bpc16,
        |s| s.build[0] += 1,
        |s| s.nested = false,
    ];
    for (i, edit) in edits.iter().enumerate() {
        let mut changed = base.clone();
        edit(&mut changed);
        assert_ne!(key, changed.keys().pixels(&bytes), "edit {i}");
    }
}

#[test]
fn source_and_animation_edits_invalidate_only_the_active_span() {
    let base = Scene::new();
    let early = Tick::ZERO;
    let late = FrameRate::new(24, 1).tick_of(3);
    let key = |s: &Scene, t| s.keys().before_render(t).unwrap();
    assert_ne!(key(&base, late), key(&base, Tick(late.0 + 1)));
    let mut changed = base.clone();
    if let ItemKind::Solid(solid) = &mut changed.project.item_mut(changed.solid).unwrap().kind {
        solid.color[0] = 0.;
    }
    let mut moved = base.clone();
    moved.project.comp_mut(moved.comp).unwrap().layers[0].props.prop_mut("transform/position").unwrap().value = Value::Vec3([1., 2., 0.]);
    for edit in [&changed, &moved] {
        assert_eq!(key(&base, early), key(edit, early));
        assert_ne!(key(&base, late), key(edit, late));
    }
    let mut external = base.clone();
    external.project.comp_mut(external.comp).unwrap().layers[0].source = LayerSource::Text;
    assert!(external.keys().before_render(late).is_none());
    let mut invalid = base.clone();
    invalid.project.comp_mut(invalid.comp).unwrap().background[0] = f32::NAN;
    assert!(invalid.keys().before_render(late).is_none());
}
