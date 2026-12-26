//! A worker may answer an actual request inside Boa if it cannot invoke Boa
//! again. The immutable graph belongs to the export. No previous time, value
//! or guessed branch participates in the answer.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};

use effectcraft_keyframe::Value;
use effectcraft_project::{AutoOrient, ItemId, Layer, LayerId, LayerSource, Project, Property, Uid};
use effectcraft_render::{EvalCtx, ExprHost, NoFootage, RenderOpts, Renderer, SolidGrid};
use effectcraft_time::Tick;

use crate::host::{Req, Resolver, Resp, property_value, transform};
use crate::{Expressions, Input, evaluate_out, foresee, runtime, text_selector};

pub(crate) struct Graph {
    project: Arc<Project>,
    root: ItemId,
    indices: HashMap<LayerId, usize>,
    direct_transform: Vec<bool>,
    // Allocate slots only on the first solid query, then resolve each
    // requested source once across shutter samples and rendering workers.
    grids: OnceLock<Vec<GridSlot>>,
}

type GridSlot = OnceLock<Option<SolidGrid>>;

struct Planned {
    project: Arc<Project>,
    root: ItemId,
    graph: OnceLock<Option<Arc<Graph>>>,
    nested: RwLock<Nested>,
}

const MAX_GRAPH_LAYERS: usize = 16_384;

#[derive(Default)]
struct Nested {
    layers: usize,
    graphs: HashMap<ItemId, Option<Arc<Graph>>>,
}

impl Planned {
    fn graph_for(&self, ctx: &EvalCtx) -> Option<Arc<Graph>> {
        if ctx.comp_id == self.root {
            return self.graph.get_or_init(|| compile(&self.project, self.root)).clone();
        }
        // A precomp shares the job's host, but its layer indices and parent
        // chains belong to its own composition. Do not retain instance edits.
        let id = ctx.comp_id;
        if !std::ptr::eq(ctx.project, self.project.as_ref())
            || !ctx.property_overrides.is_empty()
            || !ctx.media_overrides.is_empty()
            || !std::ptr::eq(self.project.comp(id)?, ctx.comp)
        {
            return None;
        }
        if let Some(graph) = self.nested.read().ok()?.graphs.get(&id) {
            return graph.clone();
        }
        // Charge the entire nested cache at most one more root's worth of
        // layers. Compilation only reads metadata. No lock spans evaluation.
        let mut nested = self.nested.write().ok()?;
        if let Some(graph) = nested.graphs.get(&id) {
            return graph.clone();
        }
        let layers = nested.layers.checked_add(ctx.comp.layers.len())?;
        if layers > MAX_GRAPH_LAYERS || nested.graphs.len() >= 256 {
            return None;
        }
        let graph = compile(&self.project, id);
        nested.layers = layers;
        nested.graphs.insert(id, graph.clone());
        graph
    }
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
    if project.comp(root)?.layers.len() > MAX_GRAPH_LAYERS {
        return None;
    }
    // The queue attaches a host to ordinary jobs too. Do not scan a
    // composition unless it actually evaluates an expression.
    Some(Box::new(Planned { project: Arc::clone(project), root, graph: OnceLock::new(), nested: RwLock::default() }))
}

fn compile(project: &Arc<Project>, root: ItemId) -> Option<Arc<Graph>> {
    let comp = project.comp(root)?;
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
    Some(Arc::new(Graph { project: Arc::clone(project), root, indices, direct_transform, grids: OnceLock::new() }))
}

impl Graph {
    /// Resolver::prop can prefer the caller's own property over a path
    /// lookup. Exclude synthetic owners and collapsed instance overrides.
    pub(super) fn matches(&self, resolver: &Resolver<'_>) -> bool {
        let ctx = &resolver.ctx;
        let own = &resolver.own;
        ctx.comp_id == self.root
            && std::ptr::eq(ctx.project, self.project.as_ref())
            && self.project.comp(self.root).is_some_and(|c| std::ptr::eq(c, ctx.comp))
            && ctx.property_overrides.is_empty()
            && ctx.media_overrides.is_empty()
            && self.indices.get(&own.layer.id).is_some_and(|&i| std::ptr::eq(&ctx.comp.layers[i], own.layer))
            && own.layer.props.prop(&own.path).is_some_and(|p| std::ptr::eq(p, own.prop))
    }

    pub(super) fn answer(&self, req: &Req) -> Option<Resp> {
        let (comp, layer, t) = match req {
            Req::Value { comp, layer, t, .. } | Req::Xform { comp, layer, t } | Req::Sample { comp, layer, t, .. } => (*comp, *layer, f64::from_bits(*t)),
            _ => return None,
        };
        if comp != self.root.0 || !t.is_finite() {
            return None;
        }
        let comp = self.project.comp(self.root)?;
        let &i = self.indices.get(&LayerId(layer))?;
        let layer = comp.layers.get(i)?;
        if let Req::Sample { x, y, rx, ry, post, .. } = req {
            if !matches!(layer.source, LayerSource::Solid { .. }) {
                return None;
            }
            let grids = self.grids.get_or_init(|| (0..comp.layers.len()).map(|_| GridSlot::new()).collect());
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
        let ctx = EvalCtx::new(&self.project, self.root, comp, Tick::from_seconds_f64(t));
        match req {
            Req::Value { path, pre, .. } => {
                let prop = layer.props.prop(path)?;
                (*pre || foresee::plain(layer, prop)).then(|| property_value(&ctx, layer, prop, *pre))
            }
            Req::Xform { .. } if self.direct_transform[i] => Some(transform(ctx.layer_matrices(layer))),
            _ => None,
        }
    }
}

impl ExprHost for Planned {
    fn eval(&self, ctx: &EvalCtx, layer: &Layer, prop: &Property, value: &Value) -> Result<Value, String> {
        let Some(e) = &prop.expr else { return Ok(value.clone()) };
        let input = Input::property(self.graph_for(ctx));
        let out = evaluate_out(self, ctx, layer, prop, value, &e.text, input)?;
        runtime::to_value(&out, value)
    }

    fn cycles_through(&self, ctx: &EvalCtx, layer: &Layer, prop: &Property, watched: Uid) -> Option<bool> {
        Expressions.cycles_through(ctx, layer, prop, watched)
    }

    fn eval_text_selector(&self, ctx: &EvalCtx, layer: &Layer, prop: &Property, index: usize, total: usize, selector: [f64; 3]) -> Result<[f64; 3], String> {
        text_selector(self, ctx, layer, prop, [index as f64 + 1.0, total as f64], selector, self.graph_for(ctx))
    }
}
