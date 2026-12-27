//! What an edit costs to export again: the wall from the edited project to closed files, with the
//! disk cache an export of the project before the edit filled, against no cache.
//!
//! `cargo run -p effectcraft-export --example revision_wall [trials] [scene…]`. Every trial makes an
//! edit of its own, so nothing it needs was made by an earlier one, and turns the order round.
//! A file that differs from the one made without a cache ends the run with an error. All scenes are
//! generated here. A cold export gains nothing from this, and "every frame" shows what it costs.

use std::error::Error;
use std::path::Path;
use std::time::Instant;

use effectcraft_color::Label;
use effectcraft_export::render_queue::{AudioOutput, Channels, OutputFormat, OutputModule, RateControlMode, RenderSettings, TimeSpan, sequence_path};
use effectcraft_export::{Job, JobOptions, export};
use effectcraft_keyframe::{Keyframe, Value};
use effectcraft_media::MediaPool;
use effectcraft_project::{Comp, ItemId, ItemKind, Layer, LayerSource, Project, Solid, build};
use effectcraft_render::disk_cache::DiskCache;
use effectcraft_time::{FrameRate, Tick};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const W: u32 = 480;
const H: u32 = 270;
const FRAMES: i64 = 96;
const KEYINT: u32 = 12;

fn at(k: i64) -> Tick {
    FrameRate::FPS_30.tick_of(k)
}

fn solid(p: &mut Project, comp: &Comp, color: [f32; 3], w: u32, h: u32) -> Layer {
    let item = p.add_item("Solid", Label::Red, None, ItemKind::Solid(Solid { color, width: w, height: h, pixel_aspect: 1.0 }));
    build::layer(p, comp, "Solid", LayerSource::Solid { item }, (w, h), None)
}

fn effect(p: &mut Project, l: &mut Layer, id: &str) -> Result<()> {
    let spec = effectcraft_effects::find(id).ok_or("unknown effect")?;
    let fx = effectcraft_effects::instantiate(spec, &mut build::Ids(&mut p.next_id), spec.name, [f64::from(W), f64::from(H)]);
    l.props.sub_mut("effects").ok_or("no effects")?.children.push(fx.into());
    Ok(())
}

fn slide(l: &mut Layer, from: f64, to: f64) -> Result<()> {
    let y = f64::from(H) / 2.0;
    l.props.prop_mut("transform/position").ok_or("no position")?.keys =
        vec![Keyframe::new(at(0), Value::Vec3([from, y, 0.0])), Keyframe::new(at(FRAMES), Value::Vec3([to, y, 0.0]))];
    Ok(())
}

fn title(p: &mut Project, comp: &Comp) -> Result<Layer> {
    let mut l = build::layer(p, comp, "Title", LayerSource::Text, (W, H), None);
    let Value::Text(doc) = &mut l.props.prop_mut("text/sourceText").ok_or("no text")?.value else { return Err("no text".into()) };
    (doc.text, doc.size) = ("Quarterly review".into(), 52.0);
    Ok(l)
}

const SCENES: [&str; 8] = ["title", "cards", "moving", "footage", "fractal", "blur", "3d", "alpha"];

/// Layer 0 is a badge that shows in frames 40 to 45, layer 1 a grade over everything.
fn scene(name: &str, clip: &Path) -> Result<(Project, ItemId)> {
    let mut p = Project::default();
    let mut c = Comp::new(W, H, FrameRate::FPS_30, at(FRAMES));
    let mut badge = solid(&mut p, &c, [0.9, 0.2, 0.2], 90, 60);
    (badge.in_point, badge.out_point) = (at(40), at(46));
    let mut grade = solid(&mut p, &c, [1.0; 3], W, H);
    grade.switches.adjustment = true;
    effect(&mut p, &mut grade, "ec.color.brightnesscontrast")?;
    c.layers.extend([badge, grade]);
    match name {
        "cards" => {
            for k in 0..8 {
                let mut l = solid(&mut p, &c, [0.1 + k as f32 / 10.0, 0.4, 0.8], 300, 160);
                (l.in_point, l.out_point) = (at(12 * k), at(12 * k + 12));
                c.layers.push(l);
            }
        }
        "footage" => {
            let f = effectcraft_media::probe(clip)?;
            let item = p.add_item("Clip", Label::SeaFoam, None, ItemKind::Footage(f));
            c.layers.push(build::layer(&mut p, &c, "Clip", LayerSource::Footage { item }, (W, H), None));
        }
        "fractal" => {
            let mut l = solid(&mut p, &c, [0.5; 3], W, H);
            effect(&mut p, &mut l, "ec.noise.fractalnoise")?;
            l.props.prop_mut("effects/#1/evolution").ok_or("no evolution")?.keys =
                vec![Keyframe::new(at(0), Value::Scalar(0.0)), Keyframe::new(at(FRAMES), Value::Scalar(360.0))];
            c.layers.push(l);
        }
        "blur" => {
            c.enable_motion_blur = true;
            let mut l = solid(&mut p, &c, [0.9, 0.7, 0.2], 80, 80);
            l.switches.motion_blur = true;
            slide(&mut l, 20.0, 460.0)?;
            c.layers.push(l);
        }
        "3d" => {
            let camera = build::layer(&mut p, &c, "Camera", LayerSource::Camera, (W, H), None);
            let light = build::layer(&mut p, &c, "Light", LayerSource::Light { kind: Default::default() }, (W, H), None);
            let mut l = solid(&mut p, &c, [0.9, 0.7, 0.2], 260, 160);
            l.switches.three_d = true;
            l.props.prop_mut("transform/rotationY").ok_or("no rotation")?.keys =
                vec![Keyframe::new(at(0), Value::Scalar(-40.0)), Keyframe::new(at(FRAMES), Value::Scalar(40.0))];
            c.layers.extend([camera, light, l]);
        }
        _ => {
            let t = title(&mut p, &c)?;
            c.layers.push(t);
            if name != "title" {
                let mut l = solid(&mut p, &c, [0.9, 0.7, 0.2], 120, 120);
                slide(&mut l, 40.0, 440.0)?;
                c.layers.push(l);
            }
        }
    }
    if name != "alpha" {
        let back = solid(&mut p, &c, [0.1, 0.12, 0.3], W, H);
        c.layers.push(back);
    }
    let id = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(c.into()));
    Ok((p, id))
}

fn edited(p: &Project, comp: ItemId, edit: &str, trial: usize) -> Result<Project> {
    let mut p = p.clone();
    let layers = &mut p.comp_mut(comp).ok_or("no comp")?.layers;
    let v = 20.0 + trial as f64;
    match edit {
        "six frames" => layers[0].props.prop_mut("transform/opacity").ok_or("no opacity")?.value = Value::Scalar(v),
        "every frame" => layers[1].props.prop_mut("effects/#1/brightness").ok_or("no brightness")?.value = Value::Scalar(v),
        _ => return Err("unknown edit".into()),
    }
    Ok(p)
}

struct Made {
    seconds: f64,
    reused: u64,
    files: Vec<Vec<u8>>,
}

fn make(dir: &Path, p: &Project, comp: ItemId, om: &OutputModule, kept: Option<&DiskCache>) -> Result<Made> {
    let sequence = om.format.is_sequence();
    let path = dir.join(if sequence { "f_[#####].png" } else { "movie.bin" });
    let path = path.to_str().ok_or("path")?;
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let footage = MediaPool::new();
    let options = JobOptions { strict_footage: true, kept, ..Default::default() };
    let job =
        Job { project: p, comp, settings: &settings, output: om, path, footage: &footage, expr: None, accel: None, sink: None, nested_switches: true, options };
    let start = Instant::now();
    let report = export(&job, &mut |_| true)?;
    let seconds = start.elapsed().as_secs_f64();
    if let Some(cache) = kept {
        cache.flush();
    }
    let paths = if sequence { (0..report.frames).map(|k| sequence_path(path, k as i64)).collect() } else { vec![path.to_string()] };
    let files = paths.iter().map(|p| std::fs::read(p).and_then(|f| std::fs::remove_file(p).map(|()| f))).collect::<std::io::Result<_>>()?;
    Ok(Made { seconds, reused: report.timing.reused_frames, files })
}

fn module(name: &str, alpha: bool) -> Option<OutputModule> {
    let format = match name {
        "png" => OutputFormat::PngSequence,
        "prores" => OutputFormat::ProRes,
        "hevc" => OutputFormat::Hevc,
        "h264" => OutputFormat::H264,
        _ => return None,
    };
    let mut om = OutputModule::for_format(format);
    om.audio = AudioOutput::Off;
    om.codec.rate_control = RateControlMode::Quality;
    om.keyframe_interval = KEYINT;
    if alpha && name == "png" {
        om.channels = Channels::Rgba;
    }
    Some(om)
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let trials: usize = args.next().map_or(Ok(3), |a| a.parse())?;
    let chosen: Vec<String> = args.collect();
    let dir = tempfile::tempdir()?;
    let dir = dir.path();
    let clip = dir.join("clip.mov");
    let (p, comp) = scene("moving", &clip)?;
    let om = module("prores", false).ok_or("prores")?;
    std::fs::write(&clip, make(dir, &p, comp, &om, None)?.files.remove(0))?;
    println!("edit,format,scene,without_s,with_s,ratio,worst_trial,reused,frames");
    for edit in ["six frames", "every frame"] {
        for format in ["png", "prores", "hevc", "h264"] {
            let mut ratios = Vec::new();
            for name in SCENES.iter().filter(|s| chosen.is_empty() || chosen.iter().any(|c| c == *s)) {
                let om = module(format, *name == "alpha").ok_or("format")?;
                let (p, comp) = scene(name, &clip)?;
                let store = tempfile::tempdir_in(dir)?;
                let cache = DiskCache::open(store.path(), 1 << 30)?;
                make(dir, &p, comp, &om, Some(&cache))?;
                let (mut without, mut with, mut each, mut reused) = (vec![], vec![], vec![], 0);
                for trial in 0..trials {
                    let after = edited(&p, comp, edit, trial)?;
                    let run = |kept| make(dir, &after, comp, &om, kept);
                    let (fresh, again) = if trial % 2 == 0 {
                        let a = run(None)?;
                        (a, run(Some(&cache))?)
                    } else {
                        let b = run(Some(&cache))?;
                        (run(None)?, b)
                    };
                    if fresh.files != again.files {
                        return Err(format!("{edit}, {format}, {name}: a wrong file").into());
                    }
                    without.push(fresh.seconds);
                    with.push(again.seconds);
                    each.push(fresh.seconds / again.seconds);
                    reused = again.reused;
                }
                let worst = each.iter().copied().fold(f64::INFINITY, f64::min);
                let (a, b, r) = (median(&mut without), median(&mut with), median(&mut each));
                println!("{edit},{format},{name},{a:.4},{b:.4},{r:.2},{worst:.2},{reused},{FRAMES}");
                ratios.push(r);
            }
            let mean = (ratios.iter().map(|r| r.ln()).sum::<f64>() / ratios.len() as f64).exp();
            println!("{edit},{format},geomean,,,{mean:.2},{:.2},,", ratios.iter().copied().fold(f64::INFINITY, f64::min));
        }
    }
    Ok(())
}
