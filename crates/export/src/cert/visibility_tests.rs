use super::*;
use effectcraft_color::Label;
use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
use effectcraft_project::{ItemId, Keyframe, Project, Solid, build};
use effectcraft_time::FrameRate;

// Two panels meet at x=128. The red square travels behind both of them.
// On the optional pulse its top row escapes above the panels at y=15.
pub(crate) fn panels(right: f64, pulse: bool) -> (Project, ItemId) {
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
    let holds = |scene| with_job(&scene, |job| Certifier::holds_batch(&crate::Cx::new(job), 0, &frames));
    assert!(holds(panels(176.0, false)));
    assert!(!holds(panels(177.0, false)), "one uncovered column at the seam");
    assert!(!holds(panels(176.0, true)), "one uncovered row in the middle");
    let (mut project, id) = panels(176.0, false);
    project.comp_mut(id).unwrap().layers[0].props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Vec3([80.0, 32.0, 0.0])), Keyframe::new(FrameRate::FPS_25.tick_of(1), Value::Vec3([81.0, 32.0, 0.0]))];
    assert!(!holds((project, id)), "a moving panel cannot prove its own cover");
}

#[test]
fn exact_classes_share_both_sides_of_a_one_row_reveal() {
    with_job(&panels(176.0, true), |job| {
        let frames: Vec<_> = (0..64).collect();
        let batch = ExactBatch::new(job, None, &frames).unwrap();
        assert_eq!(batch.draw, [0, 31]);
        let cx = crate::Cx::new(job);
        let mut renderer = cx.renderer_on(crate::JobRenderer::Cpu);
        renderer.cache = None;
        let comp = cx.comp().unwrap();
        let draw = |k| renderer.comp_frame_cpu(job.comp, FrameRate::FPS_25.tick_of(k as i64)).to_rgba8_over(comp.background);
        let pictures: Vec<_> = batch.draw.iter().copied().map(draw).collect();
        assert_ne!(pictures[0], pictures[1]);
        for (&k, &slot) in frames.iter().zip(&batch.slots) {
            assert_eq!(draw(k), pictures[slot], "sample {k}");
        }
        let carried = ExactBatch::new(job, Some(63), &[31, 2, 30, 32]).unwrap();
        assert_eq!(carried.draw, [31]);
        assert_eq!(carried.slots, [1, 0, 0, 0]);
    });
}

#[test]
fn fractional_or_translucent_panels_do_not_hide_positions() {
    let split = |scene| {
        with_job(&scene, |job| {
            let batch = ExactBatch::new(job, None, &[0, 32]).unwrap();
            assert_ne!(batch.slots[0], batch.slots[1]);
        });
    };
    split(panels(176.5, false));
    split(panels(177.0, false));
    let (mut project, id) = panels(176.0, false);
    project.comp_mut(id).unwrap().layers[1].props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(50.0);
    split((project, id));
}

#[test]
fn zero_opacity_hides_motion_only_until_the_layer_returns() {
    let (mut project, id) = panels(177.0, false);
    project.comp_mut(id).unwrap().layers[2].props.prop_mut("transform/opacity").unwrap().keys = [(0, 0.0), (32, 100.0), (63, 0.0)]
        .into_iter()
        .map(|(k, alpha)| Keyframe::new(FrameRate::FPS_25.tick_of(k), Value::Scalar(alpha)))
        .collect();
    with_job(&(project, id), |job| {
        let batch = ExactBatch::new(job, None, &[0, 32, 63]).unwrap();
        assert_eq!(batch.slots[0], batch.slots[2]);
        assert_ne!(batch.slots[0], batch.slots[1]);
    });
}
