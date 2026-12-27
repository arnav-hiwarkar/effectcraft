//! Shared CPU export scenes. Procedural scenes are original, MIT OR Apache-2.0.
//! The intro is the repository's own demo, with its existing attribution.
#[path = "../../../crates/engine/src/home/demo.rs"]
mod demo;

use effectcraft_color::{BlendMode, Label};
use effectcraft_keyframe::{Keyframe, TextDoc, Value};
use effectcraft_project::build::{self, Ids};
use effectcraft_project::{Comp, Footage, FootageKind, ItemId, ItemKind, Layer, LayerSource, MatteKind, Project, Solid, TrackMatte};
use effectcraft_time::{FrameRate, Tick};

pub(super) const RATE: FrameRate = FrameRate::FPS_30;

fn solid(p: &mut Project, c: &Comp, (width, height): (u32, u32), color: [f32; 3]) -> Layer {
    let item = p.add_item("Paint", Label::Red, None, ItemKind::Solid(Solid { width, height, color, pixel_aspect: 1.0 }));
    build::layer(p, c, "Paint", LayerSource::Solid { item }, (width, height), None)
}

fn motion(l: &mut Layer, x: f64, y: f64) {
    l.props.prop_mut("transform/position").unwrap().keys = vec![
        Keyframe::new(Tick::ZERO, Value::Vec3([x, y, 0.0])),
        Keyframe::new(RATE.tick_of(60), Value::Vec3([x + 150.0, y + 20.0, 0.0])),
    ];
}

fn effect(p: &mut Project, l: &mut Layer, id: &str, param: &str, value: f64, (w, h): (u32, u32)) {
    let spec = effectcraft_effects::find(id).unwrap();
    let mut fx = effectcraft_effects::instantiate(spec, &mut Ids(&mut p.next_id), spec.name, [w as f64, h as f64]);
    fx.prop_mut(param).unwrap().value = Value::Scalar(value);
    l.props.sub_mut("effects").unwrap().children.push(fx.into());
}

pub(super) fn scene(name: &str, size: (u32, u32)) -> (Project, ItemId) {
    let demo_name = match name {
        "demo" => Some(demo::MAIN_COMP),
        "demo-lower" => Some("Lower Third"),
        "demo-3d" => Some(demo::SHOWCASE_3D),
        _ => None,
    };
    if let Some(target) = demo_name {
        let p = demo::demo_project();
        let id = p.items.values().find(|i| i.name == target && p.comp(i.id).is_some()).expect("missing demo composition").id;
        return (p, id);
    }
    let mut p = Project::default();
    let (w, h) = size;
    let census = matches!(name, "corners" | "scroll" | "scroll-odd" | "scroll-half" | "dense");
    let mut c = Comp::new(w, h, RATE, RATE.tick_of(if census { 312 } else { 90 }));
    c.enable_motion_blur = matches!(name, "matte-blur" | "motion-blur");
    let background = solid(&mut p, &c, size, [0.2, 0.25, 0.3]);
    match name {
        "title" => {
            let mut l = build::layer(&mut p, &c, "Title", LayerSource::Text, size, None);
            let doc = TextDoc { text: "Northern Lights".into(), size: 52.0, ..Default::default() };
            l.props.prop_mut("text/sourceText").unwrap().value = Value::Text(Box::new(doc));
            motion(&mut l, 45.0, h as f64 * 0.5);
            c.layers.push(l);
        }
        "corners" => {
            for (left, half_period, color) in [(true, 8, [1.0, 0.0, 0.0]), (false, 10, [0.0, 1.0, 0.0])] {
                let mut l = solid(&mut p, &c, (32, 32), color);
                let y = if left { 20.0 } else { h as f64 - 20.0 };
                l.props.prop_mut("transform/position").unwrap().keys = (0..=320)
                    .step_by(half_period)
                    .enumerate()
                    .map(|(i, frame)| {
                        let inset = 20.0 + (i % 2 * half_period * 2) as f64;
                        let x = if left { inset } else { w as f64 - inset };
                        Keyframe::new(RATE.tick_of(frame), Value::Vec3([x, y, 0.0]))
                    })
                    .collect();
                c.layers.push(l);
            }
        }
        "scroll" | "scroll-odd" | "scroll-half" => {
            let step = match name {
                "scroll-odd" => 3.0,
                "scroll-half" => 2.5,
                _ => 2.0,
            };
            // Extra rows at both ends keep sampling away from the transparent edge.
            let height = h + 944;
            let source = Footage {
                path: "texture.png".into(),
                kind: FootageKind::Still,
                has_video: true,
                width: w,
                height,
                duration: c.duration,
                frame_rate: RATE,
                ..Default::default()
            };
            let item = p.add_item("Texture", Label::Aqua, None, ItemKind::Footage(source));
            let mut l = build::layer(&mut p, &c, "Texture", LayerSource::Footage { item }, (w, height), None);
            l.props.prop_mut("transform/position").unwrap().keys = [0, 312].map(|frame| {
                let y = height as f64 / 2.0 - 4.0 - step * frame as f64;
                Keyframe::new(RATE.tick_of(frame), Value::Vec3([w as f64 / 2.0, y, 0.0]))
            }).into();
            c.layers.push(l);
        }
        "footage" | "dense" => {
            let f = Footage {
                path: "synthetic.mp4".into(),
                kind: FootageKind::Video,
                has_video: true,
                width: w,
                height: h,
                duration: c.duration,
                frame_rate: RATE,
                ..Default::default()
            };
            let item = p.add_item("Generated", Label::Aqua, None, ItemKind::Footage(f));
            c.layers.push(build::layer(&mut p, &c, "Generated", LayerSource::Footage { item }, size, None));
        }
        "pre-covered" | "pre-reveal" | "pre-translucent" | "pre-panels" | "pre-seam" => {
            // The foreground keeps the export moving while the middle
            // panel controls demand for a static, expensive nested layer.
            let mut marker = solid(&mut p, &c, (34, 18), [0.9, 0.1, 0.2]);
            motion(&mut marker, w as f64 / 4.0, h as f64 / 3.0);
            c.layers.push(marker);
            if matches!(name, "pre-panels" | "pre-seam") {
                let split = w / 2;
                let right = split + u32::from(name == "pre-seam");
                for (start, width, color) in [(0, split, [0.1, 0.2, 0.4]), (right, w - split, [0.3, 0.4, 0.1])] {
                    let mut panel = solid(&mut p, &c, (width, h), color);
                    let x = f64::from(start) + f64::from(width) / 2.0;
                    panel.props.prop_mut("transform/position").unwrap().value = Value::Vec3([x, f64::from(h) / 2.0, 0.0]);
                    c.layers.push(panel);
                }
            } else {
                let mut panel = solid(&mut p, &c, size, [0.1, 0.2, 0.4]);
                if name == "pre-reveal" {
                    panel.out_point = RATE.tick_of(15);
                } else if name == "pre-translucent" {
                    panel.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(75.0);
                }
                c.layers.push(panel);
            }
            let mut nested = Comp::new(w, h, RATE, c.duration);
            let mut paint = solid(&mut p, &nested, size, [0.8, 0.3, 0.1]);
            effect(&mut p, &mut paint, "ec.blur.gaussian", "blurriness", 22.0, size);
            nested.layers.push(paint);
            let item = p.add_item("Underlay", Label::Red, None, ItemKind::Comp(nested.into()));
            c.layers.push(build::layer(&mut p, &c, "Underlay", LayerSource::Comp { item }, size, None));
        }
        "pre-blur" | "pre-echo" => {
            for i in 0..5 {
                let mut nested = Comp::new(w, h, RATE, c.duration);
                let mut dot = solid(&mut p, &nested, (60, 60), [0.7, 0.12, 0.4]);
                motion(&mut dot, (i + 1) as f64 * w as f64 / 7.0, (i + 1) as f64 * h as f64 / 7.0);
                nested.layers.push(dot);
                let item = p.add_item("Sparse", Label::Red, None, ItemKind::Comp(nested.into()));
                let mut l = build::layer(&mut p, &c, "Sparse", LayerSource::Comp { item }, size, None);
                if name == "pre-blur" {
                    effect(&mut p, &mut l, "ec.blur.gaussian", "blurriness", 14.0, size);
                } else {
                    effect(&mut p, &mut l, "ec.time.echo", "numberOfEchoes", 8.0, size);
                }
                c.layers.push(l);
            }
        }
        "graded-cover" | "graded-patch" => {
            // Same two full-size pointwise adjustments. A still opaque
            // panel hides the moving patch in only the first control.
            for white in [0.72, 0.84] {
                let mut grade = solid(&mut p, &c, size, [1.0; 3]);
                grade.switches.adjustment = true;
                effect(&mut p, &mut grade, "ec.color.levels", "outWhite", white, size);
                c.layers.push(grade);
            }
            if name == "graded-cover" {
                c.layers.push(solid(&mut p, &c, size, [0.1, 0.5, 0.3]));
            }
            let mut patch = solid(&mut p, &c, (120, 90), [0.9, 0.3, 0.1]);
            motion(&mut patch, w as f64 / 3.0, h as f64 / 2.0);
            c.layers.push(patch);
        }
        "hidden" | "exposed" => {
            if name == "hidden" {
                c.layers.push(solid(&mut p, &c, size, [0.1, 0.5, 0.3]));
            }
            for i in 0..20 {
                let mut l = solid(&mut p, &c, size, [i as f32 / 20.0, 0.3, 0.3]);
                effect(&mut p, &mut l, "ec.blur.gaussian", "blurriness", 8.0 + i as f64, size);
                motion(&mut l, w as f64 / 2.0, h as f64 / 2.0);
                c.layers.push(l);
            }
        }
        "cards" | "moving" | "matte" | "matte-screen" | "matte-blur" | "motion-blur" | "adjust" | "alpha" => {
            for i in 0..40 {
                let x = (100 + i % 10 * 160) as f64 * w as f64 / 1920.0;
                let y = (120 + i / 10 * 200) as f64 * h as f64 / 1080.0;
                let mut l = solid(&mut p, &c, (120, 90), [(i % 5) as f32 / 5.0, (i % 7) as f32 / 7.0, (i % 3) as f32 / 3.0]);
                if name == "cards" && i > 0 {
                    l.props.prop_mut("transform/position").unwrap().value = Value::Vec3([x, y, 0.0]);
                } else {
                    motion(&mut l, x, y);
                }
                l.switches.motion_blur = c.enable_motion_blur;
                if name.starts_with("matte") {
                    let mut mask = solid(&mut p, &c, (80, 60), [1.0; 3]);
                    mask.switches.video = false;
                    mask.props.prop_mut("transform/position").unwrap().value = Value::Vec3([x + 40.0, y, 0.0]);
                    l.track_matte = Some(TrackMatte { layer: mask.id, kind: MatteKind::Alpha });
                    if name == "matte-screen" {
                        l.blend_mode = BlendMode::Screen;
                    }
                    c.layers.push(mask);
                }
                if name == "adjust" && i % 8 == 0 {
                    l.switches.adjustment = true;
                    effect(&mut p, &mut l, "ec.color.levels", "outWhite", 0.7, (120, 90));
                }
                c.layers.push(l);
            }
        }
        _ => panic!("unknown scene {name}"),
    }
    if name != "alpha" {
        c.layers.push(background);
    }
    let id = p.add_item(name, Label::Red, None, ItemKind::Comp(c.into()));
    (p, id)
}
