//! The sky director's cloud actors (custom sky system, stage b, 2026-12-12).
//!
//! The references paint cumulus as sculpted heaps: a few large, crisp, billowed masses with a flat base and a domed
//! top, cream on the sun side and blue-grey on the shade side, against clear blue. Noise volumes (the old slab and the
//! marched noise layer) read as soft blobs or flat plates. So each cloud here is an authored shape: a cluster of
//! spheres (a base row, a middle tier, a crown; taller stacks for towers) that the march pass ray-traces as one smooth
//! signed-distance surface, cut flat at the base and roughened by Worley billows, and lights at runtime from the sun or
//! moon (`cloud_march.wgsl` `march_actors`).
//!
//! Placement is procedural and stable: the sky is a grid of cells in a frame that drifts with the wind, and each cell
//! holds at most one cloud chosen by a hash of the cell (type, size, turn, puff layout), so a cloud keeps its shape for
//! as long as it is in view and moves rigidly with the wind. Coverage is the share of cells that hold a cloud, bent by a
//! slow regional field so one side of the sky can be clear and another busy. Clouds drop with the planet's curvature
//! and are spawned out past the horizon, so they never pop in view.

use bevy::prelude::*;

/// Most actors the march pass reads.
pub const MAX_ACTORS: usize = 64;
/// Most spheres per actor, and in all.
pub const MAX_PUFFS_EACH: usize = 14;
pub const MAX_PUFFS: usize = MAX_ACTORS * MAX_PUFFS_EACH;
/// The uniform: one header, two rows per actor, one per sphere.
pub const ACTOR_ROWS: usize = 1 + MAX_ACTORS * 2 + MAX_PUFFS;

/// What a zone's sky asks of the cumulus (the preset's cloud block; defaults are Hollowmere's fair weather).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CumulusLayer {
    /// Share of grid cells that hold a cloud in fair weather (weather cover adds to it).
    pub cover: f32,
    /// Cloud base above the world's zero, yards.
    pub base: f32,
    /// Grid cell edge, yards (spacing between clouds).
    pub cell: f32,
    /// Smallest and largest cloud width, yards.
    pub width: [f32; 2],
    /// Share of clouds that grow into towers.
    pub towers: f32,
    /// Wind, yards per second (x east, z south in Bevy space).
    pub wind: [f32; 2],
}

impl Default for CumulusLayer {
    fn default() -> Self {
        let k = knobs();
        CumulusLayer {
            cover: k[0],
            base: k[1],
            cell: k[2],
            width: [k[3], k[4]],
            towers: k[5],
            wind: [6.0, 2.2],
        }
    }
}

/// Dev knobs, read once: `LAB_SKY_CU=cover,base,cell,wmin,wmax,towers`.
fn knobs() -> [f32; 6] {
    static K: std::sync::OnceLock<[f32; 6]> = std::sync::OnceLock::new();
    *K.get_or_init(|| {
        let mut k = [0.70, 1400.0, 2000.0, 600.0, 1700.0, 0.25];
        if let Ok(v) = std::env::var("LAB_SKY_CU") {
            for (i, x) in v.split(',').take(6).enumerate() {
                k[i] = x.trim().parse().unwrap_or(k[i]);
            }
        }
        k
    })
}

/// Spawn reach, yards: past the horizon of a 1500 yd deck on the shader's 60 km planet.
const REACH: f32 = 15000.0;
const PLANET: f32 = 60000.0;

fn hash(x: i32, y: i32, s: u32) -> u32 {
    let mut h = (x as u32).wrapping_mul(0x8da6_b343) ^ (y as u32).wrapping_mul(0xd816_3841) ^ s.wrapping_mul(0x9e37_79b1);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2c1b_3c6d);
    h ^= h >> 12;
    h = h.wrapping_mul(0x297a_2d39);
    h ^ (h >> 15)
}

fn u(h: u32) -> f32 {
    (h >> 8) as f32 / 16_777_216.0
}

/// A small random stream for one actor.
struct Rng(u32);
impl Rng {
    fn next(&mut self) -> f32 {
        self.0 = hash(self.0 as i32, 0x51, 7);
        u(self.0)
    }
    fn range(&mut self, a: f32, b: f32) -> f32 {
        a + (b - a) * self.next()
    }
}

/// Smooth value noise over cell indices (the regional field: clear and busy parts of the sky).
fn region(x: f32, y: f32) -> f32 {
    let (ix, iy) = (x.floor() as i32, y.floor() as i32);
    let (fx, fy) = (x - x.floor(), y - y.floor());
    let s = |t: f32| t * t * (3.0 - 2.0 * t);
    let v = |a: i32, b: i32| u(hash(a, b, 91));
    let a = v(ix, iy) + (v(ix + 1, iy) - v(ix, iy)) * s(fx);
    let b = v(ix, iy + 1) + (v(ix + 1, iy + 1) - v(ix, iy + 1)) * s(fx);
    a + (b - a) * s(fy)
}

/// The puffs of one cloud in its own frame (base at y 0, centred on x z 0): `[x, y, z, r]`.
fn shape(seed: u32, width: f32, tower: f32) -> Vec<[f32; 4]> {
    let mut r = Rng(seed);
    let mut out = Vec::with_capacity(MAX_PUFFS_EACH);
    let w = width;
    let depth = r.range(0.45, 0.75); // how deep across the cloud is, against its width
    // Base row: a line of round lumps along the cloud's long axis, their middles just above the flat base.
    let nb = 5 + (r.next() * 4.0) as usize;
    for k in 0..nb {
        let f = k as f32 / (nb - 1) as f32;
        let rr = w * r.range(0.13, 0.19) * (1.0 - 0.35 * (2.0 * f - 1.0).abs());
        let x = (f - 0.5) * w * 0.92 + r.range(-0.05, 0.05) * w;
        let z = r.range(-0.18, 0.18) * w * depth;
        out.push([x, rr * 0.22, z, rr]);
    }
    // Middle tier: bigger lumps over the middle of the row.
    let nm = 2 + (r.next() * 3.0) as usize;
    let lift = 1.0 + 0.6 * tower;
    for k in 0..nm {
        let f = if nm == 1 { 0.5 } else { k as f32 / (nm - 1) as f32 };
        let rr = w * r.range(0.17, 0.24);
        let x = (f - 0.5) * w * 0.48 + r.range(-0.06, 0.06) * w;
        let z = r.range(-0.12, 0.12) * w * depth;
        out.push([x, w * 0.17 * lift + rr * 0.35, z, rr]);
    }
    // Crown: one to three domes; towers stack more on top.
    // Each crown lobe leans off the one below (a column of spheres read as a snowman), and towers grow a side lobe per
    // tier so they widen into a cauliflower, not a stack.
    let nt = 1 + (r.next() * 2.4) as usize + (tower * 3.0) as usize;
    let mut y = w * 0.33 * lift;
    let mut x = r.range(-0.12, 0.12) * w;
    for k in 0..nt {
        if out.len() >= MAX_PUFFS_EACH {
            break;
        }
        let rr = w * r.range(0.15, 0.22) * (1.0 - 0.07 * k as f32);
        let z = r.range(-0.10, 0.10) * w * depth;
        out.push([x, y + rr * 0.3, z, rr]);
        if tower > 0.4 && out.len() < MAX_PUFFS_EACH {
            let side = if r.next() < 0.5 { -1.0 } else { 1.0 };
            out.push([x + side * rr * r.range(0.8, 1.1), y + rr * r.range(-0.1, 0.25), z + r.range(-0.3, 0.3) * rr, rr * r.range(0.6, 0.8)]);
        }
        y += rr * r.range(0.40, 0.70) * tower.max(0.25).sqrt();
        x += r.range(-0.45, 0.45) * rr;
    }
    // A random turn about the vertical, so the long axes do not line up.
    let a = r.range(0.0, std::f32::consts::TAU);
    let (s, c) = a.sin_cos();
    for p in &mut out {
        let (x, z) = (p[0], p[2]);
        p[0] = x * c - z * s;
        p[2] = x * s + z * c;
    }
    out.truncate(MAX_PUFFS_EACH);
    out
}

/// The uniform rows for this frame: header `[count, ox, oy, oz]` (the wind frame's origin relative to the camera,
/// for billows that move with the clouds); per actor `[cx, cy, cz, bound]` and `[first puff, puffs, base y, billow]`
/// (camera-relative); per puff `[x, y, z, r]` camera-relative. `cover` is the weather's extra cover 0..1.
pub fn build(cam: Vec3, time: f32, cover: f32, layer: &CumulusLayer) -> Vec<[f32; 4]> {
    let mut rows = vec![[0.0f32; 4]; ACTOR_ROWS];
    let drift = Vec2::new(layer.wind[0], layer.wind[1]) * time;
    let q = Vec2::new(cam.x, cam.z) - drift;
    let cell = layer.cell.max(400.0);
    let n = (REACH / cell).ceil() as i32 + 1;
    let (cx, cy) = ((q.x / cell).floor() as i32, (q.y / cell).floor() as i32);
    let p_base = (layer.cover + 0.75 * cover).clamp(0.0, 1.0);
    let mut picks: Vec<(f32, i32, i32, Vec2)> = Vec::new();
    for j in -n..=n {
        for i in -n..=n {
            let (gx, gy) = (cx + i, cy + j);
            let h = hash(gx, gy, 3);
            let at = Vec2::new((gx as f32 + 0.15 + 0.7 * u(hash(gx, gy, 4))) * cell, (gy as f32 + 0.15 + 0.7 * u(hash(gx, gy, 5))) * cell);
            let d = at.distance(q);
            if d > REACH {
                continue;
            }
            // Regional field: about 1.6x the cover in busy regions, a third of it in clear ones.
            let reg = region(gx as f32 / 4.5, gy as f32 / 4.5);
            let p = p_base * (0.35 + 1.3 * reg * reg);
            if u(h) < p {
                picks.push((d, gx, gy, at));
            }
        }
    }
    picks.sort_by(|a, b| a.0.total_cmp(&b.0));
    picks.truncate(MAX_ACTORS);
    let mut count = 0usize;
    let mut puff_at = 0usize;
    for (d, gx, gy, at) in picks {
        let h = hash(gx, gy, 6);
        let size = u(hash(gx, gy, 7));
        let width = layer.width[0] + (layer.width[1] - layer.width[0]) * size.powf(1.6);
        let tower = if u(hash(gx, gy, 8)) < layer.towers { 0.5 + 0.5 * u(hash(gx, gy, 9)) } else { 0.15 * u(hash(gx, gy, 9)) };
        let base = layer.base + 250.0 * (u(hash(gx, gy, 10)) - 0.5) - d * d / (2.0 * PLANET);
        let puffs = shape(h, width, tower);
        let world = at + drift;
        let o = Vec3::new(world.x - cam.x, base - cam.y, world.y - cam.z);
        let mut centre = Vec3::ZERO;
        for p in &puffs {
            centre += Vec3::new(p[0], p[1], p[2]);
        }
        centre /= puffs.len() as f32;
        let billow = width * 0.05;
        let mut bound = 0.0f32;
        for p in &puffs {
            bound = bound.max(Vec3::new(p[0], p[1], p[2]).distance(centre) + p[3] + billow);
        }
        let first = 1 + MAX_ACTORS * 2 + puff_at;
        for (k, p) in puffs.iter().enumerate() {
            rows[first + k] = [o.x + p[0], o.y + p[1], o.z + p[2], p[3]];
        }
        let c = o + centre;
        rows[1 + count * 2] = [c.x, c.y, c.z, bound];
        rows[2 + count * 2] = [first as f32, puffs.len() as f32, o.y, billow];
        puff_at += puffs.len();
        count += 1;
    }
    let origin = Vec3::new(-drift.x, 0.0, -drift.y) - Vec3::new(0.0, 0.0, 0.0);
    // The billow frame: world point minus the drift, relative to the camera, so `p_rel + origin` is fixed on a cloud.
    rows[0] = [count as f32, cam.x + origin.x, cam.y, cam.z + origin.z];
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_the_uniform_and_is_stable() {
        let layer = CumulusLayer::default();
        let a = build(Vec3::new(-30.0, 20.0, 7500.0), 10.0, 0.0, &layer);
        assert_eq!(a.len(), ACTOR_ROWS);
        let n = a[0][0] as usize;
        assert!(n > 5 && n <= MAX_ACTORS, "{n} clouds");
        let b = build(Vec3::new(-30.0, 20.0, 7500.0), 10.0, 0.0, &layer);
        assert_eq!(a, b);
    }
}
