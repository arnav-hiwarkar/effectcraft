//! What an expression asked the project for last time, answered before it runs again.
//!
//! A script stops at the first request without an answer and runs again from its start once that is
//! resolved (see [`crate::host`]): `thisComp.layer("Rig").effect("Size")("Slider")` ran once for
//! each step of the chain, on every frame. The requests hardly change between frames, so each
//! thread keeps the ones a property's last evaluation used. Only the requests are kept: every
//! evaluation resolves its own answers, and one the script does not ask for is never read.
//!
//! Only requests that cannot evaluate another expression are answered ahead ([`safe`]): one the
//! script no longer makes must not run anything, report a cycle or use up the budget.

use std::cell::RefCell;
use std::collections::HashMap;

use effectcraft_project::{Layer, Property};

use crate::host::{Req, Resolver, Secs};
use crate::runtime::{Answer, Frame};

/// Requests a thread keeps for all its expressions together, and for one of them.
const MAX_KEPT: usize = 1 << 16;
const MAX_EACH: usize = 1024;

/// The property: comp, layer and uid.
type Key = (u64, u64, u64);

struct Asked {
    text: String,
    /// The comp time they were asked at: a value read "now" is read at the new time instead.
    now: Secs,
    reqs: Vec<Req>,
}

#[derive(Default)]
struct Store {
    asked: HashMap<Key, Asked>,
    kept: usize,
}

thread_local! {
    static STORE: RefCell<Store> = RefCell::default();
}

fn key(resolver: &Resolver) -> Key {
    (resolver.own.comp, resolver.own.layer.id.0, resolver.own.prop.uid)
}

/// Whether reading `p` evaluates no expression. A separated Position reads its X, Y and Z.
pub(crate) fn plain(l: &Layer, p: &Property) -> bool {
    let axes = ["positionX", "positionY", "positionZ"];
    !p.has_expression()
        && (p.match_id != "position" || l.transform().is_none_or(|tr| axes.iter().all(|axis| tr.get(axis).is_none_or(|p| !p.has_expression()))))
}

/// Whether answering `req` at the expression's own time evaluates no other expression.
fn safe(resolver: &Resolver, req: &Req, now: Secs) -> bool {
    match req {
        Req::CompInfo { .. }
        | Req::CompByName { .. }
        | Req::LayerLookup { .. }
        | Req::LayerInfo { .. }
        | Req::Child { .. }
        | Req::Ancestor { .. }
        | Req::PropInfo { .. }
        | Req::Project
        | Req::SourceInfo { .. } => true,
        Req::Value { comp, layer, path, t, .. } | Req::Doc { comp, layer, path, t, .. } | Req::DocLayout { comp, layer, path, t, .. } => {
            *t == now && resolver.prop(*comp, *layer, path).is_some_and(|(l, p)| plain(l, p))
        }
        _ => false,
    }
}

/// Answer in `frame` what the expression `text` asked for the last time it ran here.
pub fn answer(resolver: &Resolver, text: &str, now: Secs, frame: &mut Frame) {
    // (taken out, so the store is not borrowed while the answers are resolved)
    let asked = STORE.with_borrow_mut(|s| {
        let asked = s.asked.remove(&key(resolver))?;
        s.kept = s.kept.saturating_sub(asked.reqs.len());
        Some(asked)
    });
    let Some(mut asked) = asked.filter(|a| a.text == text) else { return };
    for req in &mut asked.reqs {
        if let Req::Value { t, .. } | Req::Doc { t, .. } | Req::DocLayout { t, .. } = req
            && *t == asked.now
        {
            *t = now;
        }
        if !frame.memo.contains_key(req) && safe(resolver, req, now) {
            let (resp, keys) = resolver.for_frame(req);
            frame.memo.insert(req.clone(), Answer { resp, keys, asked: false, foreseen: true });
        }
    }
    asked.now = now;
    keep(key(resolver), asked);
}

/// Keep what `frame` was asked, when it differs from what was known: `missed` something, or was
/// given answers nobody read.
pub fn learn(resolver: &Resolver, text: &str, now: Secs, frame: &Frame, missed: bool) {
    if !missed && frame.memo.values().all(|a| a.asked || !a.foreseen) {
        return;
    }
    let reqs = frame.memo.iter().filter(|(req, a)| a.asked && safe(resolver, req, now)).map(|(req, _)| req.clone()).take(MAX_EACH).collect();
    keep(key(resolver), Asked { text: text.to_owned(), now, reqs });
}

fn keep(key: Key, asked: Asked) {
    STORE.with_borrow_mut(|s| {
        if s.kept + asked.reqs.len() > MAX_KEPT || s.asked.len() >= MAX_KEPT / 8 {
            *s = Store::default();
        }
        s.kept += asked.reqs.len();
        if let Some(old) = s.asked.insert(key, asked) {
            s.kept = s.kept.saturating_sub(old.reqs.len());
        }
    });
}
