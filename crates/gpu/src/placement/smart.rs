//! MODELLED only. Linear, same-size RGBA32F images with identity outside each
//! write bound. No shader admission, allocation or changes to rendering.
//! Reject execution on any frame mismatch or <1.15x measured small-ROI job gain.

use std::collections::VecDeque;
use std::ffi::OsStr;

/// Half-open frame coordinates. Inverted intervals are empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect(pub u32, pub u32, pub u32, pub u32);

impl Rect {
    fn pixels(self) -> u128 {
        u128::from(self.2.saturating_sub(self.0)) * u128::from(self.3.saturating_sub(self.1))
    }

    fn intersect(self, b: Self) -> Self {
        Self(self.0.max(b.0), self.1.max(b.1), self.2.min(b.2), self.3.min(b.3))
    }

    fn cover(self, b: Self) -> Self {
        Self(self.0.min(b.0), self.1.min(b.1), self.2.max(b.2), self.3.max(b.3))
    }

    fn expand(self, r: u32) -> Self {
        Self(self.0.saturating_sub(r), self.1.saturating_sub(r), self.2.saturating_add(r), self.3.saturating_add(r))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Site {
    Cpu,
    Gpu,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Caller has proved per-pixel composition preserves precision and order.
    Pointwise(Site),
    Spatial(Site, u32),
    /// CPU consumer of the entire live region, never reordered or fused.
    Readback,
}

#[derive(Clone, Copy, Debug)]
pub struct Node {
    pub bounds: Rect,
    pub kind: Kind,
}

#[derive(Debug)]
pub struct Demand {
    pub writes: Rect,
    pub reads: Rect,
    /// Includes untouched pixels that must pass through to later nodes.
    pub input: Rect,
}

#[derive(Debug)]
pub struct Pass {
    pub nodes: std::ops::Range<usize>,
    pub dispatch: Rect,
    pub site: Site,
}

#[derive(Debug, Default)]
pub struct Cost {
    pub pixels: u128,
    pub upload: u128,
    pub download: u128,
}

impl Cost {
    fn cross(&mut self, from: Site, to: Site, region: Rect) {
        let bytes = region.pixels() * 16;
        match (from, to) {
            (Site::Cpu, Site::Gpu) => self.upload += bytes,
            (Site::Gpu, Site::Cpu) => self.download += bytes,
            _ => {}
        }
    }

    // One node-pixel and one tightly packed pixel crossing count equally.
    // Fusion saves passes, not arithmetic. No timing credit for fewer launches.
    fn units(&self) -> u128 {
        self.pixels + (self.upload + self.download) / 16
    }
}

#[derive(Debug)]
pub struct Modelled {
    pub demand: Vec<Option<Demand>>,
    pub passes: Vec<Pass>,
    pub baseline: Cost,
    pub planned: Cost,
    /// Pass indices of optional cached GPU outputs, oldest use first.
    pub retained: VecDeque<usize>,
    pub evicted: Vec<usize>,
}

impl Modelled {
    pub fn gain(&self) -> Option<f64> {
        let work = self.planned.units();
        (work != 0).then(|| self.baseline.units() as f64 / work as f64)
    }
}

pub struct Chain<'a> {
    pub size: (u32, u32),
    pub output: Rect,
    pub nodes: &'a [Node],
    pub source: Site,
    pub sink: Site,
    /// Optional reuse only. Excludes live working buffers and final output.
    pub cache_bytes: u64,
}

impl Chain<'_> {
    pub fn diagnose(&self) -> Option<Modelled> {
        self.plan(std::env::var_os("EFFECTCRAFT_SMART_ROI_FUSION").as_deref())
    }

    pub fn plan(&self, flag: Option<&OsStr>) -> Option<Modelled> {
        if flag != Some(OsStr::new("1")) {
            return None;
        }
        let frame = Rect(0, 0, self.size.0, self.size.1);
        let output = frame.intersect(self.output);
        let mut live = output;
        let mut demand = Vec::with_capacity(self.nodes.len());
        for node in self.nodes.iter().rev() {
            let writes = if node.kind == Kind::Readback { live } else { live.intersect(node.bounds) };
            if writes.pixels() == 0 {
                demand.push(None);
                continue;
            }
            let reads = match node.kind {
                Kind::Spatial(_, radius) => writes.expand(radius).intersect(frame),
                _ => writes,
            };
            live = live.cover(reads);
            demand.push(Some(Demand { writes, reads, input: live }));
        }
        demand.reverse();

        let mut baseline = Cost::default();
        let mut planned = Cost::default();
        let (mut full_site, mut site) = (self.source, self.source);
        let mut passes: Vec<Pass> = Vec::new();
        for (i, node) in self.nodes.iter().enumerate() {
            let next = match node.kind {
                Kind::Pointwise(s) | Kind::Spatial(s, _) => s,
                Kind::Readback => Site::Cpu,
            };
            baseline.cross(full_site, next, frame);
            full_site = next;
            if node.kind != Kind::Readback {
                baseline.pixels += frame.pixels();
            }
            let Some(d) = &demand[i] else { continue };
            planned.cross(site, next, d.input);
            site = next;
            if node.kind != Kind::Readback {
                planned.pixels += d.writes.pixels();
            }
            // A fused dispatch must visit fewer lanes than separate dispatches.
            // Do not bridge even a culled node.
            if let Some(last) = passes.last_mut()
                && last.nodes.end == i
                && node.kind == Kind::Pointwise(Site::Gpu)
                && self.nodes[last.nodes.start].kind == node.kind
                && last.dispatch.intersect(d.writes).pixels() > 0
            {
                let combined = last.dispatch.cover(d.writes);
                if combined.pixels() < last.dispatch.pixels() + d.writes.pixels() {
                    last.dispatch = combined;
                    last.nodes.end += 1;
                    continue;
                }
            }
            passes.push(Pass { nodes: i..i + 1, dispatch: d.writes, site });
        }
        baseline.cross(full_site, self.sink, frame);
        planned.cross(site, self.sink, output);

        // Each intermediate is consumed once in a linear chain, so last-use
        // order is production order. Retain only tight copies of written tiles.
        let mut retained: VecDeque<usize> = VecDeque::new();
        let mut evicted = Vec::new();
        let mut used = 0;
        let budget = u128::from(self.cache_bytes);
        for (i, pass) in passes.iter().enumerate().take(passes.len().saturating_sub(1)) {
            let bytes = pass.dispatch.pixels() * 16;
            if pass.site != Site::Gpu || bytes > budget {
                continue;
            }
            used += bytes;
            retained.push_back(i);
            while used > budget {
                let Some(old) = retained.pop_front() else { break };
                used -= passes[old].dispatch.pixels() * 16;
                evicted.push(old);
            }
        }
        Some(Modelled { demand, passes, baseline, planned, retained, evicted })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: Rect = Rect(0, 0, 100, 100);
    const TILE: Rect = Rect(10, 10, 20, 20);
    const GPU: Node = Node { bounds: FRAME, kind: Kind::Pointwise(Site::Gpu) };

    fn on() -> Option<&'static OsStr> {
        Some(OsStr::new("1"))
    }

    fn chain(nodes: &[Node]) -> Chain<'_> {
        Chain { size: (100, 100), output: TILE, nodes, source: Site::Cpu, sink: Site::Cpu, cache_bytes: 1600 }
    }

    #[test]
    fn disabled_produces_no_plan() {
        let c = chain(&[GPU, GPU]);
        for flag in [None, Some(OsStr::new("0")), Some(OsStr::new("true"))] {
            assert!(c.plan(flag).is_none());
        }
    }

    #[test]
    fn backwards_halo_preserves_bypass_and_culls_misses() {
        let blur = Node { bounds: Rect(0, 0, 2, 2), kind: Kind::Spatial(Site::Gpu, 3) };
        let miss = Node { bounds: Rect(50, 50, 60, 60), ..GPU };
        let nodes = [GPU, miss, blur];
        let mut c = chain(&nodes);
        c.output = Rect(1, 1, 12, 120);
        let p = c.plan(on()).unwrap();
        assert_eq!(p.demand[2].as_ref().unwrap().reads, Rect(0, 0, 5, 5));
        assert!(p.demand[1].is_none());
        assert_eq!(p.demand[0].as_ref().unwrap().writes, Rect(0, 0, 12, 100));
        c.output = Rect(100, 0, 110, 1);
        let empty = c.plan(on()).unwrap();
        assert!(empty.passes.is_empty());
        assert_eq!(empty.planned.units(), 0);
    }

    #[test]
    fn barriers_and_site_changes_split_runs() {
        let cpu = Node { kind: Kind::Pointwise(Site::Cpu), ..GPU };
        let barrier = Node { kind: Kind::Readback, ..GPU };
        let p = chain(&[GPU, GPU, barrier, GPU, cpu, GPU]).plan(on()).unwrap();
        assert_eq!(p.passes[0].nodes, 0..2);
        assert_eq!(p.passes.len(), 5);
        assert_eq!((p.planned.upload, p.planned.download), (4800, 4800));
        let left = Node { bounds: Rect(10, 10, 15, 20), ..GPU };
        let right = Node { bounds: Rect(15, 10, 20, 20), ..GPU };
        assert_eq!(chain(&[left, right]).plan(on()).unwrap().passes.len(), 2);
    }

    #[test]
    fn evict_oldest_without_host_spill() {
        let spatial = Node { kind: Kind::Spatial(Site::Gpu, 0), ..GPU };
        let nodes = [GPU, spatial, GPU];
        let mut c = chain(&nodes);
        c.sink = Site::Gpu;
        let p = c.plan(on()).unwrap();
        assert_eq!(p.evicted, [0]);
        assert_eq!(p.retained, VecDeque::from([1]));
        assert_eq!((p.planned.upload, p.planned.download), (1600, 0));
        c.cache_bytes = 0;
        assert!(c.plan(on()).unwrap().retained.is_empty());
    }

    #[test]
    fn model_credits_crop_but_no_full_frame_speedup() {
        let mut c = chain(&[GPU, GPU, GPU]);
        let p = c.plan(on()).unwrap();
        assert_eq!(p.passes.len(), 1);
        assert_eq!((p.baseline.pixels, p.planned.pixels), (30000, 300));
        assert_eq!((p.baseline.upload + p.baseline.download, p.planned.upload + p.planned.download), (320000, 3200));
        assert_eq!(p.gain(), Some(100.0));
        c.output = FRAME;
        assert_eq!(c.plan(on()).unwrap().gain(), Some(1.0));
    }
}
