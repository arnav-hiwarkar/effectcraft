//! One ProRes sync sample per segment. No prediction, rate-control history,
//! delayed pictures or mux state. Never extend this to inter codecs as-is.

use effectcraft_project::render_queue::FieldRender;
use effectcraft_project::{Comp, ItemKind, Layer, LayerSource, Project};
use effectcraft_time::{TICKS_PER_SECOND, Tick};
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};

use super::super::output_codes;
use crate::{Cx, JobRenderer};

pub(super) type Key = [u8; 32];

// JSON encodes non-finite numbers as null. Require lossless round trips,
// including through custom serializers and fields omitted by the model.
fn content<T: Serialize + DeserializeOwned + PartialEq>(value: &T) -> Option<Key> {
    let bytes = serde_json::to_vec(value).ok()?;
    (serde_json::from_slice::<T>(&bytes).ok()? == *value).then(|| Sha256::digest(bytes).into())
}

pub(super) struct Keys {
    config: Key,
    scene: Option<Scene>,
}

impl Keys {
    pub fn new(job: &Cx, comp: &Comp, size: (u32, u32), build: Key) -> Option<Self> {
        let mut output = job.output.clone();
        output.output.clear(); // destination only
        let codes = output_codes(&job.project.settings, output.channels);
        let config = content(&(
            String::from(concat!("effectcraft/prores/intra-v1/rgba8-yuv10-limited/", env!("CARGO_PKG_VERSION"))),
            build,
            size,
            TICKS_PER_SECOND,
            job.settings.rate(comp),
            [codes.primaries, codes.transfer, codes.matrix],
            job.project.settings.clone(),
            job.settings.clone(),
            output,
            job.nested_switches,
        ))?;
        let scene = Scene::new(job, comp);
        Some(Self { config, scene })
    }

    // For everything outside the closed scene subset, the source is the
    // *evaluated* timeline. Every RGBA byte including alpha goes in. Sources,
    // effects, expressions, fields, LUTs etc. can change freely: reuse is
    // possible only when they still deliver identical input to the encoder.
    pub fn pixels(&self, rgba: &[u8]) -> Key {
        Sha256::new().chain_update(b"pixels").chain_update(self.config).chain_update(rgba).finalize().into()
    }

    pub fn before_render(&self, t: Tick) -> Option<Key> {
        let scene = self.scene.as_ref()?;
        let mut hash = Sha256::new().chain_update(b"scene").chain_update(self.config).chain_update(scene.header).chain_update(t.0.to_le_bytes());
        for &(start, end, source) in &scene.layers {
            // Fixed-width record per layer. Stack order, solo switches and
            // in/out points stay in the header even when the layer is off.
            let active = start <= t && t < end;
            hash.update([u8::from(active)]);
            if active {
                hash.update(source);
            }
        }
        Some(hash.finalize().into())
    }
}

struct Scene {
    header: Key,
    layers: Vec<(Tick, Tick, Key)>,
}

impl Scene {
    // Only self-contained 2D CPU pictures sampled at one time. In particular
    // no parents, mattes, secondary reads, fonts, files or shutter samples.
    // Hash the entire animation of each active layer conservatively.
    fn new(job: &Cx, comp: &Comp) -> Option<Self> {
        if job.choice()?.renderer != JobRenderer::Cpu
            || job.accel.is_some()
            || job.frame_times.is_some()
            || !job.options.strict_footage
            || job.settings.field_render != FieldRender::Off
            || comp.preserve_frame_rate
            || comp.essential.is_some()
            || job.project.item(job.comp)?.proxy.is_some()
        {
            return None;
        }
        let mut header = comp.clone();
        let mut layers = Vec::new();
        for layer in header.layers.iter_mut() {
            let source = layer_key(&job.project, layer)?;
            layers.push((layer.in_point, layer.out_point, source));
            layer.props.children.clear();
        }
        Some(Self { header: content(&(job.comp, header))?, layers })
    }
}

fn layer_key(project: &Project, layer: &Layer) -> Option<Key> {
    if layer.is_3d()
        || layer.environment
        || layer.environment_background
        || layer.switches.motion_blur
        || layer.switches.adjustment
        || layer.switches.collapse
        || !layer.referenced_layers().is_empty()
        || layer.effects().is_some_and(|g| !g.children.is_empty())
        || layer.masks().is_some_and(|g| !g.children.is_empty())
        || layer.props.any_prop(&mut |p| p.expr.is_some())
    {
        return None;
    }
    let source = match &layer.source {
        LayerSource::Shape | LayerSource::Null => None,
        LayerSource::Solid { item } => {
            let item = project.item(*item)?;
            if item.proxy.is_some() || !matches!(item.kind, ItemKind::Solid(_)) {
                return None;
            }
            Some(content(item)?)
        }
        _ => return None,
    };
    content(&(source, content(&layer.props)?))
}
