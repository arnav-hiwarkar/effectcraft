//! A worker may answer an actual request inside Boa if it cannot invoke Boa
//! again. The immutable graph belongs to the export. No previous time, value
//! or guessed branch participates in the answer. EFFECTCRAFT_EXPR_SLIDER_CACHE=1
//! also shares uniform slider results at the identical root tick (see slider).

mod slider;

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use effectcraft_keyframe::Value;
use effectcraft_project::{AutoOrient, Comp, ItemId, Layer, LayerId, LayerSource, Project, Property, Uid};
use effectcraft_render::{EvalCtx, ExprHost, NoFootage, RenderOpts, Renderer, SolidGrid};
use effectcraft_time::Tick;

use crate::host::{Req, Resolver, Resp, property_value, source_dimensions, transform};
use crate::{Expressions, Input, evaluate_out, foresee, runtime, text_selector};

pub(crate) struct Graph {
    project: Arc<Project>,
    root: ItemId,
    main: CompSlot,
    others: OnceLock<HashMap<ItemId, CompSlot>>,
}

const MAX_LAYERS: usize = 16_384;
const MAX_ITEMS: usize = 16_384;
type CompSlot = OnceLock<Option<CompGraph>>;

struct CompGraph {
    indices: HashMap<LayerId, usize>,
    direct_transform: Vec<bool>,
    // Allocate slots only on the first solid query, then resolve each
    // requested source once across shutter samples and rendering workers.
    grids: OnceLock<Vec<GridSlot>>,
}

type GridSlot = OnceLock<Option<SolidGrid>>;

struct Planned {
    sliders: Option<slider::Cache>,
    graph: Arc<Graph>,
}

/// Local edges read by EvalCtx::local_matrix_par for a 2D layer. Opacity
/// does not enter the matrix. Include every separated Position axis.
fn local(layer: &Layer) -> bool {
    !layer.is_3d()
        && layer.auto_orient == AutoOrient::Off
        && layer.transform().is_some_and(|tr| {
            ["position", "positionX", "positionY", "positionZ", "anchor", "scale", "rotation"]
                .iter()
                .all(|name| tr.get(name).is_none_or(|p| !p.has_expression()))
        })
}

pub(super) fn plan(project: &Arc<Project>, root: ItemId) -> Option<Box<dyn ExprHost>> {
    plan_with_sliders(project, root, std::env::var("EFFECTCRAFT_EXPR_SLIDER_CACHE").as_deref() == Ok("1"))
}

pub(super) fn plan_with_sliders(project: &Arc<Project>, root: ItemId, enabled: bool) -> Option<Box<dyn ExprHost>> {
    if project.comp(root)?.layers.len() > MAX_LAYERS {
        return None;
    }
    // The queue attaches a host to ordinary jobs too. Do not scan a
    // composition unless it actually evaluates an expression.
    let graph = Graph { project: Arc::clone(project), root, main: CompSlot::new(), others: OnceLock::new() };
    let sliders = enabled.then(slider::Cache::default);
    Some(Box::new(Planned { graph: Arc::new(graph), sliders }))
}

fn compile(comp: &Comp) -> Option<CompGraph> {
    let mut indices = HashMap::with_capacity(comp.layers.len());
    for (i, layer) in comp.layers.iter().enumerate() {
        if indices.insert(layer.id, i).is_some() {
            return None;
        }
    }
    let local: Vec<_> = comp.layers.iter().map(local).collect();
    // Follow the same parent edges as world_matrix. Missing parents, cycles
    // and chains beyond the renderer's limit stay on the normal resolver.
    let direct_transform = (0..local.len())
        .map(|mut i| {
            for _ in 0..=64 {
                if !local[i] {
                    return false;
                }
                let Some(parent) = comp.layers[i].parent else { return true };
                let Some(&next) = indices.get(&parent) else { return false };
                i = next;
            }
            false
        })
        .collect();
    Some(CompGraph { indices, direct_transform, grids: OnceLock::new() })
}

impl Graph {
    // A nested renderer keeps the job host, and comp(name) can reach even
    // unrelated items. Index other comps only on first use, in project order
    // so worker scheduling cannot decide which ones fit the extra budget.
    fn other_slots(&self) -> HashMap<ItemId, CompSlot> {
        let mut slots = HashMap::new();
        if self.project.items.len() > MAX_ITEMS {
            return slots;
        }
        let mut remaining = MAX_LAYERS;
        for (&id, item) in &self.project.items {
            let Some(comp) = item.as_comp() else { continue };
            if id != self.root && !comp.layers.is_empty() && comp.layers.len() <= remaining {
                remaining -= comp.layers.len();
                slots.insert(id, CompSlot::new());
            }
        }
        slots
    }

    fn lookup(&self, id: ItemId) -> Option<(&Comp, &CompGraph)> {
        let comp = self.project.comp(id)?;
        let slot = if id == self.root { &self.main } else { self.others.get_or_init(|| self.other_slots()).get(&id)? };
        Some((comp, slot.get_or_init(|| compile(comp)).as_ref()?))
    }

    /// Resolver::prop can prefer the caller's own property over a path
    /// lookup. Exclude synthetic owners and collapsed instance overrides.
    pub(super) fn matches(&self, resolver: &Resolver<'_>) -> bool {
        let ctx = &resolver.ctx;
        let own = &resolver.own;
        if !std::ptr::eq(ctx.project, self.project.as_ref()) || !ctx.property_overrides.is_empty() || !ctx.media_overrides.is_empty() {
            return false;
        }
        let Some((comp, graph)) = self.lookup(ctx.comp_id) else { return false };
        std::ptr::eq(comp, ctx.comp)
            && graph.indices.get(&own.layer.id).is_some_and(|&i| std::ptr::eq(&comp.layers[i], own.layer))
            && own.layer.props.prop(&own.path).is_some_and(|p| std::ptr::eq(p, own.prop))
    }

    pub(super) fn answer(&self, req: &Req) -> Option<Resp> {
        let (comp, layer, t) = match req {
            Req::Value { comp, layer, t, .. }
            | Req::Xform { comp, layer, t }
            | Req::SourceTime { comp, layer, t }
            | Req::SourceRect { comp, layer, t, .. }
            | Req::Sample { comp, layer, t, .. } => (*comp, *layer, f64::from_bits(*t)),
            _ => return None,
        };
        if !t.is_finite() {
            return None;
        }
        let id = ItemId(comp);
        let (comp, graph) = self.lookup(id)?;
        let &i = graph.indices.get(&LayerId(layer))?;
        let layer = comp.layers.get(i)?;
        if let Req::Sample { x, y, rx, ry, post, .. } = req {
            if !matches!(layer.source, LayerSource::Solid { .. }) {
                return None;
            }
            let grids = graph.grids.get_or_init(|| (0..comp.layers.len()).map(|_| GridSlot::new()).collect());
            let grid = grids.get(i)?.get_or_init(|| {
                let opts = RenderOpts { motion_blur: false, ..Default::default() };
                Renderer::new(&self.project, &NoFootage, opts).solid_grid(layer)
            });
            let point = [*x, *y].map(f64::from_bits);
            let radius = [*rx, *ry].map(f64::from_bits);
            let rgba = crate::sample::uniform(grid.as_ref()?, layer, point, radius, *post)?;
            return Some(Resp::nums(rgba.map(f64::from)));
        }
        // This context deliberately has no script host. Every accepted edge
        // must be independent of it, including the pre-expression self read.
        let ctx = EvalCtx::new(&self.project, id, comp, Tick::from_seconds_f64(t));
        match req {
            Req::Value { path, pre, .. } => {
                let prop = layer.props.prop(path)?;
                (*pre || foresee::plain(layer, prop)).then(|| property_value(&ctx, layer, prop, *pre))
            }
            Req::Xform { .. } if graph.direct_transform[i] => Some(transform(ctx.layer_matrices(layer))),
            // Use the renderer's exact stretch, protected-region and key
            // mapping. A scripted remap must still run outside this VM.
            Req::SourceTime { .. } if layer.props.get("timeRemap").is_none_or(|p| foresee::plain(layer, p)) => {
                Some(Resp::Num(ctx.source_time(layer).seconds()))
            }
            Req::SourceRect { .. } => match layer.source {
                LayerSource::Solid { .. } | LayerSource::Footage { .. } | LayerSource::Comp { .. } | LayerSource::Null => {
                    Some(Resp::nums(source_dimensions(&ctx, layer)))
                }
                _ => None,
            },
            _ => None,
        }
    }
}

impl ExprHost for Planned {
    fn preserves_scalar(&self, prop: &Property) -> bool {
        // The bare script binding reads the pre-expression scalar. Even
        // an evaluation error restores exactly that value in EvalCtx.
        let Some(e) = &prop.expr else { return false };
        let Value::Scalar(base) = prop.value else { return false };
        if !e.enabled || e.text.len() > 32 || !base.is_finite() {
            return false;
        }
        let text = e.text.trim_ascii();
        if matches!(text, "value" | "value;") {
            return true;
        }
        // A static literal is safe only when fallback agrees too. Accept
        // canonical decimal integers, excluding JS legacy octal syntax.
        prop.keys.is_empty()
            && text.len() <= 3
            && !text.is_empty()
            && (text.len() == 1 || !text.starts_with('0'))
            && text.bytes().all(|b| b.is_ascii_digit())
            && text.parse::<u16>().is_ok_and(|n| f64::from(n).to_bits() == base.to_bits())
    }

    fn eval(&self, ctx: &EvalCtx, layer: &Layer, prop: &Property, value: &Value) -> Result<Value, String> {
        let Some(e) = &prop.expr else { return Ok(value.clone()) };
        let evaluate = || {
            let out = evaluate_out(self, ctx, layer, prop, value, &e.text, Input::property(Some(&self.graph)))?;
            runtime::to_value(&out, value)
        };
        match &self.sliders {
            Some(cache) => cache.eval(&self.graph, ctx, layer, prop, value, evaluate),
            None => evaluate(),
        }
    }

    fn cycles_through(&self, ctx: &EvalCtx, layer: &Layer, prop: &Property, watched: Uid) -> Option<bool> {
        Expressions.cycles_through(ctx, layer, prop, watched)
    }

    fn eval_text_selector(&self, ctx: &EvalCtx, layer: &Layer, prop: &Property, index: usize, total: usize, selector: [f64; 3]) -> Result<[f64; 3], String> {
        text_selector(self, ctx, layer, prop, Input::selector(index, total, selector, Some(&self.graph)))
    }
}
