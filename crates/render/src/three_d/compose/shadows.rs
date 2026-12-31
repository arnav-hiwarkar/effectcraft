//! Cache candidate casters by ray direction or parallel ray offset. Three
//! one-dimensional tables suffice: a ray must pass all three component tests.
//! A bit means "possibly", never a sampled shadow. Keep exact intersections,
//! filtering and colour transmission in stack order.

use super::{Item, LightKind, LightState, Mat4, Vec3, occlusion, vec3};
use std::sync::atomic::{AtomicU64, Ordering};

const BINS: usize = 128;
const INDEXED_LIGHTS: usize = 16;
const LIGHT_LOOKAHEAD: usize = 64;
const INDEXED_CASTERS: usize = u64::BITS as usize;
const LIMIT: f64 = 1e7;

type Directions = [[u64; BINS]; 3];

enum Table {
    Radial(Box<Directions>),
    Parallel(Box<Parallel>),
}

#[derive(Clone, Copy, PartialEq)]
enum Plan {
    Standard,
    Prefix,
    CastingLights,
}

#[derive(Default)]
struct Counts {
    rays: AtomicU64,
    culled: AtomicU64,
    occlusion_tests: AtomicU64,
    indexed_full_scans: AtomicU64,
}

pub(super) struct Shadows<'a> {
    casters: &'a [&'a Item<'a>],
    tables: Vec<Option<Table>>,
    counts: Option<Box<Counts>>,
}

impl Drop for Shadows<'_> {
    fn drop(&mut self) {
        // All parallel rows have finished. Report once, including runs with no fallbacks.
        if let Some(c) = &mut self.counts {
            log::debug!(
                "Classic shadow prefix: {} indexed-ray full scans, {} rays, {} caster candidates culled, {} occlusion tests",
                c.indexed_full_scans.get_mut(),
                c.rays.get_mut(),
                c.culled.get_mut(),
                c.occlusion_tests.get_mut()
            );
        }
    }
}

impl<'a> Shadows<'a> {
    pub(super) fn new(lights: &[LightState], casters: &'a [&'a Item<'a>]) -> Self {
        // Keep larger runs opt-in until setup cost and dense scenes have been timed.
        let plan = if casters.len() >= 4 && super::frame_plan_enabled() {
            Plan::CastingLights
        } else if casters.len() > INDEXED_CASTERS && std::env::var_os("EFFECTCRAFT_CLASSIC_SHADOW_PREFIX").is_some_and(|v| v == "1") {
            Plan::Prefix
        } else {
            Plan::Standard
        };
        Self::build(lights, casters, plan)
    }

    fn build(lights: &[LightState], casters: &'a [&'a Item<'a>], plan: Plan) -> Self {
        // Bound setup and memory. Small runs and unindexed lights keep the scan.
        let mut tables = Vec::new();
        let counts = (plan != Plan::Standard && log::log_enabled!(log::Level::Debug)).then(Box::<Counts>::default);
        if casters.len() >= 4 && (casters.len() <= INDEXED_CASTERS || plan != Plan::Standard) {
            let indexed = &casters[..casters.len().min(INDEXED_CASTERS)];
            // Keep the original light slots for shade(). In the opt-in plan,
            // only casting lights spend the 16 table attempts, with a bounded
            // lookahead even for a long sequence of ambient lights.
            let mut attempts = 0;
            for l in lights.iter().take(LIGHT_LOOKAHEAD) {
                if attempts == INDEXED_LIGHTS {
                    break;
                }
                if plan == Plan::CastingLights && (!l.casts_shadows || l.kind == LightKind::Ambient) {
                    tables.push(None);
                    continue;
                }
                attempts += 1;
                tables.push(match l.kind {
                    LightKind::Point | LightKind::Spot if l.casts_shadows && bounded(l.pos) => {
                        let mut table = Box::new([[0; BINS]; 3]);
                        for (i, c) in indexed.iter().enumerate() {
                            insert(&mut table, i, c.winv, c.bounds, l.pos, l.shadow_diffusion);
                        }
                        Some(Table::Radial(table))
                    }
                    LightKind::Parallel if l.casts_shadows => {
                        Parallel::new(l.dir, l.shadow_diffusion, indexed.iter().map(|c| (c.winv, c.bounds))).map(Table::Parallel)
                    }
                    _ => None,
                });
            }
            if counts.is_some() {
                let indexed_lights = tables.iter().flatten().count();
                let casting = lights.iter().filter(|l| l.casts_shadows && l.kind != LightKind::Ambient).count();
                log::debug!(
                    "Classic shadow prefix: {indexed_lights} indexed lights, {} unindexed casting lights, {} tail casters",
                    casting - indexed_lights,
                    casters.len() - indexed.len()
                );
            }
        }
        Self { casters, tables, counts }
    }

    pub(super) fn transmission(&self, receiver: &Item, li: usize, l: &LightState, p: Vec3) -> [f32; 3] {
        let mut tr = [1.0f32; 3];
        let mut apply = |c: &Item| {
            if c.layer.id == receiver.layer.id {
                return false;
            }
            let o = occlusion(c, p, l);
            for k in 0..3 {
                tr[k] *= o[k];
            }
            true
        };
        if let Some(counts) = &self.counts {
            let mut tests = 0;
            self.visit_candidates(li, l, p, |c| tests += u64::from(apply(c)));
            counts.occlusion_tests.fetch_add(tests, Ordering::Relaxed);
        } else {
            self.visit_candidates(li, l, p, |c| {
                apply(c);
            });
        }
        tr
    }

    #[inline]
    fn visit_candidates(&self, li: usize, l: &LightState, p: Vec3, mut visit: impl FnMut(&Item)) {
        let mask = match self.tables.get(li) {
            Some(Some(Table::Radial(table))) if bounded(p) && p != l.pos => Some(candidates(table, p - l.pos)),
            Some(Some(Table::Parallel(table))) if bounded(p) => Some(table.candidates(p)),
            Some(Some(_)) => {
                if let Some(counts) = &self.counts {
                    counts.indexed_full_scans.fetch_add(1, Ordering::Relaxed);
                }
                None
            }
            _ => None,
        };
        if let Some(counts) = &self.counts {
            counts.rays.fetch_add(1, Ordering::Relaxed);
            if let Some(bits) = mask {
                let indexed = self.casters.len().min(INDEXED_CASTERS);
                counts.culled.fetch_add(indexed as u64 - u64::from(bits.count_ones()), Ordering::Relaxed);
            }
        }
        // The low bits precede the unindexed tail in stack order, even for an empty mask.
        let scan = if let Some(mut mask) = mask {
            while mask != 0 {
                visit(self.casters[mask.trailing_zeros() as usize]);
                mask &= mask - 1;
            }
            self.casters.get(INDEXED_CASTERS..).unwrap_or_default()
        } else {
            self.casters
        };
        for c in scan {
            visit(c);
        }
    }
}

fn insert(table: &mut Directions, i: usize, winv: Mat4, bounds: [f64; 4], light: Vec3, diffusion: f64) {
    let ranges = coverage(winv, bounds, light, diffusion).unwrap_or([(0, BINS - 1); 3]);
    mark(table, i, ranges);
}

fn mark(table: &mut Directions, i: usize, ranges: [(usize, usize); 3]) {
    for (axis, (lo, hi)) in table.iter_mut().zip(ranges) {
        for mask in &mut axis[lo..=hi] {
            *mask |= 1 << i;
        }
    }
}

fn bounded(p: Vec3) -> bool {
    p.x.abs() <= LIMIT && p.y.abs() <= LIMIT && p.z.abs() <= LIMIT
}

fn bin(v: f64) -> usize {
    (((v + 1.0) * (BINS / 2) as f64) as usize).min(BINS - 1)
}

fn candidates(table: &Directions, d: Vec3) -> u64 {
    let m = d.x.abs().max(d.y.abs()).max(d.z.abs());
    table[0][bin(d.x / m)] & table[1][bin(d.y / m)] & table[2][bin(d.z / m)]
}

// Bound roundoff between intersecting in layer space and projecting back
// to world space. Restrict the shortcut to ordinary affine transforms.
fn regular(m: Mat4) -> bool {
    m.0[3] == [0.0, 0.0, 0.0, 1.0] && m.0[..3].iter().all(|r| r[3].abs() <= 1e9 && r[..3].iter().all(|x| x.abs() <= 64.0))
}

type Extent = ([f64; 3], [f64; 3]);

// Project the four corners of the maximum penumbra. Each coordinate is
// affine, so its extrema occur at corners. Unknown means keep every ray.
fn projected_box(winv: Mat4, bounds: [f64; 4], diffusion: f64, project: impl Fn(Vec3) -> Option<Vec3>, pad: f64) -> Option<Extent> {
    if !diffusion.is_finite() || diffusion < 0.0 || bounds[0] > bounds[2] || bounds[1] > bounds[3] {
        return None;
    }
    // Use the actual shadow transform, not a motion-blur sub-sample.
    let world = winv.inverse()?;
    if !regular(winv) || !regular(world) {
        return None;
    }
    let round_trip = world * winv;
    for (row, unit) in round_trip.0.iter().zip(Mat4::IDENTITY.0) {
        let error: f64 = row.iter().zip(unit).map(|(a, b)| (a - b).abs()).sum();
        if error > 1e-8 {
            return None;
        }
    }

    // occlusion caps the radius at 4 times the light's diffusion. One world
    // unit covers the round trip and intersection arithmetic for the bounded
    // ray endpoints (at most 1.1 * LIMIT including the parallel offset).
    let r = 4.0 * diffusion;
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for x in [bounds[0] - r, bounds[2] + r] {
        for y in [bounds[1] - r, bounds[3] + r] {
            let d = project(world.apply(vec3(x, y, 0.0)))?;
            if !bounded(d) {
                return None;
            }
            for (i, v) in [d.x, d.y, d.z].into_iter().enumerate() {
                lo[i] = lo[i].min(v - pad);
                hi[i] = hi[i].max(v + pad);
            }
        }
    }

    Some((lo, hi))
}

fn coverage(winv: Mat4, bounds: [f64; 4], light: Vec3, diffusion: f64) -> Option<[(usize, usize); 3]> {
    let (lo, hi) = projected_box(winv, bounds, diffusion, |p| Some(p - light), 1.0)?;
    // Every point on a ray has the same direction divided by its largest
    // absolute component. Bound that divisor over the box, then each ratio.
    let mut near = 0.0_f64;
    let mut far = 0.0_f64;
    for i in 0..3 {
        near = near.max(lo[i]).max(-hi[i]);
        far = far.max(hi[i]).max(-lo[i]);
    }
    if near == 0.0 {
        return None;
    }
    Some(std::array::from_fn(|i| {
        let low = lo[i] / if lo[i] < 0.0 { near } else { far };
        let high = hi[i] / if hi[i] > 0.0 { near } else { far };
        (bin(low), bin(high))
    }))
}

/// All points on p - t * dir have the same cross product with dir. Index
/// that offset instead of the screen projection, which misses off-screen
/// casters and changes independently of the actual shadow transform.
struct Parallel {
    dir: Vec3,
    start: [f64; 3],
    scale: [f64; 3],
    masks: Directions,
}

impl Parallel {
    fn new(dir: Vec3, diffusion: f64, casters: impl ExactSizeIterator<Item = (Mat4, [f64; 4])>) -> Option<Box<Self>> {
        if dir == Vec3::ZERO || ![dir.x, dir.y, dir.z].iter().all(|v| v.abs() <= 1.0) {
            return None;
        }
        let mut start = [f64::INFINITY; 3];
        let mut end = [f64::NEG_INFINITY; 3];
        let count = casters.len();
        let mut boxes = [None; INDEXED_CASTERS];
        let boxes = boxes.get_mut(..count)?;
        for (slot, (winv, bounds)) in boxes.iter_mut().zip(casters) {
            // Two signed components of the position enter each coordinate.
            // Pad by twice the world error plus one unit for ray arithmetic.
            *slot = projected_box(winv, bounds, diffusion, |p| bounded(p).then(|| p.cross(dir)), 3.0);
            if let Some((lo, hi)) = *slot {
                for i in 0..3 {
                    start[i] = start[i].min(lo[i]);
                    end[i] = end[i].max(hi[i]);
                }
            }
        }
        if !start[0].is_finite() {
            return None;
        }
        let scale = std::array::from_fn(|i| BINS as f64 / (end[i] - start[i]));
        let mut table = Box::new(Self { dir, start, scale, masks: [[0; BINS]; 3] });
        for (i, &extent) in boxes.iter().enumerate() {
            let ranges = extent.map_or([(0, BINS - 1); 3], |(lo, hi)| std::array::from_fn(|j| (table.bin(j, lo[j]), table.bin(j, hi[j]))));
            mark(&mut table.masks, i, ranges);
        }
        Some(table)
    }

    fn bin(&self, axis: usize, value: f64) -> usize {
        (((value - self.start[axis]) * self.scale[axis]) as usize).min(BINS - 1)
    }

    fn candidates(&self, p: Vec3) -> u64 {
        let d = p.cross(self.dir);
        self.masks[0][self.bin(0, d.x)] & self.masks[1][self.bin(1, d.y)] & self.masks[2][self.bin(2, d.z)]
    }
}

#[cfg(test)]
mod tests {
    use super::{BINS, Mat4, Parallel, Vec3, candidates, insert, vec3};

    #[test]
    fn sparse_prefix_and_ordered_tail_match_full_shadow_scan() {
        use super::super::gather;
        use super::{LightKind, Ordering, Plan, Shadows};
        use crate::three_d::tests::{light, set, setup_sized, solid3};
        use crate::{NoFootage, Renderer};
        use effectcraft_keyframe::Value;
        use effectcraft_time::Tick;

        let out = (200, 100);
        let (mut p, cid, comp) = setup_sized(out.0, out.1);
        let recv = solid3(&mut p, &comp, [1.0; 3], 200, 100, [100.0, 50.0, 50.0]);
        let mut key = light(&mut p, &comp, LightKind::Point, [100.0, 50.0, -100.0]);
        set(&mut key, "lightOptions/castsShadows", Value::Bool(true));
        set(&mut key, "lightOptions/shadowDiffusion", Value::Scalar(2.0));
        p.comp_mut(cid).unwrap().layers.extend([recv, key]);
        // Overlap tinted casters across bit 63. The others must still project into the frame.
        for i in 0..129 {
            let x = match i {
                61..=65 => 100.0,
                128 => 140.0,
                _ => 20.0,
            };
            let mut caster = solid3(&mut p, &comp, [0.9, 0.2, 0.1], 12, 12, [x, 50.0, 0.0]);
            set(&mut caster, "materialOptions/castsShadows", Value::Enum(2));
            set(&mut caster, "materialOptions/lightTransmission", Value::Scalar(65.0));
            set(&mut caster, "transform/opacity", Value::Scalar(30.0 + f64::from(i % 50)));
            p.comp_mut(cid).unwrap().layers.push(caster);
        }
        let r = Renderer::new(&p, &NoFootage, Default::default());
        let ctx = r.ctx(cid, p.comp(cid).unwrap(), Tick::ZERO);
        let scene = gather(&r, &ctx, &[&ctx.comp.layers[0]], out, true);
        let receiver = &scene.items[0];
        let all: Vec<_> = scene.extra.iter().filter(|c| !c.geos.is_empty()).collect();
        let mut key = scene.lights[0];
        key.dir = vec3(0.0, 0.0, 1.0);
        let mut ambient = key;
        ambient.kind = LightKind::Ambient;
        ambient.casts_shadows = false;
        for kind in [LightKind::Point, LightKind::Spot, LightKind::Parallel] {
            key.kind = kind;
            let mut lights = [ambient; 17];
            lights[15..].fill(key);
            let mut previous_red = 1.0;
            for n in [63, 64, 65, 66, 127, 128, 129] {
                let casters = &all[..n];
                let tail: Vec<_> = casters.iter().skip(64).map(|c| c.layer.id).collect();
                let mut shadows = Shadows::build(&lights, casters, Plan::Prefix);
                // Enable diagnostics without changing the process-wide logger.
                shadows.counts = Some(Box::default());
                let full_scans = || shadows.counts.as_ref().unwrap().indexed_full_scans.load(Ordering::Relaxed);
                let scan = Shadows::build(&[], casters, Plan::Standard);
                let center = shadows.transmission(receiver, 15, &key, vec3(100.0, 50.0, 50.0));
                assert_eq!(full_scans(), 0);

                // Ambient slots must not crowd out the second casting light.
                // Include every tail caster in the accounting, even at 129.
                let mut planned = Shadows::build(&lights, casters, Plan::CastingLights);
                planned.counts = Some(Box::default());
                let counts = planned.counts.as_ref().unwrap();
                let p = vec3(100.0, 50.0, 50.0);
                let actual = planned.transmission(receiver, 16, &key, p);
                assert_eq!(actual.map(f32::to_bits), scan.transmission(receiver, 16, &key, p).map(f32::to_bits));
                let culled = counts.culled.load(Ordering::Relaxed);
                assert!(culled > 0 && culled <= n.min(64) as u64);
                assert_eq!(counts.occlusion_tests.load(Ordering::Relaxed) + culled, n as u64);
                // An uncertain ray scans everything except the receiver itself.
                planned.transmission(casters[0], 16, &key, vec3(2.0 * super::LIMIT, 0.0, 0.0));
                assert_eq!(counts.rays.load(Ordering::Relaxed), 2);
                assert_eq!(counts.indexed_full_scans.load(Ordering::Relaxed), 1);
                assert_eq!(counts.culled.load(Ordering::Relaxed), culled);
                assert_eq!(counts.occlusion_tests.load(Ordering::Relaxed) + culled, (2 * n - 1) as u64);

                if n <= 66 {
                    assert!(center[0] > center[2] && center[0] < previous_red);
                    previous_red = center[0];
                }
                // Both scans visit the full list, but only the indexed light falls back.
                for (slot, x, expected_fallbacks) in [(16, 100.0, 0), (15, 2.0 * super::LIMIT, 1)] {
                    let mut ids = Vec::new();
                    shadows.visit_candidates(slot, &key, vec3(x, 50.0, 50.0), |c| ids.push(c.layer.id));
                    assert!(ids.into_iter().eq(casters.iter().map(|c| c.layer.id)));
                    assert_eq!(full_scans(), expected_fallbacks);
                }
                let mut visits = 0;
                let rays = 80..161;
                let full = n * rays.len();
                for x in rays {
                    let p = vec3(f64::from(x), 50.0, 50.0);
                    let mut ids = Vec::new();
                    shadows.visit_candidates(15, &key, p, |c| ids.push(c.layer.id));
                    visits += ids.len();
                    assert!(ids.ends_with(&tail));
                    let expected = scan.transmission(receiver, 15, &key, p);
                    for slot in [15, 16] {
                        let actual = shadows.transmission(receiver, slot, &key, p);
                        assert_eq!(actual.map(f32::to_bits), expected.map(f32::to_bits), "{kind:?} {n} {slot} {x}");
                    }
                }
                assert_eq!(full_scans(), 1, "bounded rays must not add fallbacks");
                eprintln!("{kind:?} {n} casters, slot 16: {visits}/{full} candidate visits");
                if n <= 66 {
                    assert!(visits * 4 <= full, "{kind:?} {n} casters: {visits}/{full} visits");
                }
            }
        }
    }

    #[test]
    fn parallel_offsets_keep_grazing_corners_and_uncertain_casters() {
        let bounds = [-2.0, -3.0, 2.0, 3.0];
        let world = Mat4::translate(vec3(110.0, 70.0, 100.0)) * Mat4::rotate_y(22.0) * Mat4::scale(vec3(-2.0, 1.0, 1.0));
        let mut casters = [(Mat4::translate(vec3(300.0, 500.0, 0.0)), bounds); 64];
        casters[0].0 = Mat4::scale(Vec3::ZERO);
        casters[63].0 = world.inverse().unwrap();
        for dir in [vec3(0.0, 0.0, 1.0), vec3(-1.0, 0.0, 1.0).normalize(), vec3(1.0, -1.0, -1.0).normalize()] {
            let table = Parallel::new(dir, 5.0, casters.into_iter()).unwrap();
            for x in [-22.0, 22.0] {
                for y in [-23.0, 23.0] {
                    let corner = world.apply(vec3(x, y, 0.0));
                    for distance in [4000.0, 900_000.0] {
                        let mask = table.candidates(corner + dir * distance);
                        assert_ne!(mask & (1 << 63), 0);
                        assert_ne!(mask & 1, 0);
                        assert_eq!(mask & 2, 0);
                    }
                }
            }
        }
    }

    #[test]
    fn grazing_rays_keep_the_whole_penumbra_but_drop_distant_casters() {
        let mut table = [[0; BINS]; 3];
        let light = vec3(100.0, 200.0, 300.0);
        let bounds = [-2.0, -3.0, 2.0, 3.0];
        let world = Mat4::translate(light + vec3(-100.0, 0.0, 100.0)) * Mat4::rotate_y(32.0) * Mat4::scale(vec3(-2.0, 1.0, 1.0));
        insert(&mut table, 63, world.inverse().unwrap(), bounds, light, 5.0);
        insert(&mut table, 1, Mat4::IDENTITY, bounds, light, 5.0);
        // A singular transform must never be culled.
        insert(&mut table, 0, Mat4::scale(Vec3::ZERO), bounds, light, 5.0);
        // At 5x the caster distance the radius reaches 20. Cross the
        // dominant-axis seam, including the extreme corners on both sides.
        for x in [-22.0, 0.0, 22.0] {
            for y in [-23.0, 0.0, 23.0] {
                let ray = (world.apply(vec3(x, y, 0.0)) - light) * 5.0;
                let mask = candidates(&table, ray);
                assert_ne!(mask & (1 << 63), 0);
                assert_ne!(mask & 1, 0);
                assert_eq!(mask & 2, 0);
            }
        }
    }
}
