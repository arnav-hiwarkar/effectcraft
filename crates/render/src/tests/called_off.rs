//! A software render called off while it draws ([`Renderer::stop_when_called_off`]).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use effectcraft_keyframe::Value;
use effectcraft_project::{Expression, Footage, ItemId, Layer, Node, Property};
use effectcraft_time::Tick;

use super::{add_effect_200, assert_same, cache_scene, setup, solid};
use crate::{CancellableFootage, EvalCtx, ExprHost, FootageSource, Image, LayerCache, NoFootage, RenderOpts, Renderer};

/// Calls the render off when a "trip" expression is evaluated, and counts the "count" ones.
#[derive(Default)]
struct Trip {
    cancel: Arc<AtomicBool>,
    counted: AtomicUsize,
}

impl ExprHost for Trip {
    fn eval(&self, _: &EvalCtx, _: &Layer, p: &Property, value: &Value) -> Result<Value, String> {
        match p.expr.as_ref().map(|e| e.text.as_str()) {
            Some("trip") => self.cancel.store(true, Ordering::SeqCst),
            Some("count") => drop(self.counted.fetch_add(1, Ordering::SeqCst)),
            _ => {}
        }
        Ok(value.clone())
    }
}

/// How often the "count" expressions of `layers` (top first) are evaluated in a render the "trip"
/// expression calls off.
fn evaluations(layers: &[&[&str]], stop: bool) -> usize {
    let (mut p, cid, comp) = setup();
    let mut made = vec![];
    for blurs in layers {
        let mut l = solid(&mut p, &comp, [0.2, 0.3, 0.4], 100, 50);
        for expr in *blurs {
            add_effect_200(&mut p, &mut l, "ec.blur.gaussian", &[("blurriness", Value::Scalar(3.0))]);
            let Some(Node::Group(g)) = l.props.sub_mut("effects").unwrap().children.last_mut() else { panic!("an effect") };
            g.prop_mut("blurriness").unwrap().expr = Some(Expression { text: (*expr).into(), enabled: true });
        }
        made.push(l);
    }
    p.comp_mut(cid).unwrap().layers = made.into();
    let trip = Trip::default();
    let footage = CancellableFootage { inner: &NoFootage, cancel: trip.cancel.clone(), pictured: None };
    let mut r = Renderer::new(&p, &footage, RenderOpts::default());
    r.expr = Some(&trip);
    r.stop_when_called_off = stop;
    r.comp_frame(cid, Tick::ZERO);
    assert!(trip.cancel.load(Ordering::SeqCst), "the render was called off");
    trip.counted.load(Ordering::SeqCst)
}

#[test]
fn a_called_off_render_does_not_start_the_next_effect() {
    let stack: &[&[&str]] = &[&["trip", "count"]];
    assert!(evaluations(stack, true) < evaluations(stack, false));
}

#[test]
fn a_called_off_render_does_not_start_the_next_layer() {
    let layers: &[&[&str]] = &[&["count"], &["trip"]];
    assert!(evaluations(layers, true) < evaluations(layers, false));
}

/// Calls the render off at the `after`th time it asks.
struct Countdown {
    after: usize,
    asked: AtomicUsize,
}

impl FootageSource for Countdown {
    fn frame(&self, _: ItemId, _: &Footage, _: Tick) -> Option<Arc<Image>> {
        None
    }
    fn called_off(&self) -> bool {
        self.asked.fetch_add(1, Ordering::SeqCst) >= self.after
    }
}

/// Wherever a render stops, a later one over the same layer cache draws what a fresh one does:
/// nothing unfinished was kept.
#[test]
fn a_render_stopped_anywhere_leaves_the_layer_cache_fit_for_the_next() {
    let (mut p, cid) = cache_scene();
    let comp = p.comp(cid).unwrap().clone();
    let mut grade = solid(&mut p, &comp, [1.0; 3], 200, 100);
    grade.switches.adjustment = true;
    add_effect_200(&mut p, &mut grade, "ec.color.tint", &[("white", Value::Color([0.2, 0.9, 0.4, 1.0]))]);
    let c = p.comp_mut(cid).unwrap();
    c.enable_motion_blur = true;
    c.layers.iter_mut().for_each(|l| l.switches.motion_blur = true);
    c.layers.insert(0, grade);

    let t = Tick::from_seconds_f64(0.5);
    let draw = |after: usize, stop: bool, cache: Option<&LayerCache>| {
        let footage = Countdown { after, asked: AtomicUsize::new(0) };
        let mut r = Renderer::new(&p, &footage, RenderOpts::default());
        r.cache = cache;
        r.stop_when_called_off = stop;
        let img = r.comp_frame(cid, t);
        (img, footage.asked.into_inner())
    };
    let fresh = draw(usize::MAX, false, None).0;
    let (whole, checks) = draw(usize::MAX, true, Some(&LayerCache::default()));
    assert_same(&whole, &fresh, "never called off");
    for after in 0..checks {
        let cache = LayerCache::default();
        draw(after, true, Some(&cache));
        assert_same(&draw(usize::MAX, true, Some(&cache)).0, &fresh, &format!("after a render stopped at check {after} of {checks}"));
    }
}
