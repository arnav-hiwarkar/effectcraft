use super::*;
use effectcraft_color::Label;
use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
use effectcraft_project::{ItemId, Keyframe, Project, Solid, build};
use effectcraft_time::FrameRate;

// Two panels meet at x=128. The red square travels behind both of them.
// On the optional pulse its top row escapes above the panels at y=15.
fn panels(right: f64, pulse: bool) -> (Project, ItemId) {
    let rate = FrameRate::FPS_25;
    let mut project = Project::default();
    let mut comp = Comp::new(256, 64, rate, rate.tick_of(64));
    for (width, height, x, color) in [(96, 32, 80.0, [0.0, 1.0, 0.0]), (96, 32, right, [0.0, 0.0, 1.0]), (16, 16, 96.0, [1.0, 0.0, 0.0])] {
        let solid = Solid { width, height, color, pixel_aspect: 1.0 };
        let item = project.add_item("Solid", Label::Red, None, ItemKind::Solid(solid));
        let mut layer = build::layer(&mut project, &comp, "Panel", LayerSource::Solid { item }, (width, height), None);
        let position = layer.props.prop_mut("transform/position").unwrap();
        position.value = Value::Vec3([x, 32.0, 0.0]);
        if width == 16 {
            position.keys = (0..64)
                .map(|k| {
                    let y = if pulse && k == 31 { 23.0 } else { 32.0 };
                    Keyframe::new(rate.tick_of(k), Value::Vec3([x + k as f64, y, 0.0]))
                })
                .collect();
        }
        comp.layers.push(layer);
    }
    let id = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    (project, id)
}

fn with_job<T>((project, comp): &(Project, ItemId), inspect: impl FnOnce(&Job<'_>) -> T) -> T {
    inspect(&Job {
        project,
        comp: *comp,
        settings: &RenderSettings::default(),
        output: &OutputModule::for_format(OutputFormat::H264),
        path: "panels.mp4",
        expr: None,
        footage: &effectcraft_render::NoFootage,
        accel: None,
        nested_switches: true,
        sink: None,
        options: crate::JobOptions { strict_footage: true, ..Default::default() },
    })
}

#[test]
fn swept_hold_requires_a_stationary_writer_at_every_pixel() {
    let frames: Vec<_> = (1..64).collect();
    let holds = |scene| with_job(&scene, |job| Certifier::holds_batch(job, 0, &frames));
    assert!(holds(panels(176.0, false)));
    assert!(!holds(panels(177.0, false)), "one uncovered column at the seam");
    assert!(!holds(panels(176.0, true)), "one uncovered row in the middle");
    let (mut project, id) = panels(176.0, false);
    project.comp_mut(id).unwrap().layers[0].props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Vec3([80.0, 32.0, 0.0])), Keyframe::new(FrameRate::FPS_25.tick_of(1), Value::Vec3([81.0, 32.0, 0.0]))];
    assert!(!holds((project, id)), "a moving panel cannot prove its own cover");
}
