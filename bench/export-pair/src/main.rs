//! One fresh process per CPU export. Procedural scenes are original, MIT OR Apache-2.0.
//! The intro is the repository's own demo, with its existing attribution.
#[path = "../../../crates/engine/src/home/demo.rs"]
mod demo;

use effectcraft_color::{BlendMode, Label};
use effectcraft_export::render_queue::{AudioOutput, Channels, CodecProfile, OutputFormat, OutputModule, RenderSettings, TimeSpan};
use effectcraft_export::{Job, JobOptions, export};
use effectcraft_keyframe::{Keyframe, TextDoc, Value};
use effectcraft_project::build::{self, Ids};
use effectcraft_project::{BitDepth, Comp, Footage, FootageKind, ItemId, ItemKind, Layer, LayerSource, MatteKind, Project, Solid, TrackMatte};
use effectcraft_raster::Image;
use effectcraft_render::FootageSource;
use effectcraft_time::{FrameRate, Tick};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const RATE: FrameRate = FrameRate::FPS_30;

// Deterministic generated footage exercises the frame callback, never file I/O or movie decode.
struct Frames;
impl FootageSource for Frames {
    fn frame(&self, _: ItemId, f: &Footage, t: Tick) -> Option<Arc<Image>> {
        let mut img = Image::new(f.width, f.height);
        let k = if f.kind == FootageKind::Still { 0 } else { RATE.frame_at(t) as u32 };
        for (i, pixel) in img.data.iter_mut().enumerate() {
            let (x, y) = (i as u32 % f.width, i as u32 / f.width);
            let noise = (i as u32 ^ k).wrapping_mul(0x9e3779b9).rotate_left(11);
            *pixel = [((x + k * 11) % 256) as f32 / 255.0, (y % 256) as f32 / 255.0, (noise % 1024) as f32 / 1023.0, 1.0];
        }
        Some(Arc::new(img))
    }
}

fn solid(p: &mut Project, c: &Comp, (width, height): (u32, u32), color: [f32; 3]) -> Layer {
    let item = p.add_item("Paint", Label::Red, None, ItemKind::Solid(Solid { width, height, color, pixel_aspect: 1.0 }));
    build::layer(p, c, "Paint", LayerSource::Solid { item }, (width, height), None)
}

fn motion(l: &mut Layer, x: f64, y: f64) {
    l.props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Vec3([x, y, 0.0])), Keyframe::new(RATE.tick_of(60), Value::Vec3([x + 150.0, y + 20.0, 0.0]))];
}

fn effect(p: &mut Project, l: &mut Layer, id: &str, param: &str, value: f64, (w, h): (u32, u32)) {
    let spec = effectcraft_effects::find(id).unwrap();
    let mut fx = effectcraft_effects::instantiate(spec, &mut Ids(&mut p.next_id), spec.name, [w as f64, h as f64]);
    fx.prop_mut(param).unwrap().value = Value::Scalar(value);
    l.props.sub_mut("effects").unwrap().children.push(fx.into());
}

fn scene(name: &str, size: (u32, u32)) -> (Project, ItemId) {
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
            l.props.prop_mut("transform/position").unwrap().keys = [0, 312]
                .map(|frame| {
                    let y = height as f64 / 2.0 - 4.0 - step * frame as f64;
                    Keyframe::new(RATE.tick_of(frame), Value::Vec3([w as f64 / 2.0, y, 0.0]))
                })
                .into();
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

// Keep instrumentation out of timed runs. Only the renderer census and
// confirmed culls go to stderr, separately from the timing receipt.
struct Census;

impl log::Log for Census {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        matches!(metadata.target(), "effectcraft_export" | "effectcraft_cover")
    }

    fn log(&self, record: &log::Record<'_>) {
        use std::io::Write;
        if self.enabled(record.metadata()) {
            let message = record.args().to_string();
            if message.starts_with("split_census ") || message.starts_with("cpu_") {
                let _ = writeln!(std::io::stderr().lock(), "{message}");
            }
        }
    }

    fn flush(&self) {}
}

// Count events in memory. Emit a single receipt after the export has drained.
#[derive(Default)]
struct FeedTrace {
    requested: AtomicUsize,
    applied: AtomicUsize,
    restored: AtomicUsize,
}

impl log::Log for FeedTrace {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.target() == "effectcraft_feed"
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            let count = match record.args().as_str() {
                Some("requested") => &self.requested,
                Some("applied") => &self.applied,
                Some("restored") => &self.restored,
                _ => return,
            };
            count.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn flush(&self) {}
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    static FEED: std::sync::LazyLock<FeedTrace> = std::sync::LazyLock::new(FeedTrace::default);
    let trace_feed = std::env::var_os("EFFECTCRAFT_FEED_TRACE").is_some_and(|v| v == "1");
    if trace_feed {
        log::set_logger(&*FEED).map_err(|_| "feed logger already in use")?;
        log::set_max_level(log::LevelFilter::Debug);
    }
    if std::env::var_os("EFFECTCRAFT_SPLIT_CENSUS").is_some_and(|v| v == "1") {
        log::set_logger(&Census).map_err(|_| "census logger already in use")?;
        log::set_max_level(log::LevelFilter::Trace);
    }
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [name, codec, width, height, count, path] = args.as_slice() else { return Err("scene codec width height frames path".into()) };
    let (mut project, comp) = scene(name, (width.parse()?, height.parse()?));
    if codec == "reference16" {
        project.settings.bit_depth = BitDepth::Bpc16;
        return reference(&project, comp, count.parse()?, path);
    }
    let format = match codec.as_str() {
        "raw" => OutputFormat::Uncompressed,
        "h264" => OutputFormat::H264,
        "hevc" | "main10" => OutputFormat::Hevc,
        "av1" => OutputFormat::Av1,
        "prores" => OutputFormat::ProRes,
        _ => return Err("unknown codec".into()),
    };
    let mut output = OutputModule::for_format(format);
    output.audio = AudioOutput::Off;
    output.bitrate_kbps = 4500;
    if codec == "main10" {
        project.settings.bit_depth = BitDepth::Bpc16;
        output.codec.profile = CodecProfile::Main10;
    }
    if name == "alpha" {
        output.channels = Channels::Rgba;
    }
    let rate = project.comp(comp).ok_or("missing comp")?.frame_rate;
    let frames: i64 = count.parse()?;
    if !(1..=300).contains(&frames) || rate.tick_of(12 + frames) > project.comp(comp).ok_or("missing comp")?.duration {
        return Err("expected 1 to 300 frames within the composition".into());
    }
    let settings = RenderSettings { time_span: TimeSpan::Custom { start: rate.tick_of(12), end: rate.tick_of(12 + frames) }, ..Default::default() };
    let job = Job {
        project: &project,
        comp,
        settings: &settings,
        output: &output,
        path,
        expr: None,
        footage: &Frames,
        accel: None,
        nested_switches: true,
        sink: None,
        options: JobOptions { strict_footage: true, ..Default::default() },
    };
    let report = export(&job, &mut |_| true)?;
    if report.frames != frames as u64 {
        return Err(format!("expected {frames} frames, got {}", report.frames).into());
    }
    if trace_feed {
        println!("feed_counts {} {} {}", FEED.requested.load(Ordering::Relaxed), FEED.applied.load(Ordering::Relaxed), FEED.restored.load(Ordering::Relaxed));
    }
    let t = report.timing;
    println!("{} {} {} {} {:.9} {:.9} {:?}", report.width, report.height, report.frames, report.bytes, t.wall_seconds, t.render_seconds, t.encode_seconds);
    Ok(())
}

// Independent of the export packer and encoders. Preserve the premultiplied
// float samples and the legacy 8-bit dithered input as separate references.
fn reference(project: &Project, id: ItemId, frames: i64, path: &str) -> Result<(), Box<dyn std::error::Error>> {
    use effectcraft_render::{RenderOpts, Renderer};
    use std::io::{BufWriter, Write};

    if !(1..=60).contains(&frames) {
        return Err("expected 1 to 60 frames".into());
    }
    let c = project.comp(id).ok_or("missing comp")?;
    let opts = RenderOpts { proxy: RenderSettings::default().proxy_use, ..Default::default() };
    let renderer = Renderer::new(project, &Frames, opts);
    let mut out = BufWriter::new(std::fs::File::create_new(path)?);
    for channel in c.background {
        out.write_all(&channel.to_le_bytes())?;
    }
    for frame in 12..12 + frames {
        let image = renderer.comp_frame_cpu(id, c.frame_rate.tick_of(frame));
        if (image.width, image.height) != (c.width, c.height) {
            return Err("unexpected reference size".into());
        }
        for channel in image.data.iter().flatten() {
            out.write_all(&channel.to_le_bytes())?;
        }
        out.write_all(&image.to_rgba8_over_dithered(c.background))?;
    }
    out.flush()?;
    Ok(())
}
