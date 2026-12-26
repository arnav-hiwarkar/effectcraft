//! Descriptive, per-picture grain metadata. The renderer still applies every
//! effect. A receiver can acknowledge storage only, never removal or replay.
//! See `docs/tessera/grain.md` for the version 1 wire format and coverage.

use std::collections::BTreeSet;
use std::io;

use effectcraft_project::{GroupKind, Layer, Node, PropGroup, Value, render_queue::FrameSample};
use effectcraft_render::{EvalCtx, Renderer};
use effectcraft_time::{TICKS_PER_SECOND, Tick};

use crate::{Job, plan::ExportPlan};

pub const VERSION: u32 = 1;
const MAX_BYTES: usize = 1024 * 1024;

/// One complete frame record. Both fields must succeed for a woven frame.
#[derive(Debug)]
pub struct Sidecar {
    text: String,
    instances: usize,
}

impl Sidecar {
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Counts sampled instances, including both fields of a woven frame.
    pub fn instances(&self) -> usize {
        self.instances
    }

    fn line(&mut self, line: &str) -> Result<(), Unavailable> {
        if line.len() >= MAX_BYTES - self.text.len() {
            return Err(Unavailable::Limit);
        }
        self.text.push_str(line);
        self.text.push('\n');
        Ok(())
    }
}

/// Extraction is all-or-nothing for the top-level effects in scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unavailable {
    MissingComposition,
    NoPicture,
    NoMatchingInstance,
    Expression,
    UnsupportedValue,
    AmbiguousPath,
    Limit,
}

/// Bind the acknowledgement to the entire versioned record, including timing
/// and every parameter. Return the bytes read back from storage as UTF-8.
pub trait Receiver {
    fn store(&mut self, record: &str) -> io::Result<String>;
}

/// The picture retains its authored grain in every case, including when a
/// receiver confirms that it stored the metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum RetentionReceipt {
    Unavailable(Unavailable),
    NoReceiver,
    ReceiverError(io::ErrorKind),
    MismatchedAcknowledgement,
    MetadataStored,
}

pub fn deliver(record: Result<Sidecar, Unavailable>, receiver: Option<&mut dyn Receiver>) -> RetentionReceipt {
    let record = match record {
        Ok(record) => record,
        Err(reason) => return RetentionReceipt::Unavailable(reason),
    };
    let Some(receiver) = receiver else { return RetentionReceipt::NoReceiver };
    match receiver.store(record.as_str()) {
        Ok(ack) if ack == record.text => RetentionReceipt::MetadataStored,
        Ok(_) => RetentionReceipt::MismatchedAcknowledgement,
        Err(error) => RetentionReceipt::ReceiverError(error.kind()),
    }
}

/// Sample the output clock of `job` using its renderer **after** render
/// overrides. Only top-level visible layer stacks at the nominal sample times
/// are described. This does not infer which pixels an effect covered.
pub fn extract(renderer: &Renderer<'_>, job: &Job<'_>, index: u64) -> Result<Sidecar, Unavailable> {
    let comp = renderer.project.comp(job.comp).ok_or(Unavailable::MissingComposition)?;
    let plan = ExportPlan::resolve(comp, job.settings, job.output, renderer.project.settings.bit_depth);
    let sample = plan.sample(index).ok_or(Unavailable::NoPicture)?;
    let rate = plan.rate();
    let mut record = Sidecar { text: String::new(), instances: 0 };
    record.line(&format!(
        "ECGRAIN {VERSION} retained {} {index} {TICKS_PER_SECOND} {} {} {} {}",
        job.comp.0, rate.num, rate.den, comp.frame_rate.num, comp.frame_rate.den
    ))?;
    let (width, height) = plan.coded_size();
    let scale = renderer.opts.scale;
    if !scale.is_finite() || scale <= 0.0 {
        return Err(Unavailable::UnsupportedValue);
    }
    let blur = renderer.opts.motion_blur && comp.enable_motion_blur;
    record.line(&format!("picture {width} {height} {:016x} {blur}", scale.to_bits()))?;
    let mut collect = |field: &str, time: Tick| -> Result<(), Unavailable> {
        let ctx = renderer.eval_ctx(job.comp, time).ok_or(Unavailable::MissingComposition)?;
        record.line(&format!("sample {field} {}", time.0))?;
        for layer in renderer.visible_layers(&ctx) {
            if layer.switches.effects
                && let Some(stack) = layer.effects()
            {
                collect_stack(&mut record, &ctx, layer, stack)?;
            }
        }
        Ok(())
    };
    match sample {
        FrameSample::Progressive(t) => collect("frame", t)?,
        FrameSample::Fields { first, second, upper_first } => {
            let (a, b) = if upper_first { ("upper", "lower") } else { ("lower", "upper") };
            collect(a, first)?;
            collect(b, second)?;
        }
    }
    if record.instances == 0 {
        return Err(Unavailable::NoMatchingInstance);
    }
    record.line("end")?;
    Ok(record)
}

fn collect_stack(record: &mut Sidecar, ctx: &EvalCtx<'_>, layer: &Layer, stack: &PropGroup) -> Result<(), Unavailable> {
    // Match the renderer's stack positions, including disabled siblings.
    for (index, group) in stack.groups().enumerate() {
        let GroupKind::Effect { effect } = &group.kind else { continue };
        if !group.enabled || !matches!(effect.as_str(), "ec.noise.addgrain" | "ec.noise.noise" | "ec.noise.matchgrain") {
            continue;
        }
        let time = layer.layer_time(ctx.time);
        let seed = group.uid as u32;
        record.line(&format!(
            "effect {} {index} {} {effect} {} {seed} {} {}",
            layer.id.0, group.uid, time.0, layer.switches.adjustment, layer.switches.motion_blur
        ))?;
        controls(record, ctx, layer, group, "")?;
        record.instances += 1;
    }
    Ok(())
}

// Grain effects use match-id paths. Duplicate siblings could read differently
// via indexed aliases, so refuse them instead of choosing a value.
fn controls(record: &mut Sidecar, ctx: &EvalCtx<'_>, layer: &Layer, group: &PropGroup, prefix: &str) -> Result<(), Unavailable> {
    let mut seen = BTreeSet::new();
    for child in &group.children {
        let id = child.match_id();
        if id.is_empty() || id.len() > 128 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') || !seen.insert(id) {
            return Err(Unavailable::AmbiguousPath);
        }
        let path = format!("{prefix}{id}");
        match child {
            Node::Group(sub) => {
                if path.len() > 256 || prefix.matches('/').count() >= 8 {
                    return Err(Unavailable::Limit);
                }
                record.line(&format!("group {path} {} {}", sub.uid, sub.enabled))?;
                controls(record, ctx, layer, sub, &format!("{path}/"))?;
            }
            Node::Prop(prop) => {
                // A second expression evaluation could differ from the draw,
                // read footage or silently fall back to the keyframed value.
                if prop.has_expression() {
                    return Err(Unavailable::Expression);
                }
                let value = ctx.value(layer, prop);
                let encoded = encode_value(&value)?;
                record.line(&format!("param {path} {} {encoded}", prop.uid))?;
            }
        }
    }
    Ok(())
}

fn encode_value(value: &Value) -> Result<String, Unavailable> {
    // A decimal display value could lose precision or the sign of zero.
    let bits = |x: f64| if x.is_finite() { Ok(format!("{:016x}", x.to_bits())) } else { Err(Unavailable::UnsupportedValue) };
    Ok(match *value {
        Value::Scalar(x) => format!("scalar {}", bits(x)?),
        Value::Vec2([x, y]) => format!("vec2 {} {}", bits(x)?, bits(y)?),
        Value::Vec3([x, y, z]) => format!("vec3 {} {} {}", bits(x)?, bits(y)?, bits(z)?),
        Value::Color([r, g, b, a]) => format!("rgba {} {} {} {}", bits(r)?, bits(g)?, bits(b)?, bits(a)?),
        Value::Bool(b) => format!("bool {b}"),
        Value::Enum(e) => format!("enum {e}"),
        Value::Layer(Some(id)) => format!("layer {id}"),
        Value::Layer(None) => "layer none".into(),
        _ => return Err(Unavailable::UnsupportedValue),
    })
}
