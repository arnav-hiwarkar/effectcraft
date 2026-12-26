//! Explicit generated-scene PNG export. Uses no media loaders, queue actions or plug-ins.
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::OnceLock;
use std::time::Instant;

use effectcraft_engine::project::render_queue::{RenderSettings, TimeSpan};
use effectcraft_engine::project::{BitDepth, ItemId, ItemKind, LayerSource, Project, Renderer};
use effectcraft_render::{NoFootage, RenderOpts};
use effectcraft_segment::sha256;
use effectcraft_time::FrameRate;
use image::ImageEncoder;
use serde_json::{Value, json};

use super::Args;

const MAX_PROJECT: usize = 16 << 20;

fn read_file(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.len() > limit as u64 {
        return Err(io::Error::other("expected a bounded regular file"));
    }
    let mut bytes = Vec::new();
    File::open(path)?.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(io::Error::other("file grew beyond the size limit"));
    }
    Ok(bytes)
}

// Only used in a newly created directory with a single writer per name.
fn publish(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let part = dir.join(format!("{name}.part"));
    let mut file = File::create_new(&part)?;
    file.write_all(bytes)?;
    file.flush()?;
    drop(file);
    fs::rename(part, dir.join(name))
}

struct Scene {
    project: Project,
    id: ItemId,
    rate: FrameRate,
    frames: usize,
    width: u32,
    height: u32,
}

struct Frame {
    png: Vec<u8>,
    digest: String,
}

impl Scene {
    fn open(bytes: &[u8], id: ItemId) -> io::Result<Self> {
        let text = std::str::from_utf8(bytes).map_err(io::Error::other)?;
        let (project, repairs) = Project::from_json_repaired(text).map_err(|e| io::Error::other(e.to_string()))?;
        let comp = project.comp(id).ok_or_else(|| io::Error::other("unknown composition id"))?;
        if !repairs.is_empty()
            || project.settings.bit_depth != BitDepth::Bpc8
            || project.comps().count() != 1
            || project.items.values().any(|item| item.proxy.is_some() || matches!(item.kind, ItemKind::Footage(_)))
            || comp.renderer != Renderer::Classic3D
        {
            return Err(io::Error::other("requires one unrepaired classic 8-bit composition without footage or proxies"));
        }
        for layer in comp.layers.iter() {
            let generated = match &layer.source {
                LayerSource::Shape | LayerSource::Null => true,
                LayerSource::Solid { item } => matches!(project.item(*item).map(|i| &i.kind), Some(ItemKind::Solid(_))),
                _ => false,
            };
            if !generated || layer.props.any_prop(&mut |p| p.has_expression()) || layer.effects().is_some_and(|fx| fx.groups().next().is_some()) {
                return Err(io::Error::other("only shape, solid and null layers without expressions or effects are supported"));
            }
        }
        let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
        let frames = settings.frame_count(comp);
        let (width, height) = (comp.width, comp.height);
        if !(1..=4096).contains(&frames) || !(1..=3840 * 2160).contains(&(u64::from(width) * u64::from(height))) {
            return Err(io::Error::other("sequence exceeds 4096 frames or 3840 × 2160 pixels per frame"));
        }
        Ok(Self { id, rate: comp.frame_rate, frames: frames as usize, width, height, project })
    }

    fn render(&self, index: usize) -> io::Result<Frame> {
        let failure = OnceLock::new();
        let mut renderer = effectcraft_render::Renderer::new(&self.project, &NoFootage, RenderOpts::default());
        renderer.vector_failure = Some(&failure);
        let image = renderer.comp_frame(self.id, self.rate.tick_of(index as i64));
        if let Some(reason) = failure.get() {
            return Err(io::Error::other(reason.clone()));
        }
        if (image.width, image.height) != (self.width, self.height) {
            return Err(io::Error::other("unexpected render size"));
        }
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png)
            .write_image(&image.to_rgba8(), self.width, self.height, image::ExtendedColorType::Rgba8)
            .map_err(io::Error::other)?;
        Ok(Frame { digest: sha256::hex(&png), png })
    }
}

struct Sequence<'a> {
    out: &'a Path,
    hashes: Vec<Option<String>>,
}

impl Sequence<'_> {
    fn write(&mut self, index: usize, frame: Frame) -> io::Result<()> {
        let slot = self.hashes.get_mut(index).filter(|s| s.is_none()).ok_or_else(|| io::Error::other("duplicate or invalid frame"))?;
        publish(self.out, &format!("frame-{index:06}.png"), &frame.png)?;
        *slot = Some(frame.digest);
        Ok(())
    }

    fn finish(self, scene: &Scene, started: Instant) -> io::Result<Value> {
        if self.hashes.iter().any(Option::is_none) {
            return Err(io::Error::other("incomplete sequence"));
        }
        let report = json!({
            "frames": scene.frames, "width": scene.width, "height": scene.height,
            "fps": [scene.rate.num, scene.rate.den], "elapsedMs": started.elapsed().as_millis(),
        });
        let mut manifest = report.clone();
        manifest["pngSha256"] = json!(self.hashes);
        publish(self.out, "complete.json", manifest.to_string().as_bytes())?;
        Ok(report)
    }
}

pub(super) fn run(args: &Args) -> io::Result<Value> {
    let started = Instant::now();
    for (key, _) in &args.opts {
        if !matches!(key.as_str(), "--project" | "--comp" | "--out" | "--json") || args.opts(key).len() > 1 {
            return Err(io::Error::other(format!("unsupported or repeated option {key}")));
        }
    }
    if !args.pos.is_empty() {
        return Err(io::Error::other("unexpected positional arguments"));
    }
    let project = args.project.as_deref().ok_or_else(|| io::Error::other("missing project"))?;
    let out = Path::new(args.opt("--out").ok_or_else(|| io::Error::other("missing --out"))?);
    let id = args.opt("--comp").and_then(|s| s.parse().ok()).ok_or_else(|| io::Error::other("expected numeric --comp"))?;
    let bundle = read_file(Path::new(project), MAX_PROJECT)?;
    let scene = Scene::open(&bundle, ItemId(id))?;
    fs::create_dir(out)?;
    let mut sequence = Sequence { out, hashes: vec![None; scene.frames] };
    for index in 0..scene.frames {
        sequence.write(index, scene.render(index)?)?;
    }
    sequence.finish(&scene, started)
}
