//! Cache candidate casters by ray direction or parallel ray offset. Three
//! one-dimensional tables suffice: a ray must pass all three component tests.
//! A bit means "possibly", never a sampled shadow. Keep exact intersections,
//! filtering and colour transmission in stack order.

use super::{Item, LightKind, LightState, Mat4, Vec3, occlusion, vec3};

const BINS: usize = 128;
const INDEXED_LIGHTS: usize = 16;
const LIMIT: f64 = 1e7;

type Directions = [[u64; BINS]; 3];

enum Table {
    Radial(Box<Directions>),
    Parallel(Box<Parallel>),
}

pub(super) struct Shadows<'a> {
    casters: &'a [&'a Item<'a>],
    tables: Vec<Option<Table>>,
}

impl<'a> Shadows<'a> {
    pub(super) fn new(lights: &[LightState], casters: &'a [&'a Item<'a>]) -> Self {
        // Bound setup and memory. Small runs and unindexed lights keep the scan.
        let mut tables = Vec::new();
        if (4..=64).contains(&casters.len()) {
            for l in lights.iter().take(INDEXED_LIGHTS) {
                tables.push(match l.kind {
                    LightKind::Point | LightKind::Spot if l.casts_shadows && bounded(l.pos) => {
                        let mut table = Box::new([[0; BINS]; 3]);
                        for (i, c) in casters.iter().enumerate() {
                            insert(&mut table, i, c.winv, c.bounds, l.pos, l.shadow_diffusion);
                        }
                        Some(Table::Radial(table))
                    }
                    LightKind::Parallel if l.casts_shadows => {
                        Parallel::new(l.dir, l.shadow_diffusion, casters.iter().map(|c| (c.winv, c.bounds))).map(Table::Parallel)
                    }
                    _ => None,
                });
            }
        }
        Self { casters, tables }
    }

    pub(super) fn transmission(&self, receiver: &Item, li: usize, l: &LightState, p: Vec3) -> [f32; 3] {
        let mut tr = [1.0f32; 3];
        let mut visit = |c: &Item| {
            if c.layer.id != receiver.layer.id {
                let o = occlusion(c, p, l);
                for k in 0..3 {
                    tr[k] *= o[k];
                }
            }
        };
        let mask = match self.tables.get(li) {
            Some(Some(Table::Radial(table))) if bounded(p) && p != l.pos => Some(candidates(table, p - l.pos)),
            Some(Some(Table::Parallel(table))) if bounded(p) => Some(table.candidates(p)),
            _ => None,
        };
        if let Some(mut mask) = mask {
            while mask != 0 {
                visit(self.casters[mask.trailing_zeros() as usize]);
                mask &= mask - 1;
            }
        } else {
            for c in self.casters {
                visit(c);
            }
        }
        tr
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
        let mut boxes = [None; 64];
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
            let ranges = extent.map_or([(0, BINS - 1); 3], |(lo, hi)| {
                std::array::from_fn(|j| (table.bin(j, lo[j]), table.bin(j, hi[j])))
            });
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
