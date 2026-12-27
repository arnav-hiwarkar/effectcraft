//! One export's shared uniform slider results. Boa still evaluates the first
//! request at each tick. Never hold the lock across a call into the VM.
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use effectcraft_keyframe::Value;
use effectcraft_project::{Layer, Property};
use effectcraft_render::EvalCtx;
use effectcraft_time::Tick;

use super::Graph;

#[derive(Default)]
pub(super) struct Cache {
    entries: Mutex<HashMap<Tick, Sample>>,
    hits: AtomicUsize,
    misses: AtomicUsize,
    declined: AtomicUsize,
}

struct Sample {
    source: String,
    input: [u64; 3],
    output: [f64; 3],
}

impl Drop for Cache {
    fn drop(&mut self) {
        eprintln!("expression slider cache: {} hits, {} misses, {} declined", self.hits.get_mut(), self.misses.get_mut(), self.declined.get_mut());
    }
}

fn quoted(s: &str) -> Option<&str> {
    let quote = s.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    let name = s.strip_prefix(quote)?.strip_suffix(quote)?;
    (!name.is_empty() && name.bytes().all(|c| c.is_ascii_alphanumeric() || b" _-".contains(&c))).then_some(name)
}

fn integer(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

// Accept only a local bound to a fixed slider (optionally scaled and
// offset by integer literals), repeated on both axes. Don't normalize
// arbitrary JS whitespace, escapes or comments into a matching program.
fn controller(source: &str) -> Option<&str> {
    let (var, body) = source.trim_ascii().strip_prefix("var ")?.split_once('=')?;
    let var = var.trim_ascii();
    if var.len() != 1 || !var.as_bytes()[0].is_ascii_lowercase() {
        return None;
    }
    let (rhs, result) = body.split_once(';')?;
    let mut axes = result.trim_ascii().trim_end_matches(';').strip_prefix('[')?.strip_suffix(']')?.split(',').map(str::trim_ascii);
    if axes.next()? != var || axes.next()? != var || !matches!(axes.next(), None | Some("100")) || axes.next().is_some() {
        return None;
    }
    let (offset, read) = rhs.split_once("thisComp.layer(")?;
    let offset = offset.trim_ascii();
    if !offset.is_empty() && !integer(offset.strip_suffix('+')?.trim_ascii()) {
        return None;
    }
    let (layer, read) = read.split_once(").effect(")?;
    let (effect, read) = read.split_once(")(")?;
    if !integer(effect) && quoted(effect).is_none() {
        return None;
    }
    let (control, tail) = read.split_once(')')?;
    if quoted(control)? != "Slider" {
        return None;
    }
    let tail = tail.strip_prefix(".value").unwrap_or(tail).trim_ascii();
    if !tail.is_empty() && !integer(tail.strip_prefix(['/', '*'])?.trim_ascii()) {
        return None;
    }
    quoted(layer)
}

impl Cache {
    pub(super) fn eval(
        &self,
        graph: &Graph,
        ctx: &EvalCtx,
        layer: &Layer,
        prop: &Property,
        value: &Value,
        evaluate: impl FnOnce() -> Result<Value, String>,
    ) -> Result<Value, String> {
        let decline = || self.declined.fetch_add(1, Ordering::Relaxed);
        let eligible = || {
            let Value::Vec3(v) = value else { return None };
            let source = &prop.expr.as_ref()?.text;
            if source.len() > 256 || ctx.comp_id != graph.root || ctx.reads.is_some() || !crate::runtime::FRAMES.with_borrow(Vec::is_empty) {
                return None;
            }
            let target = ctx.comp.layer_by_name(controller(source)?)?;
            // A nested expression could depend on its caller or exhaust a
            // shared budget. Never cache such reads, even after success.
            if target.id == layer.id || target.id.0 > (1 << 53) || target.props.any_prop(&mut Property::has_expression) {
                return None;
            }
            let path = layer.props.path_of(prop.uid)?;
            let resolver = crate::host::Resolver { ctx: *ctx, own: crate::host::Own { comp: ctx.comp_id.0, layer, prop, path } };
            graph.matches(&resolver).then_some((source, v.map(f64::to_bits)))
        };
        let Some((source, input)) = eligible() else {
            decline();
            return evaluate();
        };
        if let Ok(entries) = self.entries.lock()
            && let Some(sample) = entries.get(&ctx.time)
            && sample.source == *source
            && sample.input == input
        {
            self.hits.fetch_add(1, Ordering::Relaxed);
            return Ok(Value::Vec3(sample.output));
        }
        self.misses.fetch_add(1, Ordering::Relaxed);
        let result = evaluate()?;
        if let Value::Vec3(output) = &result
            && let Ok(mut entries) = self.entries.lock()
        {
            // Bound the shutter history independently of film length.
            if entries.len() >= 64 {
                entries.clear();
            }
            entries.insert(ctx.time, Sample { source: source.clone(), input, output: *output });
        }
        Ok(result)
    }
}
