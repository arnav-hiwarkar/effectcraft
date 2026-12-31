//! Optional host policy for iterative edits. Nothing calls this by default.
//! MODELLED, not measured: from last edit to delivery, assume 4 s idle then
//! 10 equal 1 s groups, three prepared during idle, 80% exact hits and free
//! replay. Expected saving is 3 × .8 s / 14 s = 17%. Misses save nothing.
//! Preview may lose detail. Idle encoding spends CPU and spool space. Budget
//! all retained handles together (each Speculator can spool 64 MiB).
//! After 100 attempted joins kill below 40% exact hits or above 512 MiB
//! incremental peak RSS. Promote at >=75% hits and >=10% median paired
//! wall saving within that cap. Any wrong frame immediately fails.
//!
//! Feed host transitions to update, including edits and foreground starts.
//! Run selected groups through speculate::Speculator::prepare with live
//! conditions, and retain its final packet checks via Speculator::export.
//! The host must advance Revision on every content or dependency change.

use crate::render_queue::{OutputModule, RenderSettings};
use crate::speculate::{Conditions, Power, Revision};
use effectcraft_project::ItemId;
use std::{sync::Arc, time::Duration};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preview {
    Full,
    Half,
    Quarter,
}

#[derive(Clone)]
pub struct Request {
    pub revision: Revision,
    pub comp: ItemId,
    pub render: RenderSettings,
    pub output: OutputModule,
    pub nested_switches: bool,
}

impl Request {
    fn matches(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.revision.clock, &other.revision.clock)
            && self.revision.expected == other.revision.expected
            && self.revision.current()
            && self.comp == other.comp
            && self.render == other.render
            && self.output == other.output
            && self.nested_switches == other.nested_switches
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Group {
    pub start: u64,
    pub frames: u64,
}

#[derive(Clone, Copy)]
pub struct Budget {
    pub groups: usize,
    pub frames: u64,
    pub pixels: u64,
    /// Full delivery pixels per frame, including any resize.
    pub pixels_per_frame: u64,
}

#[derive(Clone, Copy)]
pub struct Sample {
    pub conditions: Conditions,
    /// Continuous idle time measured by the host.
    pub idle_for: Duration,
    pub foreground: bool,
    pub allow_battery: bool,
}

/// A unique batch token prevents late completions after cancellation.
pub struct Batch {
    token: Arc<()>,
    groups: Vec<Group>,
}
impl Batch {
    pub fn groups(&self) -> &[Group] {
        &self.groups
    }
}

/// A is a prepared handle, typically a Speculator. Dropping it releases the spool.
pub struct Policy<A> {
    enabled: bool,
    preview: Preview,
    slow: u8,
    fast: u8,
    changed: Duration,
    request: Option<Request>,
    eligible: bool,
    power: Power,
    pending: Option<Arc<()>>,
    ready: Vec<(Group, A)>,
}

const DOWN: u8 = 3;
const UP: u8 = 10;
const COOLDOWN: Duration = Duration::from_secs(2);

impl<A> Policy<A> {
    pub fn from_env() -> Self {
        Self::parse(std::env::var("EFFECTCRAFT_SMART_SPECULATIVE").ok().as_deref())
    }

    fn parse(value: Option<&str>) -> Self {
        Self {
            enabled: value == Some("1"),
            preview: Preview::Full,
            slow: 0,
            fast: 0,
            changed: Duration::ZERO,
            request: None,
            eligible: false,
            power: Power::Unknown,
            pending: None,
            ready: Vec::new(),
        }
    }

    /// Supply monotonic elapsed time. Only preview can change scale.
    pub fn frame(&mut self, now: Duration, cost: Duration, target: Duration) -> Preview {
        use Preview::*;
        if !self.enabled || target.is_zero() {
            return self.preview;
        }
        self.slow = if cost > target { self.slow.saturating_add(1) } else { 0 };
        self.fast = if cost <= target / 4 * 3 { self.fast.saturating_add(1) } else { 0 };
        let next = if self.slow >= DOWN {
            match self.preview {
                Full => Half,
                _ => Quarter,
            }
        } else if self.fast >= UP && now.saturating_sub(self.changed) >= COOLDOWN {
            match self.preview {
                Quarter => Half,
                _ => Full,
            }
        } else {
            return self.preview;
        };
        if next != self.preview {
            self.preview = next;
            self.changed = now;
            self.fast = 0;
            self.slow = 0;
            self.pending = None;
            self.eligible = false;
        }
        self.preview
    }

    pub fn update(&mut self, request: &Request, s: Sample) {
        if !self.enabled {
            return;
        }
        if !self.request.as_ref().is_some_and(|r| r.matches(request)) {
            self.ready.clear();
            self.pending = None;
            self.request = Some(request.clone());
        }
        let c = s.conditions;
        if self.power != c.power {
            self.pending = None;
        }
        self.power = c.power;
        self.eligible = request.revision.current()
            && self.preview == Preview::Full
            && !s.foreground
            && c.idle
            && s.idle_for >= Duration::from_secs(2)
            && (c.power == Power::External || (s.allow_battery && c.power == Power::Battery))
            && c.spare_memory >= 512 << 20
            && c.spare_disk >= 64 << 20;
        if !self.eligible {
            self.pending = None;
        }
    }

    /// One outstanding batch. Budget includes completed groups across calls.
    /// Supply dirty independent groups from the same immutable request.
    pub fn plan(&mut self, dirty: &[Group], playhead: u64, last_edit: u64, mut budget: Budget) -> Option<Batch> {
        if !self.eligible || self.pending.is_some() || !self.request.as_ref()?.revision.current() {
            return None;
        }
        let mut remaining = budget.frames.min(budget.pixels.checked_div(budget.pixels_per_frame)?);
        for (g, _) in &self.ready {
            remaining = remaining.checked_sub(g.frames)?;
            budget.groups = budget.groups.checked_sub(1)?;
        }
        let mut candidates = dirty.to_vec();
        candidates.sort_unstable_by_key(|g| {
            let distance = |f: u64| g.start.saturating_sub(f).max(f.saturating_sub(g.start.saturating_add(g.frames.saturating_sub(1))));
            (distance(playhead).min(distance(last_edit)), g.start, g.frames)
        });
        let mut groups = Vec::new();
        for g in candidates {
            if groups.len() == budget.groups || remaining == 0 {
                break;
            }
            let Some(end) = g.start.checked_add(g.frames) else {
                continue;
            };
            // Selected and retained groups already passed the same end check.
            let overlaps = |other: &Group| g.start < other.start + other.frames && other.start < end;
            if g.frames == 0 || g.frames > remaining || groups.iter().any(overlaps) || self.ready.iter().any(|(r, _)| overlaps(r)) {
                continue;
            }
            remaining -= g.frames;
            groups.push(g);
        }
        if groups.is_empty() {
            return None;
        }
        let token = Arc::new(());
        self.pending = Some(token.clone());
        Some(Batch { token, groups })
    }

    /// Poll at worker checkpoints. A false result means discard the batch.
    pub fn active(&self, batch: &Batch) -> bool {
        self.pending.as_ref().is_some_and(|p| Arc::ptr_eq(p, &batch.token)) && self.request.as_ref().is_some_and(|r| r.revision.current())
    }

    /// Pass only successful handles and the actual settings used. Empty results abandon the batch.
    pub fn finish(&mut self, batch: Batch, actual: &Request, results: Vec<(Group, A)>) {
        if !self.active(&batch) {
            return;
        }
        self.pending = None;
        if !self.request.as_ref().is_some_and(|r| r.matches(actual)) {
            return;
        }
        for (group, handle) in results {
            if batch.groups.contains(&group) && !self.ready.iter().any(|(g, _)| *g == group) {
                self.ready.push((group, handle))
            }
        }
    }

    /// Always deliver the original request. None requires recomputation.
    pub fn export<'a>(&mut self, requested: &'a Request, group: Group) -> (&'a Request, Option<A>) {
        self.pending = None;
        self.eligible = false;
        if !self.request.as_ref().is_some_and(|r| r.matches(requested)) {
            self.ready.clear();
            return (requested, None);
        }
        let hit = self.ready.iter().position(|(g, _)| *g == group).map(|i| self.ready.swap_remove(i).1);
        (requested, hit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    const G: Group = Group { start: 10, frames: 5 };
    const LIMIT: Budget = Budget { groups: 3, frames: 15, pixels: 150, pixels_per_frame: 10 };
    const TARGET: Duration = Duration::from_millis(20);
    fn request() -> Request {
        Request {
            revision: Revision { clock: Arc::new(AtomicU64::new(1)), expected: 1 },
            comp: ItemId(1),
            render: RenderSettings { resolution: 1., ..Default::default() },
            output: OutputModule::default(),
            nested_switches: false,
        }
    }
    fn idle() -> Sample {
        Sample {
            conditions: Conditions { idle: true, power: Power::External, spare_memory: 512 << 20, spare_disk: 64 << 20 },
            idle_for: Duration::from_secs(2),
            foreground: false,
            allow_battery: false,
        }
    }
    fn policy() -> Policy<u8> {
        Policy::parse(Some("1"))
    }
    fn start(p: &mut Policy<u8>, r: &Request) -> Batch {
        p.update(r, idle());
        p.plan(&[G], 0, 0, LIMIT).unwrap()
    }
    fn prepared(r: &Request) -> Policy<u8> {
        let mut p = policy();
        let b = start(&mut p, r);
        p.finish(b, r, vec![(G, 7)]);
        p
    }
    fn frames(p: &mut Policy<u8>, count: u8, now: Duration, ms: u64) -> Preview {
        for _ in 0..count {
            p.frame(now, Duration::from_millis(ms), TARGET);
        }
        p.preview
    }

    #[test]
    fn only_exact_one_enables() {
        let r = request();
        for flag in [None, Some(""), Some("0"), Some("true"), Some("01"), Some("1 ")] {
            let mut p = Policy::parse(flag);
            p.update(&r, idle());
            assert!(p.plan(&[G], 0, 0, LIMIT).is_none());
            assert_eq!(frames(&mut p, DOWN * 2, Duration::ZERO, 30), Preview::Full);
            assert!(p.export(&r, G).1.is_none());
        }
    }

    #[test]
    fn borderline_never_oscillates() {
        let mut p = policy();
        for rung in [Preview::Full, Preview::Half] {
            for i in 0..100 {
                assert_eq!(frames(&mut p, 1, Duration::from_secs(i), 19 + i % 2 * 2), rung);
            }
            frames(&mut p, DOWN, Duration::from_secs(100), 30);
        }
    }

    #[test]
    fn streaks_cooldown_and_bounds() {
        use Preview::*;
        let mut p = policy();
        let t = Duration::from_secs(5);
        assert_eq!(frames(&mut p, DOWN - 1, t, 21), Full);
        assert_eq!(frames(&mut p, 1, t, 21), Half);
        assert_eq!(frames(&mut p, DOWN * 2, t, 21), Quarter);
        assert_eq!(frames(&mut p, UP, t + COOLDOWN - Duration::from_nanos(1), 12), Quarter);
        assert_eq!(frames(&mut p, 1, t + COOLDOWN, 12), Half);
        assert_eq!(frames(&mut p, UP - 1, t + COOLDOWN * 2, 12), Half);
        assert_eq!(frames(&mut p, 1, t + COOLDOWN * 2, 12), Full);
        assert_eq!(frames(&mut p, UP, t + COOLDOWN * 3, 12), Full);
    }

    #[test]
    fn each_veto_cancels_and_blocks_admission() {
        let r = request();
        let s = idle();
        let c = s.conditions;
        for veto in [
            Sample { foreground: true, ..s },
            Sample { idle_for: s.idle_for - Duration::from_nanos(1), ..s },
            Sample { conditions: Conditions { idle: false, ..c }, ..s },
            Sample { conditions: Conditions { power: Power::Unknown, ..c }, allow_battery: true, ..s },
            Sample { conditions: Conditions { power: Power::Battery, ..c }, ..s },
            Sample { conditions: Conditions { spare_memory: c.spare_memory - 1, ..c }, ..s },
            Sample { conditions: Conditions { spare_disk: c.spare_disk - 1, ..c }, ..s },
        ] {
            let mut p = policy();
            let b = start(&mut p, &r);
            p.update(&r, veto);
            assert!(!p.active(&b));
            assert!(p.plan(&[G], 0, 0, LIMIT).is_none());
            let fresh = start(&mut p, &r);
            p.finish(b, &r, vec![(G, 7)]);
            assert!(p.active(&fresh));
            assert!(p.export(&r, G).1.is_none());
        }
        let mut p = policy();
        p.update(&r, Sample { conditions: Conditions { power: Power::Battery, ..c }, allow_battery: true, ..s });
        assert!(p.plan(&[G], 0, 0, LIMIT).is_some());
    }

    #[test]
    fn rank_by_nearest_interval_and_charge_retained_groups() {
        let r = request();
        let a = Group { start: 30, ..G };
        let b = Group { start: 60, ..G };
        let far = Group { start: 100, ..G };
        for limit in [
            Budget { groups: 3, frames: 20, pixels: 200, ..LIMIT },
            Budget { groups: 4, frames: 15, pixels: 200, ..LIMIT },
            Budget { groups: 4, frames: 20, ..LIMIT },
        ] {
            let mut p = prepared(&r);
            let batch = p.plan(&[far, G, b, a, b], 10, 60, limit).unwrap();
            assert_eq!(batch.groups(), &[b, a]);
        }
    }

    #[test]
    fn skip_overlaps_with_ready_and_selected_groups_but_allow_adjacent_groups() {
        let mut p = prepared(&request());
        let overlaps_ready = Group { start: 6, ..G };
        let first = Group { start: 15, ..G };
        let overlaps_first = Group { start: 19, ..G };
        let adjacent = Group { start: 20, ..G };
        let batch = p.plan(&[adjacent, overlaps_first, first, overlaps_ready], 10, 15, LIMIT).unwrap();
        assert_eq!(batch.groups(), &[first, adjacent]);
    }

    #[test]
    fn foreground_preserves_only_matching_artifacts() {
        let r = request();
        let mut p = prepared(&r);
        p.update(&r, Sample { foreground: true, ..idle() });
        assert_eq!(p.export(&r, G).1, Some(7));
        let mut p = prepared(&r);
        r.revision.clock.fetch_add(1, Ordering::Release);
        assert!(p.export(&r, G).1.is_none());
    }

    #[test]
    fn edit_invalidates_pending_and_ready() {
        let mut r = request();
        let mut p = prepared(&r);
        let b = p.plan(&[Group { start: 20, ..G }], 0, 0, LIMIT).unwrap();
        r.revision.clock.fetch_add(1, Ordering::Release);
        assert!(!p.active(&b));
        p.update(&r, idle());
        assert!(p.plan(&[G], 0, 0, LIMIT).is_none());
        r.revision.expected += 1;
        p.update(&r, idle());
        assert!(p.export(&r, G).1.is_none());
    }

    #[test]
    fn exact_once_only_and_reject_wrong_completion() {
        let r = request();
        let mut p = prepared(&r);
        assert_eq!(p.export(&r, G).1, Some(7));
        assert_eq!(p.export(&r, G).1, None);
        assert!(prepared(&r).export(&request(), G).1.is_none());
        let mut other = r.clone();
        other.output.quality ^= 1;
        assert!(prepared(&r).export(&other, G).1.is_none());
        let b = start(&mut p, &r);
        other = r.clone();
        other.render.resolution = 0.25;
        p.finish(b, &other, vec![(G, 7)]);
        assert!(p.export(&r, G).1.is_none());
    }

    #[test]
    fn quarter_preview_pauses_work_and_preserves_delivery() {
        let r = request();
        let mut proxy = r.clone();
        proxy.render.resolution = 0.25;
        let mut p = prepared(&proxy);
        assert_eq!(frames(&mut p, DOWN * 2, Duration::ZERO, 30), Preview::Quarter);
        p.update(&proxy, idle());
        assert!(p.plan(&[Group { start: 30, ..G }], 0, 0, LIMIT).is_none());
        let (delivery, hit) = p.export(&r, G);
        assert!(std::ptr::eq(delivery, &r));
        assert_eq!(delivery.render.resolution, 1.);
        assert!(hit.is_none());
    }
}
