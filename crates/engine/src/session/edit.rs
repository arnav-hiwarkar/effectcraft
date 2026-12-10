use std::collections::HashSet;

use super::{Arc, EditorState, EngineError, Event, History, ItemId, Project, Result, Session, camera_track, commands, roto, warp};

impl Session {
    /// Apply an undoable edit. `merge`: consecutive edits with the same key fold into one step.
    ///
    /// Every edit is an external boundary for the on-canvas text editor: if it replaced the
    /// document the editor is showing, the selection is clamped and the editor gets a fresh IME
    /// epoch. The editor's own typing goes through `edit_text_doc`, which owns that
    /// document and must not treat its own keystrokes as a replacement.
    pub fn edit<T>(&mut self, label: &str, merge: Option<&str>, f: impl FnOnce(&mut Project, &mut EditorState) -> Result<T>) -> Result<T> {
        self.edit_once(label, merge, true, f)
    }

    /// [`Session::edit`] for the on-canvas editor's own text changes. Its document is the one
    /// the editor owns, so a change here is typing, not a replacement behind the IME's back.
    pub(crate) fn edit_text_doc<T>(&mut self, label: &str, merge: Option<&str>, f: impl FnOnce(&mut Project, &mut EditorState) -> Result<T>) -> Result<T> {
        self.edit_once(label, merge, false, f)
    }

    fn edit_once<T>(&mut self, label: &str, merge: Option<&str>, external: bool, f: impl FnOnce(&mut Project, &mut EditorState) -> Result<T>) -> Result<T> {
        let mut f = Some(f);
        let mut out = None;
        self.edit_dyn(label, merge, external, &mut |p, st| {
            if let Some(f) = f.take() {
                out = Some(f(p, st)?);
            }
            Ok(())
        })?;
        out.ok_or_else(|| EngineError::Other(String::new()))
    }

    fn edit_dyn(&mut self, label: &str, merge: Option<&str>, external: bool, f: &mut dyn FnMut(&mut Project, &mut EditorState) -> Result<()>) -> Result<()> {
        let edited = if external { commands::text_edit::active_editor_snapshot(self) } else { None };
        self.edit_inner(label, merge, f)?;
        if external {
            commands::text_edit::after_external_change(self, edited.as_ref());
        }
        Ok(())
    }

    /// The shared body of [`Session::edit`] and [`Session::edit_text_doc`].
    ///
    /// Runs `f` on a clone of the project and editor state, then synchronizes derived data (global
    /// light and Essential Graphics), queues invalidated Warp Stabilizer/camera-tracker work and
    /// Roto Brush instances needing re-propagation in the `*_pending` lists. If the clone has the same
    /// content the project and history are left as they were (only editor-state changes from `f`
    /// are kept) and no revision is bumped; otherwise the previous project is recorded as an
    /// undo step under `label`, unless it merges with the current merge key (then the redo branch
    /// is dropped). An `Err` from `f` propagates with the session unchanged.
    fn edit_inner(&mut self, label: &str, merge: Option<&str>, f: &mut dyn FnMut(&mut Project, &mut EditorState) -> Result<()>) -> Result<()> {
        if self.script_ui.render_host.is_some() {
            return Err(EngineError::Other(crate::scriptui::RENDER_WAIT_MESSAGE.into()));
        }
        let before = self.project.clone();
        let mut p = (*self.project).clone();
        let mut st = self.state.clone();
        f(&mut p, &mut st)?;
        // Layer styles: one Global Light per comp, whichever layer edited it.
        effectcraft_project::styles::sync_global_light(&before, &mut p);
        // The passes below visit the comps this edit can affect, or every comp when the state
        // before it was not one an edit synchronized.
        let comps = edit_scope(self.history.reconciled.as_ref(), &before, &p).unwrap_or_else(|| p.comps().map(|(id, _)| *id).collect());
        let held = comp_allocations(&p, &comps);
        // Essential Properties of precomp layers follow their comps' Essential Graphics.
        effectcraft_project::essential::sync_comps(&before, &mut p, &comps);
        // Every template instance has an identity, so a caller can tell when its instance is gone.
        effectcraft_project::essential::assign_instance_ids_in(&mut p, &comps);
        // Warp Stabilizer analyses made from other frames are cleared (and queued again).
        for w in warp::invalidate(&before, &mut p, &comps) {
            if !self.warp_pending.contains(&w) {
                self.warp_pending.push(w);
            }
        }
        // So are 3D Camera Tracker tracks (and solves made with other settings).
        for w in camera_track::invalidate(&before, &mut p, &comps) {
            if !self.camera_pending.contains(&w) {
                self.camera_pending.push(w);
            }
        }
        // Roto Brush Input Keys follow the frames; edited instances propagate again.
        for r in roto::sync(&before, &mut p, &comps) {
            if !self.roto_pending.contains(&r) {
                self.roto_pending.push(r);
            }
        }
        // Nothing changed (a value set to what it already was): no undo step, not modified.
        if p.same_content(&before) {
            self.state = st;
            return Ok(());
        }
        let same = merge.is_some() && merge.map(str::to_string) == self.history.merge_key;
        if !same {
            // Undone steps aren't lost: they stay in the History panel as a branch.
            let levels = self.prefs.general.undo_levels.max(1) as usize;
            self.history.record(label, before, levels);
        } else {
            self.history.abandon_redo(&before);
        }
        self.history.merge_key = merge.map(str::to_string);
        self.project = Arc::new(p);
        self.state = st;
        self.bump();
        let unsettled = written_comps(&self.project, held);
        self.history.reconciled = Some(crate::history::Reconciled { project: Arc::downgrade(&self.project), unsettled });
        Ok(())
    }

    /// Note a change to the on-canvas editor's committed text or session.
    ///
    /// Frontends compare this with [`commands::text_edit::ime_stamp_revision`]; an unrelated
    /// project change must not advance it.
    pub(crate) fn note_text_edit_change(&mut self) {
        // Checked process-wide allocation: a stamp is never wrapped or reused. On exhaustion
        // keep the previous value; an unavailable before/after pair then compares equal and
        // earns no receipt instead of accepting a stale revision.
        if let Some(revision) = commands::text_edit::next_ime_revision() {
            self.ime_revision = self.ime_revision.max(revision);
        }
    }

    pub fn bump(&mut self) {
        self.revision += 1;
        // A Cryptomatte probe is keyed by the revision: an older one never answers again.
        self.drop_crypto_probe();
        // Back at the saved state (undo, redo, a history jump or a rolled-back batch).
        if Arc::ptr_eq(&self.project, &self.saved_project) {
            self.saved_revision = self.revision;
        }
        self.refresh_aux_footage();
        self.events.push(Event::ProjectChanged { revision: self.revision });
    }

    /// Set a comp's Resolution. As in After Effects it is saved with the project (which becomes
    /// modified) but is no undo step, and it changes no pixels: the comp's cached frames stay
    /// valid ([`effectcraft_project::Comp::same_pixels`]).
    pub fn set_resolution(&mut self, comp: ItemId, r: effectcraft_project::Resolution) -> Result<()> {
        if self.script_ui.render_host.is_some() {
            return Err(EngineError::Other(crate::scriptui::RENDER_WAIT_MESSAGE.into()));
        }
        if self.project.comp(comp).ok_or(EngineError::NoComp)?.resolution == r {
            return Ok(());
        }
        Arc::make_mut(&mut self.project).comp_mut(comp).ok_or(EngineError::NoComp)?.resolution = r;
        self.bump();
        Ok(())
    }

    /// Keep what lives outside the undo history (each comp's Resolution) as it is in `from`, the
    /// project before undo, redo or a history jump restored another state.
    pub(crate) fn keep_view_settings(&mut self, from: &Project) {
        let keep: Vec<(ItemId, effectcraft_project::Resolution)> =
            self.project.comps().filter_map(|(id, c)| from.comp(*id).map(|f| (*id, f.resolution)).filter(|(_, r)| *r != c.resolution)).collect();
        if keep.is_empty() {
            return;
        }
        let p = Arc::make_mut(&mut self.project);
        for (id, r) in keep {
            if let Some(c) = p.comp_mut(id) {
                c.resolution = r;
            }
        }
    }

    /// Undoes one step: the current project goes onto the redo stack, per-comp Resolution is kept
    /// as it was, the merge key is cleared, selections are sanitized for the replaced state (the
    /// on-canvas editor gets a new IME epoch only when its own document changed) and the session is
    /// bumped. Returns `false`, changing nothing, when there is nothing to undo.
    pub fn undo(&mut self) -> bool {
        if self.script_ui.render_host.is_some() {
            return false;
        }
        let Some((label, p)) = self.history.undo.pop() else { return false };
        let edited = commands::text_edit::active_editor_snapshot(self);
        let probe = commands::kept_crypto_probe(self);
        let cur = std::mem::replace(&mut self.project, p);
        self.keep_view_settings(&cur);
        self.history.merge_key = None;
        self.sanitize_after_replacement(edited.as_ref());
        self.bump();
        commands::keep_crypto_probe(self, probe, &cur);
        self.history.redo.push((label, cur));
        true
    }

    /// Redoes one step: the current project goes back onto the undo stack, per-comp Resolution is
    /// kept, the merge key is cleared, selections are sanitized for the replaced state (a changed
    /// text document starts a new IME epoch) and the session is bumped. Returns `false`, changing
    /// nothing, when there is nothing to redo.
    pub fn redo(&mut self) -> bool {
        if self.script_ui.render_host.is_some() {
            return false;
        }
        let Some((label, p)) = self.history.redo.pop() else { return false };
        let edited = commands::text_edit::active_editor_snapshot(self);
        let probe = commands::kept_crypto_probe(self);
        let cur = std::mem::replace(&mut self.project, p);
        self.keep_view_settings(&cur);
        self.history.merge_key = None;
        self.sanitize_after_replacement(edited.as_ref());
        self.bump();
        commands::keep_crypto_probe(self, probe, &cur);
        self.history.undo.push((label, cur));
        true
    }

    pub fn is_dirty(&self) -> bool {
        self.revision != self.saved_revision
    }

    /// The project as it is now is the saved one (after opening or saving it).
    pub fn mark_saved(&mut self) {
        self.saved_project = self.project.clone();
        self.saved_revision = self.revision;
    }

    /// The project has changes its file doesn't (a session restored with unsaved changes): it
    /// stays modified until it is saved, whatever is undone.
    pub fn mark_unsaved(&mut self) {
        self.saved_project = Arc::new(Project::default());
        self.bump();
    }

    /// Replace the whole project (open/new), resetting history and state.
    pub fn replace_project(&mut self, mut p: Project, path: Option<String>) {
        // Work still running for the closed project stops reading it (see `project_closed`).
        self.project_closed.store(true, std::sync::atomic::Ordering::SeqCst);
        self.project_closed = Arc::default();
        if self.stop_render()
            && let Some(mut job) = self.render_job.take()
        {
            // Let the worker notice the cancel; its updates refer to the old project.
            job.wait();
        }
        self.render_job = None;
        self.last_render_item = None;
        self.stored_paths = Default::default();
        self.stop_track();
        self.track_job = None;
        self.stop_mask_track();
        self.mask_job = None;
        self.stop_warp();
        self.warp_job = None;
        self.warp_pending.clear();
        self.stop_camera();
        self.camera_job = None;
        self.camera_pending.clear();
        self.stop_roto();
        self.roto_job = None;
        self.roto_pending.clear();
        self.drop_tasks();
        self.script_ui.project_epoch = self.script_ui.project_epoch.wrapping_add(1);
        p.fix_next_id();
        let lost = upgrade_effects(&mut p);
        // The instances of the new project have identities of their own: no caller holds one yet.
        // An in-memory snapshot (a clone of a project in use) may carry identities; drop them so
        // none outlives the replacement.
        p.instance_ids = Default::default();
        effectcraft_project::essential::assign_instance_ids(&mut p);
        // Let go of what the closed project's footage and proxies decoded (frames, decoders,
        // models), and of what the new project's files decoded under an earlier project: the
        // media layer keys them by path, and the files may have changed since (#1070).
        for f in super::render::project_footage(&self.project).chain(super::render::project_footage(&p)) {
            super::render::forget_files(self.footage.as_ref(), f);
        }
        self.drop_crypto_probe();
        self.layer_cache.clear();
        // A project an agent opens reads its footage only inside the agent folders; the next one
        // the person opens reads it as before. Reverting the agent's project to its own file (also
        // the reload after it changed on disk) keeps the agent's limits.
        let agents_project_again = self.unconfined_footage.is_some() && self.reverting;
        let own = self.unconfined_footage.take();
        match (self.agent_footage.clone(), own) {
            (Some(wrap), own) => {
                let own = own.unwrap_or_else(|| self.footage.clone());
                self.footage = wrap(own.clone());
                self.unconfined_footage = Some(own);
            }
            (None, Some(own)) if agents_project_again => self.unconfined_footage = Some(own),
            (None, Some(own)) => self.footage = own,
            (None, None) => {}
        }
        self.project = Arc::new(p);
        // The set of footage effects read the channels of is sent again, even when it is empty.
        self.aux_footage = None;
        self.aux_needs = None;
        self.history = History::default();
        let same_project_reload = self.reverting && path.is_some() && self.path == path;
        // Clear inputs now, before another edit can reuse a layer ID discarded by Revert.
        let project = &self.project;
        let mut layer_ids = None;
        self.state.clear_effect_clipboard_layer_references(|id| {
            if !same_project_reload {
                return true;
            }
            let existing = layer_ids.get_or_insert_with(|| project.comps().flat_map(|(_, comp)| comp.layers.iter().map(|l| l.id.0)).collect::<HashSet<_>>());
            !existing.contains(&id)
        });
        self.state = EditorState {
            view_layout: 1,
            effect_clipboard: std::mem::take(&mut self.state.effect_clipboard),
            effect_clipboard_cleared_layer_references: self.state.effect_clipboard_cleared_layer_references,
            ..Default::default()
        };
        self.path = path;
        // The stamp is installed by the caller that actually read the file (file.open), from
        // the stamp observed with those bytes. New/demo projects have no file stamp.
        self.project_stamp = None;
        self.project_stamp_unverified = false;
        self.bump();
        self.mark_saved();
        // (channel selection can't be animated, as in After Effects: a document that animated it
        // keeps its first value; said once, not as an error)
        if !lost.is_empty() {
            log::warn!("channel selection is static: keyframes or expressions dropped on {}", lost.join("; "));
            self.toast(format!("Channel selection can't be animated: kept the first value of {}", lost.join(", ")));
        }
        // The viewers' RAM preview shows the closed project's frames, whose comp ids can collide
        // with the new project's.
        self.events.push(Event::PurgeCaches);
        let first = self.project.comps().next().map(|(id, _)| *id);
        if let Some(c) = first {
            self.open_comp(c);
        }
    }
}

/// The comps an edit from `before` to `p` can affect, sorted: the comps it changed, added or
/// removed, those the synchronization of `before` left unsettled, and every comp using one of them
/// or a changed footage or solid item ([`effectcraft_project::essential::comps_using`]). `None`
/// when `before` is not the state the last edit synchronized, or the edit changed project-wide
/// settings: then every comp is synchronized, which also repairs derived data a file or an
/// outside change left stale.
fn edit_scope(reconciled: Option<&crate::history::Reconciled>, before: &Arc<Project>, p: &Project) -> Option<Vec<ItemId>> {
    let reconciled = reconciled.filter(|r| r.is(before))?;
    if p.schema != before.schema || p.settings != before.settings {
        return None;
    }
    let same = |a: &effectcraft_project::Item, b: &effectcraft_project::Item| {
        let kind = match (&a.kind, &b.kind) {
            (effectcraft_project::ItemKind::Comp(x), effectcraft_project::ItemKind::Comp(y)) => Arc::ptr_eq(x, y),
            (x, y) => x == y,
        };
        kind && a.name == b.name && a.label == b.label && a.comment == b.comment && a.parent == b.parent && a.proxy == b.proxy
    };
    let changed = p.items.iter().filter(|&(id, it)| before.items.get(id).is_none_or(|b| !same(b, it))).map(|(id, _)| *id);
    let removed = before.items.keys().filter(|&id| !p.items.contains_key(id)).copied();
    let seeds: Vec<ItemId> = changed.chain(removed).chain(reconciled.unsettled.iter().copied()).collect();
    Some(effectcraft_project::essential::comps_using(p, seeds))
}

/// A write through `Arc::make_mut` leaves these weak handles pointing at the old allocations,
/// without keeping a second strong reference to a comp that the edit has already copied.
fn comp_allocations(p: &Project, comps: &[ItemId]) -> Vec<(ItemId, std::sync::Weak<effectcraft_project::Comp>)> {
    comps
        .iter()
        .filter_map(|id| match &p.items.get(id)?.kind {
            effectcraft_project::ItemKind::Comp(c) => Some((*id, Arc::downgrade(c))),
            _ => None,
        })
        .collect()
}

/// The comps of `held` that `p` no longer shares: the synchronization wrote them.
fn written_comps(p: &Project, held: Vec<(ItemId, std::sync::Weak<effectcraft_project::Comp>)>) -> Vec<ItemId> {
    held.into_iter()
        .filter(
            |(id, c)| !matches!(p.items.get(id).map(|i| &i.kind), Some(effectcraft_project::ItemKind::Comp(now)) if std::ptr::eq(c.as_ptr(), Arc::as_ptr(now))),
        )
        .map(|(id, _)| id)
        .collect()
}

/// Bring effect instances saved by earlier versions up to date with the effect registry
/// (renamed / regrouped / added parameters, reordered popups; see
/// [`effectcraft_effects::migrate`]), and a project from before
/// [`effectcraft_project::SCHEMA_EFFECT_SPACE`] into effect space
/// ([`effectcraft_effects::migrate::to_effect_space`]). Shape path operations get the
/// properties added since ([`effectcraft_project::build::upgrade_shape_contents`]). Stamps the
/// current schema. Channel-selection parameters are made static
/// ([`effectcraft_effects::migrate::static_channel_params`]); returns what lost its animation
/// (`Layer: Effect: Parameter`).
#[must_use = "what lost its animation is reported to the user"]
pub fn upgrade_effects(p: &mut Project) -> Vec<String> {
    let mut lost = vec![];
    let to_effect_space = p.schema < effectcraft_project::SCHEMA_EFFECT_SPACE;
    // Schema-1 points used the source domain. Keep that historical origin independent of
    // the current renderer's composition-space policy for effected shapes.
    let mut bounds = std::collections::HashMap::new();
    for (cid, c) in p.comps() {
        for l in &c.layers {
            bounds.insert((*cid, l.id), effectcraft_render::source_effect_bounds(p, c, l));
        }
    }
    let mut next = p.next_id;
    for (cid, it) in p.items.iter_mut() {
        let effectcraft_project::ItemKind::Comp(c) = &mut it.kind else { continue };
        for l in &mut std::sync::Arc::make_mut(c).layers {
            let (size, origin) = bounds.get(&(*cid, l.id)).copied().unwrap_or(([100.0, 100.0], [0.0; 2]));
            // Effect space starts at the bounds' top-left: positions move by minus that corner.
            // Adjustment layers run their effects on the comp below as it is: nothing moves.
            let shift = |o: [f64; 2]| [-o[0], -o[1]];
            let d = if l.switches.adjustment { [0.0; 2] } else { shift(origin) };
            let clone_d = |src: Option<u64>| match src {
                Some(id) => bounds.get(&(*cid, effectcraft_project::LayerId(id))).map_or([0.0; 2], |b| shift(b.1)),
                None => d,
            };
            if let Some(contents) = l.props.sub_mut("contents") {
                effectcraft_project::build::upgrade_shape_contents(&mut effectcraft_project::build::Ids(&mut next), contents);
            }
            let Some(fx) = l.props.sub_mut("effects") else { continue };
            for n in &mut fx.children {
                let effectcraft_project::Node::Group(g) = n else { continue };
                let effectcraft_project::GroupKind::Effect { effect } = &g.kind else { continue };
                if let Some(spec) = effectcraft_effects::find(effect) {
                    effectcraft_effects::migrate::upgrade_instance(spec, g, &mut effectcraft_project::build::Ids(&mut next), size);
                    if to_effect_space {
                        effectcraft_effects::migrate::to_effect_space(spec, g, size, d, &clone_d);
                    }
                    for name in effectcraft_effects::migrate::static_channel_params(spec, g) {
                        lost.push(format!("{}: {}: {name}", l.name, g.name));
                    }
                }
            }
        }
    }
    p.next_id = next;
    p.schema = effectcraft_project::SCHEMA_VERSION;
    lost
}

#[cfg(test)]
mod tests {
    use effectcraft_project::essential::{self, EgControl, EgKind, EssentialGraphics};
    use effectcraft_project::{Comp, ItemId, ItemKind, LayerSource, Solid, Value, build};
    use effectcraft_time::{FrameRate, Tick};
    use serde_json::json;

    use super::{Arc, Project, Session, edit_scope};
    use crate::history::Reconciled;

    #[test]
    fn editing_a_200_layer_comp_preserves_undo_and_redo_across_no_ops() {
        let mut project = Project::default();
        let mut comp = Comp::new(64, 64, FrameRate::FPS_30, Tick::from_seconds_f64(1.0));
        for index in 0..200 {
            let layer = build::layer(&mut project, &comp, &format!("Layer {index}"), LayerSource::Null, (64, 64), None);
            comp.layers.push(layer);
        }
        let comp_id = project.add_item("Main", Default::default(), None, ItemKind::Comp(comp.into()));
        let mut session = Session::new();
        session.replace_project(project, None);
        let before = session.project.clone();
        let name = before.comp(comp_id).unwrap().layers[100].name.clone();

        session
            .edit("Rename layer", None, |project, _| {
                project.comp_mut(comp_id).unwrap().layers[100].name = "Renamed".into();
                Ok(())
            })
            .unwrap();
        let after = session.project.clone();
        assert_eq!(after.comp(comp_id).unwrap().layers[100].name, "Renamed");
        assert!(session.is_dirty());

        let no_op = |session: &mut Session| {
            let project_before = session.project.clone();
            let revision = session.revision;
            session
                .edit("Keep layer name", None, |project, _| {
                    let layer = &mut project.comp_mut(comp_id).unwrap().layers[100];
                    layer.name = layer.name.clone();
                    Ok(())
                })
                .unwrap();
            assert!(Arc::ptr_eq(&session.project, &project_before));
            assert_eq!(session.revision, revision);
        };
        no_op(&mut session);
        assert!(session.undo());
        assert_eq!(session.project.comp(comp_id).unwrap().layers[100].name, name);
        assert!(!session.is_dirty());
        assert!(!session.undo());
        no_op(&mut session);
        assert!(session.redo());
        assert!(session.project.same_content(&after));
        assert!(session.is_dirty());
        assert!(!session.redo());
    }

    /// The id of the one control each template comp exposes (its first layer's Opacity).
    const CONTROL: u64 = 1;

    /// A 20-comp project of 200 layers (10 per comp). Template `a` exposes its first layer's
    /// Opacity and comp `b` instances it; `c` nests `b`. Comp `d` uses solid `solid` and `e`
    /// nests `d`. Template `t` is instanced by comp `u`, which nothing above uses. The other 13
    /// comps hold nulls. Instance groups are in step, as an edit leaves them.
    struct Fixture {
        project: Project,
        a: ItemId,
        b: ItemId,
        c: ItemId,
        d: ItemId,
        e: ItemId,
        solid: ItemId,
        u: ItemId,
        nulls: Vec<ItemId>,
    }

    fn comp_of(project: &mut Project, name: &str, first: LayerSource) -> ItemId {
        let mut comp = Comp::new(64, 64, FrameRate::FPS_30, Tick::from_seconds_f64(1.0));
        for index in 0..10 {
            let source = if index == 0 { first.clone() } else { LayerSource::Null };
            let layer = build::layer(project, &comp, &format!("{name} {index}"), source, (64, 64), None);
            comp.layers.push(layer);
        }
        project.add_item(name, Default::default(), None, ItemKind::Comp(comp.into()))
    }

    fn template(project: &mut Project, name: &str) -> ItemId {
        let id = comp_of(project, name, LayerSource::Null);
        let comp = project.comp_mut(id).unwrap();
        let layer = &comp.layers[0];
        let prop = layer.props.prop("transform/opacity").unwrap().uid;
        let control = EgControl { id: CONTROL, name: "Opacity".into(), kind: EgKind::Property { layer: layer.id, prop, links: vec![] }, as_type: None };
        comp.essential = Some(EssentialGraphics { name: name.into(), controls: vec![control] });
        id
    }

    fn fixture() -> Fixture {
        let mut project = Project::default();
        let a = template(&mut project, "A");
        let b = comp_of(&mut project, "B", LayerSource::Comp { item: a });
        let c = comp_of(&mut project, "C", LayerSource::Comp { item: b });
        let solid = project.add_item("Solid", Default::default(), None, ItemKind::Solid(Solid { color: [1.0; 3], width: 64, height: 64, pixel_aspect: 1.0 }));
        let d = comp_of(&mut project, "D", LayerSource::Solid { item: solid });
        let e = comp_of(&mut project, "E", LayerSource::Comp { item: d });
        let t = template(&mut project, "T");
        let u = comp_of(&mut project, "U", LayerSource::Comp { item: t });
        let nulls = (0..13).map(|i| comp_of(&mut project, &format!("N{i}"), LayerSource::Null)).collect();
        essential::sync_project(&project.clone(), &mut project);
        assert_eq!(project.comps().count(), 20);
        assert_eq!(project.comps().map(|(_, c)| c.layers.len()).sum::<usize>(), 200);
        Fixture { project, a, b, c, d, e, solid, u, nulls }
    }

    fn instance_value(project: &Project, comp: ItemId) -> Option<Value> {
        let layer = &project.comp(comp)?.layers[0];
        Some(essential::group(layer)?.get(&essential::match_id(CONTROL))?.value.clone())
    }

    fn set_opacity(project: &mut Project, comp: ItemId, v: f64) {
        project.comp_mut(comp).unwrap().layers[0].props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(v);
    }

    /// Drops comp `u`'s instance group: derived data a full synchronization restores.
    fn drop_instance_group(project: &mut Project, u: ItemId) {
        let layer = &mut project.comp_mut(u).unwrap().layers[0];
        layer.props.children.retain(|n| n.match_id() != essential::GROUP);
    }

    fn session(project: Project) -> Session {
        let mut s = Session::new();
        s.replace_project(project, None);
        s
    }

    /// Edits both sessions alike; `full` is first made to forget the state it synchronized.
    fn edit_both(scoped: &mut Session, full: &mut Session, f: impl Fn(&mut Project)) {
        full.history.reconciled = None;
        for s in [&mut *scoped, &mut *full] {
            s.edit("Edit", None, |p, _| {
                f(p);
                Ok(())
            })
            .unwrap();
        }
        assert!(scoped.project.same_content(&full.project));
        assert_eq!(scoped.warp_pending, full.warp_pending);
        assert_eq!(scoped.camera_pending, full.camera_pending);
        assert_eq!(scoped.roto_pending, full.roto_pending);
    }

    #[test]
    fn scoped_edits_match_the_full_synchronization_on_a_20_comp_project() {
        let fx = fixture();
        let (mut scoped, mut full) = (session(fx.project.clone()), session(fx.project.clone()));
        // The first edit after opening synchronizes everything; later ones are scoped.
        edit_both(&mut scoped, &mut full, |p| p.comp_mut(fx.nulls[0]).unwrap().layers[1].name = "Warm".into());
        let ids = |s: &Session| {
            (
                s.project.instance_ids.get(fx.b, s.project.comp(fx.b).unwrap().layers[0].id),
                s.project.instance_ids.get(fx.u, s.project.comp(fx.u).unwrap().layers[0].id),
            )
        };
        let (b_id, u_id) = ids(&scoped);
        assert!(b_id.is_some() && u_id.is_some());

        // A master property edit in A refreshes B's instance (HOT-10).
        let before = scoped.project.clone();
        edit_both(&mut scoped, &mut full, |p| set_opacity(p, fx.a, 40.0));
        assert_eq!(instance_value(&scoped.project, fx.b), Some(Value::Scalar(40.0)));
        assert_ne!(instance_value(&before, fx.b), instance_value(&scoped.project, fx.b));
        for id in fx.nulls.iter().chain([&fx.u, &fx.d, &fx.e]) {
            let (was, now) = (before.items.get(id).unwrap(), scoped.project.items.get(id).unwrap());
            assert!(matches!((&was.kind, &now.kind), (ItemKind::Comp(x), ItemKind::Comp(y)) if Arc::ptr_eq(x, y)), "comp {id:?} was left alone");
        }
        assert_eq!(ids(&scoped), (b_id, u_id), "instances keep their identities");

        // A Warp Stabilizer applied in D is queued in both; a solid edit reaches D and E.
        full.history.reconciled = None;
        for s in [&mut scoped, &mut full] {
            let layer = s.project.comp(fx.d).unwrap().layers[0].id;
            s.execute("effect.apply", json!({"effect": effectcraft_effects::warp_stab::ID, "layers": [layer.0], "comp": fx.d.0})).unwrap();
        }
        assert!(!scoped.warp_pending.is_empty());
        assert_eq!(scoped.warp_pending, full.warp_pending);
        edit_both(&mut scoped, &mut full, |p| {
            if let Some(ItemKind::Solid(s)) = p.items.get_mut(&fx.solid).map(|i| &mut i.kind) {
                s.color = [0.5; 3];
            }
        });
        // An instance override in B, then an edit in an unrelated comp, then master edits again.
        edit_both(&mut scoped, &mut full, |p| {
            let layer = &mut p.comp_mut(fx.b).unwrap().layers[0];
            let g = layer.props.sub_mut(essential::GROUP).unwrap();
            g.get_mut(&essential::match_id(CONTROL)).unwrap().value = Value::Scalar(70.0);
        });
        edit_both(&mut scoped, &mut full, |p| p.comp_mut(fx.nulls[5]).unwrap().layers[3].name = "Other".into());
        edit_both(&mut scoped, &mut full, |p| set_opacity(p, fx.a, 10.0));
        assert_eq!(instance_value(&scoped.project, fx.b), Some(Value::Scalar(70.0)), "the override stays");
        edit_both(&mut scoped, &mut full, |p| {
            p.items.remove(&fx.c);
        });
        assert_eq!(ids(&scoped), (b_id, u_id));
    }

    #[test]
    fn the_scope_follows_users_transitively_and_unsettled_comps() {
        let fx = fixture();
        let mut s = session(fx.project);
        s.edit("Warm", None, |p, _| {
            p.comp_mut(fx.nulls[0]).unwrap().layers[1].name = "Warm".into();
            Ok(())
        })
        .unwrap();
        let scope_of = |s: &Session, f: &dyn Fn(&mut Project)| {
            let mut p = (*s.project).clone();
            f(&mut p);
            edit_scope(s.history.reconciled.as_ref(), &s.project, &p)
        };
        let solid = |p: &mut Project| {
            if let Some(ItemKind::Solid(s)) = p.items.get_mut(&fx.solid).map(|i| &mut i.kind) {
                s.color = [0.0; 3];
            }
        };
        assert_eq!(scope_of(&s, &solid), Some(vec![fx.d, fx.e]));
        let null = |p: &mut Project| p.comp_mut(fx.nulls[1]).unwrap().layers[2].name = "Moved".into();
        assert_eq!(scope_of(&s, &null), Some(vec![fx.nulls[1]]));
        let master = |p: &mut Project| set_opacity(p, fx.a, 25.0);
        assert_eq!(scope_of(&s, &master), Some(vec![fx.a, fx.b, fx.c]));
        // The master edit wrote B: the next edit, wherever it is, synchronizes B and C again.
        s.edit("Master", None, |p, _| {
            set_opacity(p, fx.a, 25.0);
            Ok(())
        })
        .unwrap();
        assert!(s.history.reconciled.as_ref().unwrap().unsettled.contains(&fx.b));
        assert_eq!(scope_of(&s, &null), Some(vec![fx.b, fx.c, fx.nulls[1]]));
        // An edit that writes nothing derived settles them.
        s.edit("Null", None, |p, _| {
            null(p);
            Ok(())
        })
        .unwrap();
        let null2 = |p: &mut Project| p.comp_mut(fx.nulls[2]).unwrap().layers[2].name = "Moved".into();
        assert_eq!(scope_of(&s, &null2), Some(vec![fx.nulls[2]]));
    }

    #[test]
    fn an_edit_skips_comps_it_cannot_affect() {
        let fx = fixture();
        let mut stale = fx.project.clone();
        drop_instance_group(&mut stale, fx.u);
        let mut s = session(stale);
        // Claim the opened state was synchronized: only the comps the edit reaches are visited,
        // so U's missing group stays missing while B's instance follows A.
        s.history.reconciled = Some(Reconciled { project: Arc::downgrade(&s.project), unsettled: vec![] });
        s.edit("Master", None, |p, _| {
            set_opacity(p, fx.a, 40.0);
            Ok(())
        })
        .unwrap();
        assert_eq!(instance_value(&s.project, fx.b), Some(Value::Scalar(40.0)));
        assert_eq!(instance_value(&s.project, fx.u), None);
    }

    #[test]
    fn opened_or_outside_changed_states_are_synchronized_in_full() {
        let fx = fixture();
        let mut stale = fx.project.clone();
        drop_instance_group(&mut stale, fx.u);
        // Opened: nothing synchronized it.
        let mut s = session(stale);
        s.edit("Master", None, |p, _| {
            set_opacity(p, fx.a, 40.0);
            Ok(())
        })
        .unwrap();
        assert!(instance_value(&s.project, fx.u).is_some(), "the opened state is repaired");
        // Changed outside an edit after one synchronized it.
        drop_instance_group(Arc::make_mut(&mut s.project), fx.u);
        s.edit("Master", None, |p, _| {
            set_opacity(p, fx.a, 30.0);
            Ok(())
        })
        .unwrap();
        assert!(instance_value(&s.project, fx.u).is_some(), "the changed state is repaired");
        // Undone to a state with stale data, then edited.
        let mut t = session({
            let mut p = fx.project.clone();
            drop_instance_group(&mut p, fx.u);
            p
        });
        t.history.reconciled = Some(Reconciled { project: Arc::downgrade(&t.project), unsettled: vec![] });
        t.edit("Master", None, |p, _| {
            set_opacity(p, fx.a, 40.0);
            Ok(())
        })
        .unwrap();
        assert!(t.undo());
        t.edit("Master", None, |p, _| {
            set_opacity(p, fx.a, 20.0);
            Ok(())
        })
        .unwrap();
        assert!(instance_value(&t.project, fx.u).is_some(), "an undone state is repaired");
    }
}
