//! Adjacent copies of one movie can share a continuous video history. Only the
//! exporter writes the files and handles audio, progress and publication.

use std::path::Path;
use std::sync::Arc;

use effectcraft_project::render_queue::{OutputFormat, RateControlMode, RenderLog};
use effectcraft_project::{ItemKind, LayerSource, Project};
use effectcraft_render::disk_cache::{DiskCache, disk_reserve};

use super::{ExportResult, PlannedOutput, Work};

// The continuous exporter admits a quarter of the cache, up to 64 MiB of
// packet payload and 65,536 pictures. Larger movies encode normally.
const CACHE_BYTES: u64 = 256 << 20;

pub(super) fn enabled(work: &Work) -> bool {
    std::env::var("EFFECTCRAFT_FANOUT").is_ok_and(|v| v == "1")
        && work.strict_footage
        && work.disk_cache.is_none()
        && work.accel.is_none()
        && work.storage.is_none()
        && work.project.render_prefs.overflow_folders.is_empty()
        && work.items.iter().any(|outputs| outputs.len() > 1)
        && generated(&work.project)
}

// A file can change between deliveries without changing length or mtime.
// Keep the entire snapshot free of external inputs, including nested comps,
// fonts, proxies and file or plug-in effects. Frame keys remain mandatory.
fn generated(project: &Project) -> bool {
    project.items.values().all(|item| {
        item.proxy.is_none()
            && match &item.kind {
                ItemKind::Folder | ItemKind::Solid(_) => true,
                ItemKind::Footage(_) => false,
                ItemKind::Comp(comp) => comp.layers.iter().all(|layer| {
                    let internal = match layer.source {
                        LayerSource::Solid { item } => project.item(item).is_some_and(|i| matches!(i.kind, ItemKind::Solid(_))),
                        LayerSource::Comp { item } => project.comp(item).is_some(),
                        LayerSource::Shape | LayerSource::Null | LayerSource::Camera | LayerSource::Light { .. } => true,
                        _ => false,
                    };
                    internal && layer.effects().is_none_or(|fx| fx.children.is_empty()) && !layer.props.any_prop(&mut |p| p.has_expression())
                }),
            }
    })
}

// Inspect plan data only. Never open or stat a later destination.
fn has_copy(outputs: &[PlannedOutput]) -> bool {
    let [a, b, rest @ ..] = outputs else { return false };
    if a.segment != 1
        || b.segment != 1
        || a.module.checked_add(1) != Some(b.module)
        || rest.first().is_some_and(|after| after.module == b.module)
        || a.item.id != b.item.id
        || a.item.comp != b.item.comp
        || a.item.settings != b.item.settings
        || a.item.settings.skip_existing
        || a.item.log != RenderLog::ErrorsOnly
        || b.item.log != RenderLog::ErrorsOnly
        || a.path.eq_ignore_ascii_case(&b.path)
    {
        return false;
    }
    // Include audio and every codec option even though only video is retained.
    let mut output = a.item.output.clone();
    output.output.clone_from(&b.item.output.output);
    output == b.item.output
}

/// One fresh cache per contiguous run. Never carry packets across another
/// module, a segment boundary, an item boundary or a failed export.
pub(super) struct History {
    cache: Arc<DiskCache>,
    _directory: tempfile::TempDir,
    follower: bool,
    more: bool,
    frames: u64,
}

impl History {
    pub(super) fn cache(&self) -> &DiskCache {
        &self.cache
    }

    fn open(project: &Project, leader: &PlannedOutput) -> Option<Self> {
        let item = &leader.item;
        let comp = project.comp(item.comp)?;
        let frames = item.settings.frame_count(comp);
        // Only streams the host binds to a single complete rate history.
        let continuous = match item.output.format {
            OutputFormat::H264 => item.output.keyint(item.settings.rate(comp).as_f64()) > 1,
            OutputFormat::Hevc | OutputFormat::Av1 => item.output.codec.rate_control == RateControlMode::Bitrate,
            _ => false,
        };
        if !continuous || !(2..=65_536).contains(&frames) {
            return None;
        }
        let directory = tempfile::Builder::new().prefix("effectcraft-fanout-").tempdir().ok()?;
        let (total, free) = crate::sysinfo::disk_space(directory.path())?;
        if total == 0 || free.saturating_sub(disk_reserve(total)) < CACHE_BYTES || crate::sysinfo::is_memory_backed(directory.path()) {
            return None;
        }
        let cache = DiskCache::open(directory.path(), CACHE_BYTES).ok()?;
        Some(Self { cache, _directory: directory, follower: false, more: true, frames })
    }
}

pub(super) fn prepare(history: &mut Option<History>, project: &Project, remaining: &[PlannedOutput]) {
    let more = has_copy(remaining);
    if history.is_none() && !more {
        return;
    }
    // Probe only the current slot, after its predecessor finished. This is
    // advisory. The exporter's normal destination guards still run on every hit.
    let Some(current) = remaining.first() else { return };
    let path = Path::new(&current.path);
    if !path.is_absolute() || !path.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
        *history = None;
    } else if let Some(active) = history {
        active.follower = true;
        active.more = more;
    } else {
        *history = History::open(project, current);
    }
}

pub(super) fn finish(history: &mut Option<History>, planned: &PlannedOutput, result: Option<&ExportResult>) {
    let Some(active) = history else { return };
    // Writes are asynchronous. Drain even on failure before removing the
    // directory, and never let a follower race its leader's pending write.
    active.cache.flush();
    let complete = result.is_some_and(|r| r.path == planned.path && r.frames == active.frames && r.bytes > 0 && r.log.is_none() && r.overflow.is_empty());
    let reused = result.and_then(|r| r.timing.as_ref()).map(|t| t.reused_frames);
    if complete
        && active.follower
        && let Some(frames) = reused
    {
        log::info!("queue fanout module {} reused {frames} of {} video frames", planned.module, active.frames);
    }
    // An unexpected miss still gets an ordinary export. Stop sharing across it.
    let expected = if active.follower { active.frames } else { 0 };
    if !complete || !active.more || reused != Some(expected) || !active.cache.has_encoded() {
        *history = None;
    }
}
