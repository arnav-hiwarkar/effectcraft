//! Explicit generated-scene PNG export. Uses no media loaders, queue actions or plug-ins.
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use effectcraft_engine::project::render_queue::{RenderSettings, TimeSpan};
use effectcraft_engine::project::{BitDepth, ItemId, ItemKind, LayerSource, Project, Renderer};
use effectcraft_render::cache::FrameKeys;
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
    // In order of first occurrence. Each timeline index belongs to exactly one picture.
    pictures: Option<Vec<Vec<usize>>>,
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
            if !generated || layer.props.any_prop(&mut |p| p.expr.is_some()) || layer.effects().is_some_and(|fx| fx.groups().next().is_some()) {
                return Err(io::Error::other("only shape, solid and null layers without expressions or effects are supported"));
            }
        }
        let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
        let frames = settings.frame_count(comp);
        let (width, height) = (comp.width, comp.height);
        if !(1..=4096).contains(&frames) || !(1..=3840 * 2160).contains(&(u64::from(width) * u64::from(height))) {
            return Err(io::Error::other("sequence exceeds 4096 frames or 3840 × 2160 pixels per frame"));
        }
        Ok(Self { id, rate: comp.frame_rate, frames: frames as usize, width, height, project, pictures: None })
    }

    fn compact(&mut self) {
        let renderer = effectcraft_render::Renderer::new(&self.project, &NoFootage, RenderOpts::default());
        let keys = FrameKeys::new(&renderer, self.id);
        let visits = (0..self.frames).map(|i| renderer.frame_key(self.id, self.rate.tick_of(i as i64), &keys));
        self.pictures = Some(group_pictures(visits));
    }

    // Bind the exact ordinal-to-timeline mapping, including the destinations
    // of repeats. Internal renderer keys need not be portable across machines.
    fn plan_digest(&self) -> io::Result<String> {
        let plan = self.pictures.as_ref().ok_or_else(|| io::Error::other("missing farm picture plan"))?;
        Ok(sha256::hex(&serde_json::to_vec(plan).map_err(io::Error::other)?))
    }

    fn count(&self) -> usize {
        self.pictures.as_ref().map_or(self.frames, Vec::len)
    }

    fn render_picture(&self, ordinal: usize) -> io::Result<Frame> {
        match &self.pictures {
            Some(groups) => {
                let first = groups.get(ordinal).and_then(|g| g.first()).ok_or_else(|| io::Error::other("unknown farm picture"))?;
                self.render(*first)
            }
            None => self.render(ordinal),
        }
    }

    fn render(&self, index: usize) -> io::Result<Frame> {
        let failure = OnceLock::new();
        let partial = AtomicBool::new(false);
        let mut renderer = effectcraft_render::Renderer::new(&self.project, &NoFootage, RenderOpts::default());
        renderer.vector_failure = Some(&failure);
        renderer.partial = Some(&partial);
        let image = renderer.comp_frame(self.id, self.rate.tick_of(index as i64));
        if let Some(reason) = failure.get() {
            return Err(io::Error::other(reason.clone()));
        }
        if partial.load(Ordering::Relaxed) {
            return Err(io::Error::other("incomplete farm picture"));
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

// Group by the renderer's proof, never by a predicted period or a sampled image.
// Missing proofs must stay separate even when several consecutive walks decline.
fn group_pictures(keys: impl Iterator<Item = Option<u128>>) -> Vec<Vec<usize>> {
    let mut known = HashMap::new();
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for (index, key) in keys.enumerate() {
        let next = groups.len();
        let ordinal = key.map_or(next, |k| *known.entry(k).or_insert(next));
        if let Some(group) = groups.get_mut(ordinal) {
            group.push(index);
        } else {
            groups.push(vec![index]);
        }
    }
    groups
}

struct Sequence<'a> {
    out: &'a Path,
    hashes: Vec<Option<String>>,
}

impl Sequence<'_> {
    fn write_picture(&mut self, scene: &Scene, ordinal: usize, frame: Frame) -> io::Result<()> {
        if let Some(groups) = &scene.pictures {
            let indices = groups.get(ordinal).ok_or_else(|| io::Error::other("unknown farm picture"))?;
            for &index in indices {
                self.write(index, &frame)?;
            }
            Ok(())
        } else {
            self.write(ordinal, &frame)
        }
    }

    fn write(&mut self, index: usize, frame: &Frame) -> io::Result<()> {
        let slot = self.hashes.get_mut(index).filter(|s| s.is_none()).ok_or_else(|| io::Error::other("duplicate or invalid frame"))?;
        publish(self.out, &format!("frame-{index:06}.png"), &frame.png)?;
        *slot = Some(frame.digest.clone());
        Ok(())
    }

    fn finish(self, scene: &Scene, started: Instant, peer: Option<&Peer<'_>>) -> io::Result<Value> {
        if self.hashes.iter().any(Option::is_none) {
            return Err(io::Error::other("incomplete sequence"));
        }
        let mode = match (peer.is_some(), scene.pictures.is_some()) {
            (true, _) => "host",
            (false, true) => "compact",
            (false, false) => "local",
        };
        let report = json!({
            "mode": mode,
            "plannedPictures": scene.count(),
            "groupedFrames": scene.frames - scene.count(),
            "workerFrames": peer.map_or(0, |p| p.accepted),
            "segmentSamples": peer.map_or(0, |p| p.samples),
            "workerPngBytes": peer.map_or(0, |p| p.bytes),
            "workerProbeUs": peer.and_then(|p| p.remote_us),
            "hostProbeUs": peer.map(|p| p.local_us),
            "fallback": peer.and_then(|p| p.fallback.as_deref()),
            "frames": scene.frames, "width": scene.width, "height": scene.height,
            "fps": [scene.rate.num, scene.rate.den], "elapsedMs": started.elapsed().as_millis(),
        });
        let mut manifest = report.clone();
        manifest["pngSha256"] = json!(self.hashes);
        publish(self.out, "complete.json", manifest.to_string().as_bytes())?;
        Ok(report)
    }
}

// Rendezvous over a private, operator-authenticated mount. The digest pins the job
// out of band. Anyone with access to the share can impersonate a participant.
const PROFILE: &str = concat!("generated-png-v3/", env!("CARGO_PKG_VERSION"));
const MAX_PACKET: usize = 2048;
const MAX_LEASE: usize = 24;
const IDLE: Duration = Duration::from_secs(30);
const HARD: Duration = Duration::from_secs(180);

struct Job<'a> {
    dir: &'a Path,
    pin: String,
}

fn packet(dir: &Path, name: &str, body: Value) -> io::Result<()> {
    publish(dir, name, body.to_string().as_bytes())
}

fn receive(dir: &Path, name: &str) -> io::Result<Option<Value>> {
    let path = dir.join(name);
    if !path.try_exists()? {
        return Ok(None);
    }
    let bytes = read_file(&path, MAX_PACKET)?;
    serde_json::from_slice(&bytes).map(Some).map_err(io::Error::other)
}

fn check_pin(bytes: &[u8], expected: &str) -> io::Result<()> {
    if sha256::hex(bytes) != expected {
        return Err(io::Error::other("farm digest mismatch"));
    }
    Ok(())
}

impl<'a> Job<'a> {
    fn create(dir: &'a Path, scene: &Scene, bundle: &[u8]) -> io::Result<Self> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(io::Error::other)?;
        let manifest = json!({
            "profile": PROFILE, "comp": scene.id.0, "projectSha256": sha256::hex(bundle),
            "planSha256": scene.plan_digest()?,
            "run": format!("{}-{}", now.as_nanos(), std::process::id())
        })
        .to_string();
        fs::create_dir(dir)?;
        publish(dir, "project.ecproj", bundle)?;
        publish(dir, "job.json", manifest.as_bytes())?;
        let pin = sha256::hex(manifest.as_bytes());
        note!("farm-host pairing digest (send separately to the trusted worker): {pin}");
        Ok(Self { dir, pin })
    }

    fn join(dir: &'a Path, pin: &str) -> io::Result<(Self, Scene)> {
        let manifest = read_file(&dir.join("job.json"), MAX_PACKET)?;
        check_pin(&manifest, pin)?;
        let job: Value = serde_json::from_slice(&manifest).map_err(io::Error::other)?;
        if job["profile"] != PROFILE || dir.join("stop").try_exists()? {
            return Err(io::Error::other("incompatible or closed farm job"));
        }
        let id = job["comp"].as_u64().ok_or_else(|| io::Error::other("invalid farm composition"))?;
        let bundle = read_file(&dir.join("project.ecproj"), MAX_PROJECT)?;
        check_pin(&bundle, job["projectSha256"].as_str().unwrap_or_default())?;
        let mut scene = Scene::open(&bundle, ItemId(id))?;
        scene.compact();
        if job["planSha256"] != scene.plan_digest()? || dir.join("stop").try_exists()? {
            return Err(io::Error::other("different picture plan or closed farm job"));
        }
        fs::create_dir(dir.join("worker"))?;
        Ok((Self { dir, pin: pin.to_owned() }, scene))
    }

    fn stop(&self) {
        if let Err(e) = publish(self.dir, "stop", b"") {
            note!("farm-host could not signal worker shutdown: {e}");
        }
    }

    fn stopped(&self) -> io::Result<bool> {
        self.dir.join("stop").try_exists()
    }

    fn submit(&self, index: usize, end: usize, frame: Frame) -> io::Result<()> {
        // The host already has the reference PNG at the high end of this segment.
        if index != end - 1 {
            publish(self.dir, &format!("data-{index}"), &frame.png)?;
        }
        packet(self.dir, &format!("done-{index}"), json!([self.pin, end, index, frame.digest]))
    }

    fn work(&self, scene: &Scene) -> io::Result<Value> {
        let start = Instant::now();
        let digest = scene.render(0)?.digest;
        let us = start.elapsed().as_micros().max(1);
        packet(self.dir, "ready", json!([self.pin, digest, us]))?;
        let mut end = scene.count();
        let mut waiting = Instant::now();
        while !self.stopped()? {
            let Some(lease) = receive(self.dir, &format!("lease-{end}"))? else {
                if waiting.elapsed() >= HARD {
                    return Err(io::Error::other("farm host idle timeout"));
                }
                std::thread::sleep(Duration::from_millis(20));
                continue;
            };
            let begin = lease_start(&lease, &self.pin, end)?;
            for index in (begin..end).rev() {
                if self.stopped()? {
                    break;
                }
                let frame = scene.render_picture(index)?;
                if self.stopped()? {
                    break;
                }
                self.submit(index, end, frame)?;
            }
            if self.stopped()? {
                break;
            }
            end = begin;
            waiting = Instant::now();
        }
        Ok(json!({"worker": "stopped", "probeUs": us}))
    }
}

// Descending, non-overlapping picture ordinals. The exclusive end doubles as a generation
// number. Neither side ever accepts a retry under the same lease.
fn lease_start(lease: &Value, pin: &str, end: usize) -> io::Result<usize> {
    let begin = lease[2].as_u64().and_then(|n| usize::try_from(n).ok()).unwrap_or(0);
    if begin == 0 || begin >= end || end - begin > MAX_LEASE || *lease != json!([pin, end, begin]) {
        return Err(io::Error::other("invalid farm lease"));
    }
    Ok(begin)
}

struct Lease {
    begin: usize,
    end: usize,
    issued: Instant,
    progress: Instant,
    sample: Option<Frame>,
}

impl Lease {
    fn live(&self, now: Instant) -> io::Result<()> {
        if now.duration_since(self.progress) >= IDLE || now.duration_since(self.issued) >= HARD {
            return Err(io::Error::other("farm lease expired"));
        }
        Ok(())
    }

    fn read(&mut self, job: &Job<'_>, scene: &Scene, index: usize) -> io::Result<Option<Frame>> {
        self.live(Instant::now())?;
        let Some(receipt) = receive(job.dir, &format!("done-{index}"))? else {
            return Ok(None);
        };
        let frame = if index == self.end - 1 {
            self.sample.take().ok_or_else(|| io::Error::other("duplicate segment sample"))?
        } else {
            let limit = scene.width as usize * scene.height as usize * 5 + 65536;
            let png = read_file(&job.dir.join(format!("data-{index}")), limit)?;
            Frame { digest: sha256::hex(&png), png }
        };
        if receipt != json!([job.pin, self.end, index, frame.digest]) {
            return Err(io::Error::other("farm receipt or reference frame mismatch"));
        }
        self.live(Instant::now())?;
        Ok(Some(frame))
    }
}

struct Peer<'a> {
    job: Job<'a>,
    probe: String,
    local_us: u128,
    remote_us: Option<u64>,
    lease: Option<Lease>,
    accepted: usize,
    samples: usize,
    bytes: u64,
    fallback: Option<String>,
}

impl Drop for Peer<'_> {
    fn drop(&mut self) {
        if self.fallback.is_none() {
            self.job.stop();
        }
    }
}

impl<'a> Peer<'a> {
    fn new(job: Job<'a>, probe: String, local_us: u128) -> Self {
        Self { job, probe, local_us: local_us.max(1), remote_us: None, lease: None, accepted: 0, samples: 0, bytes: 0, fallback: None }
    }

    fn offer(&mut self, scene: &Scene, next: usize, end: usize) -> io::Result<()> {
        if end - next < 4 {
            return Ok(());
        }
        let remote = match self.remote_us {
            Some(us) => us,
            None => {
                let Some(ready) = receive(self.job.dir, "ready")? else {
                    return Ok(());
                };
                let us = ready[2].as_u64().unwrap_or_default();
                if us == 0 || ready != json!([self.job.pin, self.probe, us]) {
                    return Err(io::Error::other("farm worker failed first-frame probe"));
                }
                self.remote_us = Some(us);
                us
            }
        };
        let share = (end - next) as u128 * self.local_us / (self.local_us + u128::from(remote));
        let count = share.clamp(2, MAX_LEASE as u128) as usize;
        let begin = end - count;
        let issued = Instant::now();
        packet(self.job.dir, &format!("lease-{end}"), json!([self.job.pin, end, begin]))?;
        // Render the first returned frame independently, in parallel with the worker.
        let sample = Some(scene.render_picture(end - 1)?);
        self.lease = Some(Lease { begin, end, issued, progress: issued, sample });
        Ok(())
    }

    fn poll(&mut self, scene: &Scene, next: usize, end: usize) -> io::Result<Option<Frame>> {
        if self.lease.is_none() {
            self.offer(scene, next, end)?;
        }
        let Some(lease) = &mut self.lease else {
            return Ok(None);
        };
        let index = end - 1;
        let Some(frame) = lease.read(&self.job, scene, index)? else {
            return Ok(None);
        };
        lease.progress = Instant::now();
        if index == lease.end - 1 {
            self.samples += 1;
        } else {
            self.accepted += 1;
            self.bytes += frame.png.len() as u64;
            // The host owns a verified buffer now. Keep the shared spool small.
            let _ = fs::remove_file(self.job.dir.join(format!("data-{index}")));
        }
        if index == lease.begin {
            self.lease = None;
        }
        Ok(Some(frame))
    }
}

// The host consumes a prefix and verifies a descending suffix. If it catches up
// with the worker, race the remaining frames locally instead of blocking on it.
fn export(scene: &Scene, sequence: &mut Sequence<'_>, peer: &mut Peer<'_>) -> io::Result<()> {
    let (mut next, mut end) = (1, scene.count());
    while next < end {
        if peer.fallback.is_none() {
            match peer.poll(scene, next, end) {
                Ok(Some(frame)) => {
                    end -= 1;
                    sequence.write_picture(scene, end, frame)?;
                    continue;
                }
                Ok(None) => {}
                Err(error) => {
                    note!("farm-host finishing locally: {error}");
                    peer.lease = None;
                    peer.fallback = Some(error.to_string());
                    peer.job.stop();
                }
            }
        }
        sequence.write_picture(scene, next, scene.render_picture(next)?)?;
        next += 1;
    }
    Ok(())
}

pub(super) fn run(cmd: &str, args: &Args) -> io::Result<Value> {
    let started = Instant::now();
    for (key, _) in &args.opts {
        if !matches!(key.as_str(), "--project" | "--comp" | "--out" | "--json") || args.opts(key).len() > 1 {
            return Err(io::Error::other(format!("unsupported or repeated option {key}")));
        }
    }
    if cmd == "farm-worker" {
        let [dir, pin] = args.pos.as_slice() else {
            return Err(io::Error::other("expected JOB_DIR and pairing digest"));
        };
        if args.project.is_some() || args.opts.iter().any(|(key, _)| key != "--json") {
            return Err(io::Error::other("farm-worker only accepts --json"));
        }
        let (job, scene) = Job::join(Path::new(dir), pin)?;
        return job.work(&scene);
    }
    if args.pos.len() != usize::from(cmd == "farm-host") {
        return Err(io::Error::other("unexpected positional arguments"));
    }
    let project = args.project.as_deref().ok_or_else(|| io::Error::other("missing project"))?;
    let out = Path::new(args.opt("--out").ok_or_else(|| io::Error::other("missing --out"))?);
    let id = args.opt("--comp").and_then(|s| s.parse().ok()).ok_or_else(|| io::Error::other("expected numeric --comp"))?;
    let bundle = read_file(Path::new(project), MAX_PROJECT)?;
    let mut scene = Scene::open(&bundle, ItemId(id))?;
    if matches!(cmd, "farm-compact" | "farm-host") {
        scene.compact();
    }
    fs::create_dir(out)?;
    let mut sequence = Sequence { out, hashes: vec![None; scene.frames] };
    if let Some(dir) = args.pos.first() {
        let job = Job::create(Path::new(dir), &scene, &bundle)?;
        let start = Instant::now();
        let first = scene.render(0).inspect_err(|_| job.stop())?;
        let mut peer = Peer::new(job, first.digest.clone(), start.elapsed().as_micros());
        sequence.write_picture(&scene, 0, first)?;
        export(&scene, &mut sequence, &mut peer)?;
        sequence.finish(&scene, started, Some(&peer))
    } else {
        for ordinal in 0..scene.count() {
            sequence.write_picture(&scene, ordinal, scene.render_picture(ordinal)?)?;
        }
        sequence.finish(&scene, started, None)
    }
}

#[cfg(test)]
mod tests {
    use effectcraft_engine::color::Label;
    use effectcraft_engine::project::{Comp, Keyframe, Solid, Value as PropertyValue, build};

    use super::*;

    #[test]
    fn unknown_pictures_stay_unique_between_returning_poses() {
        let groups = group_pictures([Some(4), None, None, Some(8), Some(4), Some(8), Some(8)].into_iter());
        assert_eq!(groups, [vec![0, 4], vec![1], vec![2], vec![3, 5, 6]]);
    }

    #[test]
    fn compact_export_expands_a_returning_transparent_picture_into_independent_files() -> io::Result<()> {
        let mut project = Project::default();
        let rate = FrameRate::FPS_29_97;
        let mut comp = Comp::new(17, 13, rate, rate.tick_of(9));
        comp.enable_motion_blur = false;
        let solid = Solid { width: 17, height: 13, color: [1.0, 0.0, 0.0], pixel_aspect: 1.0 };
        let item = project.add_item("Card", Label::Red, None, ItemKind::Solid(solid));
        let mut layer = build::layer(&mut project, &comp, "Card", LayerSource::Solid { item }, (17, 13), None);
        layer.in_point = rate.tick_of(2);
        layer.out_point = rate.tick_of(5);
        comp.layers.push(layer);
        let id = project.add_item("Main", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(io::Error::other)?;
        let root = std::env::temp_dir().join(format!("ec-compact-{}-{}", std::process::id(), now.as_nanos()));
        fs::create_dir(&root)?;
        let input = root.join("card.ecproj");
        fs::write(&input, project.to_json())?;
        let export_to = |cmd: &str| -> io::Result<Value> {
            let args = Args::parse(vec![
                input.to_string_lossy().into_owned(),
                "--out".into(),
                root.join(cmd).to_string_lossy().into_owned(),
                "--comp".into(),
                id.0.to_string(),
            ])
            .map_err(io::Error::other)?;
            run(cmd, &args)?;
            let bytes = fs::read(root.join(cmd).join("complete.json"))?;
            serde_json::from_slice(&bytes).map_err(io::Error::other)
        };
        let serial = export_to("farm-local")?;
        let compact = export_to("farm-compact")?;
        assert_eq!(compact["pngSha256"], serial["pngSha256"]);
        assert_ne!(compact["pngSha256"][0], compact["pngSha256"][3]);
        assert_eq!(compact["pngSha256"][0], compact["pngSha256"][8]);
        assert!(compact["plannedPictures"].as_u64().is_some_and(|n| n < 3));
        let out = root.join("farm-compact");
        fs::write(out.join("frame-000000.png"), b"changed after export")?;
        assert_eq!(fs::read(out.join("frame-000008.png"))?, fs::read(root.join("farm-local/frame-000008.png"))?);
        fs::remove_dir_all(root)
    }

    #[test]
    fn leases_cannot_cross_jobs_or_outlive_their_deadlines() -> io::Result<()> {
        let packet = json!(["a", 20, 12]);
        assert!(lease_start(&packet, "a", 20).is_ok());
        assert!(lease_start(&packet, "b", 20).is_err());
        assert!(lease_start(&packet, "a", 12).is_err());
        assert!(lease_start(&json!(["a", 20, 0]), "a", 20).is_err());
        let issued = Instant::now();
        let mut lease = Lease { begin: 12, end: 20, issued, progress: issued, sample: None };
        assert!(lease.live(issued + IDLE).is_err());
        lease.progress = issued + IDLE / 2;
        lease.live(issued + IDLE)?;
        lease.progress = issued + HARD;
        assert!(lease.live(issued + HARD).is_err());
        Ok(())
    }

    #[test]
    fn corrupted_worker_frame_retries_only_the_uncommitted_interval() -> io::Result<()> {
        let rate = FrameRate::FPS_29_97;
        let mut project = Project::default();
        let mut comp = Comp::new(17, 13, rate, rate.tick_of(18));
        comp.enable_motion_blur = false;
        let solid = Solid { width: 17, height: 13, color: [1.0, 0.0, 0.0], pixel_aspect: 1.0 };
        let item = project.add_item("Card", Label::Red, None, ItemKind::Solid(solid));
        let mut layer = build::layer(&mut project, &comp, "Card", LayerSource::Solid { item }, (17, 13), None);
        // Empty lead-in, moving card and held tail. Picture ordinals now
        // diverge from timeline indices on both sides of the lease boundary.
        layer.in_point = rate.tick_of(3);
        let position = layer.props.prop_mut("transform/position").ok_or_else(|| io::Error::other("missing card position"))?;
        position.keys = vec![
            Keyframe::new(rate.tick_of(3), PropertyValue::Vec3([3.5, 6.5, 0.0])),
            Keyframe::new(rate.tick_of(12), PropertyValue::Vec3([12.5, 6.5, 0.0])),
        ];
        comp.layers.push(layer);
        let id = project.add_item("Main", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let bundle = project.to_json();
        let mut scene = Scene::open(bundle.as_bytes(), id)?;
        scene.compact();
        let end = scene.count();
        assert!(end >= 7 && end < scene.frames);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(io::Error::other)?;
        let root = std::env::temp_dir().join(format!("ec-farm-{}-{}", std::process::id(), now.as_nanos()));
        fs::create_dir(&root)?;
        let share = root.join("share");
        let host = Job::create(&share, &scene, bundle.as_bytes())?;
        assert!(Job::join(&share, "unrelated").is_err());
        let original = fs::read(share.join("job.json"))?;
        let mut changed: Value = serde_json::from_slice(&original).map_err(io::Error::other)?;
        changed["planSha256"] = json!(sha256::hex(b"other partition"));
        let changed = changed.to_string();
        fs::write(share.join("job.json"), &changed)?;
        assert!(Job::join(&share, &sha256::hex(changed.as_bytes())).is_err());
        fs::write(share.join("job.json"), original)?;
        let (worker, remote) = Job::join(&share, &host.pin)?;
        assert!(Job::join(&share, &host.pin).is_err());
        packet(&share, "ready", json!([worker.pin, remote.render(0)?.digest, 1]))?;
        let first = scene.render(0)?;
        let mut peer = Peer::new(host, first.digest.clone(), 1);
        peer.offer(&scene, 1, end)?;
        for index in (end - 3..end).rev() {
            worker.submit(index, end, remote.render_picture(index)?)?;
        }
        assert!(!share.join(format!("data-{}", end - 1)).try_exists()?);
        fs::write(share.join(format!("data-{}", end - 3)), b"truncated")?;
        let mut sequence = Sequence { out: &root, hashes: vec![None; scene.frames] };
        sequence.write_picture(&scene, 0, first)?;
        export(&scene, &mut sequence, &mut peer)?;
        assert!(peer.accepted > 0 && peer.fallback.is_some() && worker.stopped()?);
        assert_ne!(sequence.hashes.first(), sequence.hashes.last());
        for index in 0..scene.frames {
            assert_eq!(fs::read(root.join(format!("frame-{index:06}.png")))?, scene.render(index)?.png);
        }
        fs::remove_dir_all(root)
    }
}
