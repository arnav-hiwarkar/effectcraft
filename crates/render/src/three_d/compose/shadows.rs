//! Cache candidate casters by direction from each point or spot light. Three
//! one-dimensional tables suffice: a ray must pass all three component tests.
//! A bit means "possibly", never a sampled shadow. Keep exact intersections,
//! filtering and colour transmission in stack order.

use super::{Item, LightKind, LightState, Mat4, Vec3, occlusion, vec3};

const BINS: usize = 128;
const INDEXED_LIGHTS: usize = 16;
const LIMIT: f64 = 1e7;

type Directions = [[u64; BINS]; 3];

pub(super) struct Shadows<'a> {
    casters: &'a [&'a Item<'a>],
    tables: Vec<Option<Box<Directions>>>,
}

impl<'a> Shadows<'a> {
    pub(super) fn new(lights: &[LightState], casters: &'a [&'a Item<'a>]) -> Self {
        // Bound both setup and memory. Small runs, parallel lights (whose
        // rays have no common origin) and unindexed lights keep the scan.
        let mut tables = Vec::new();
        if (4..=64).contains(&casters.len()) {
            for l in lights.iter().take(INDEXED_LIGHTS) {
                let index = l.casts_shadows && matches!(l.kind, LightKind::Point | LightKind::Spot) && bounded(l.pos);
                tables.push(index.then(|| {
                    let mut table = Box::new([[0; BINS]; 3]);
                    for (i, c) in casters.iter().enumerate() {
                        insert(&mut table, i, c.winv, c.bounds, l.pos, l.shadow_diffusion);
                    }
                    table
                }));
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
        if let Some(Some(table)) = self.tables.get(li)
            && bounded(p)
            && p != l.pos
        {
            let mut mask = candidates(table, p - l.pos);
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

fn coverage(winv: Mat4, bounds: [f64; 4], light: Vec3, diffusion: f64) -> Option<[(usize, usize); 3]> {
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

    // occlusion caps the radius at 4 times the light's diffusion. Enclose
    // the entire expanded plane in a box relative to the light. One extra
    // world unit covers the round trip (<= 0.1 at LIMIT) and arithmetic
    // on the ray (layer coordinates <= 3e9, inverse row sums <= 192).
    let r = 4.0 * diffusion;
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for x in [bounds[0] - r, bounds[2] + r] {
        for y in [bounds[1] - r, bounds[3] + r] {
            let d = world.apply(vec3(x, y, 0.0)) - light;
            if !bounded(d) {
                return None;
            }
            for (i, v) in [d.x, d.y, d.z].into_iter().enumerate() {
                lo[i] = lo[i].min(v - 1.0);
                hi[i] = hi[i].max(v + 1.0);
            }
        }
    }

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

#[cfg(test)]
mod tests {
    use super::{BINS, Mat4, Vec3, candidates, insert, vec3};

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
