//! Original generated artwork. A hidden white matte disappears for one
//! tick between two equal endpoints, exposing the blue backdrop.

use effectcraft_color::BlendMode;
use effectcraft_project::{Keyframe, LayerId, MatteKind, TrackMatte, Value};

use super::*;

fn artwork(kind: MatteKind) -> (Project, ItemId) {
    let mut project = Project::default();
    project.settings.gpu_acceleration = false;
    let mut comp = Comp::new(64, 48, RATE, RATE.tick_of(FRAMES as i64));
    let mut layer = |name, color| {
        let solid = Solid { color, width: 64, height: 48, pixel_aspect: 1.0 };
        let item = project.add_item(name, Default::default(), None, ItemKind::Solid(solid));
        build::layer(&mut project, &comp, name, LayerSource::Solid { item }, (64, 48), None)
    };
    let mut paint = layer("Red", [1.0, 0.0, 0.0]);
    let back = layer("Blue", [0.0, 0.0, 1.0]);
    let mut matte = if kind == MatteKind::Alpha {
        layer("Gate", [1.0; 3])
    } else {
        let mut shape = build::layer(&mut project, &comp, "Gate", LayerSource::Shape, (64, 48), None);
        let ids = &mut build::Ids(&mut project.next_id);
        let contents = shape.props.sub_mut("contents").unwrap();
        contents.children.push(build::shape_rect(ids, [48.0, 32.0], [0.0; 2], 0.0).into());
        contents.children.push(build::shape_fill(ids, [1.0; 4]).into());
        shape
    };
    matte.switches.video = false;
    matte.props.prop_mut("transform/opacity").unwrap().keys =
        [(9, 100.0), (10, 0.0), (11, 100.0)].into_iter().map(|(k, v)| Keyframe::new(RATE.tick_of(k), Value::Scalar(v))).collect();
    paint.track_matte = Some(TrackMatte { layer: matte.id, kind });
    paint.blend_mode = BlendMode::Screen;
    paint.preserve_transparency = true;
    comp.layers.extend([matte, paint, back]);
    let id = project.add_item("Gate test", Default::default(), None, ItemKind::Comp(comp.into()));
    (project, id)
}

#[test]
fn hidden_matte_changes_split_av1_replay_and_survive_backward_seeks() {
    for kind in [MatteKind::Alpha, MatteKind::LumaInverted] {
        let (project, id) = artwork(kind);
        let dir = tempfile::tempdir().unwrap();
        let mut output = OutputModule::for_format(OutputFormat::Av1);
        output.codec.rate_control = RateControlMode::Quality;
        output.keyframe_interval = GROUP;
        output.audio = AudioOutput::Off;
        let settings = RenderSettings::default();
        let export = |name: &str, splice| {
            let path = dir.path().join(name);
            let job = job(&project, id, &settings, &output, path.to_str().unwrap());
            let report = effectcraft_render::passes::block_on(export_with_setup(
                &job,
                &mut |_| true,
                RateReuse::Whole,
                false,
                Default::default(),
                |cx| {
                    cx.exact_holds = true;
                    cx.av1_displays = None;
                    cx.splice_replay = splice;
                },
                |_| {},
            ))
            .unwrap();
            assert_eq!(report.frames, FRAMES);
            let replayed = report.timing.packet_replay.map(|r| r.muxed_frames);
            assert_eq!(replayed, splice.then_some(3 * u64::from(GROUP)));
            path
        };
        let fresh = export("fresh.mp4", false);
        let replay = export("replay.mp4", true);
        assert!(std::fs::read(fresh).unwrap() == std::fs::read(&replay).unwrap());
        let footage = effectcraft_media::probe(&replay).unwrap();
        let pool = MediaPool::new();
        for k in [12, 10, 9, 11, 0, 15, 10] {
            let image = pool.frame_at(&footage, RATE.tick_of(k)).unwrap();
            let pixel = image.data[image.idx(32, 24)];
            assert_eq!(pixel[0] > 0.5, (k == 10) == (kind == MatteKind::LumaInverted), "{kind:?} at {k}: {pixel:?}");
        }
    }
}

#[test]
fn matte_proof_stays_out_of_plane_reuse_and_refuses_untracked_dependencies() {
    let (project, id) = artwork(MatteKind::Alpha);
    let output = OutputModule::for_format(OutputFormat::Av1);
    let settings = RenderSettings::default();
    let classify = |p: &Project| {
        let job = job(p, id, &settings, &output, "matte.mp4");
        let cx = Cx::new(&job);
        let frames = [9, 10, 11];
        assert!(crate::cert::ExactBatch::for_pass(&cx, None, &frames).is_none());
        crate::cert::ExactBatch::for_splice(&cx, &frames).map(|batch| batch.slots)
    };
    let slots = classify(&project).unwrap();
    assert_eq!(slots[0], slots[2]);
    assert_ne!(slots[0], slots[1]);
    let reject = |edit: fn(&mut Comp)| {
        let mut changed = project.clone();
        edit(changed.comp_mut(id).unwrap());
        assert!(classify(&changed).is_none());
    };
    reject(|c| c.layers[1].track_matte.as_mut().unwrap().layer = LayerId(u64::MAX));
    reject(|c| c.layers[1].track_matte.as_mut().unwrap().layer = c.layers[1].id);
    reject(|c| c.layers[0].track_matte = Some(TrackMatte { layer: c.layers[2].id, kind: MatteKind::Luma }));
    reject(|c| c.layers[0].switches.motion_blur = true);
    reject(|c| c.layers[2].switches.adjustment = true);
    reject(|c| c.layers[1].blend_mode = BlendMode::Dissolve);
}

#[test]
fn foreground_equality_cannot_hide_a_rotating_matte_or_a_moving_backdrop() {
    let output = OutputModule::for_format(OutputFormat::Av1);
    let settings = RenderSettings::default();
    for backdrop in [false, true] {
        let (mut project, id) = artwork(MatteKind::Alpha);
        let comp = project.comp_mut(id).unwrap();
        comp.layers[0].props.prop_mut("transform/opacity").unwrap().keys.clear();
        if backdrop {
            comp.layers[2].props.prop_mut("transform/position").unwrap().keys = [(9, 32.0), (10, 96.0), (11, 32.0)]
                .into_iter()
                .map(|(k, x)| Keyframe::new(RATE.tick_of(k), Value::Vec3([x, 24.0, 0.0])))
                .collect();
        } else {
            comp.layers[0].props.prop_mut("transform/rotation").unwrap().keys =
                [(9, 0.0), (10, 90.0), (11, 0.0)].into_iter().map(|(k, r)| Keyframe::new(RATE.tick_of(k), Value::Scalar(r))).collect();
        }
        let job = job(&project, id, &settings, &output, "pose.mp4");
        let cx = Cx::new(&job);
        let batch = crate::cert::ExactBatch::for_splice(&cx, &[9, 10, 11]).unwrap();
        assert_eq!(batch.slots[0], batch.slots[2]);
        assert_ne!(batch.slots[0], batch.slots[1]);
    }
}
