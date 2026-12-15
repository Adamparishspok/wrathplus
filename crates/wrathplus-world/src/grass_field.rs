//! Opt-in blade-geometry grass near the camera (`WOW_GRASS=1`; `WOW_GRASS=feronia` is the older
//! instanced-card trial in `grass_feronia`). Each grass-painted terrain chunk near the camera is
//! scattered from its alpha maps and heights into 4x4 sub-cells; a sub-cell is ONE merged mesh of
//! tapered blades, so there is no texture and no alpha: the silhouette is the geometry.
//!
//! This crate only builds the meshes and tags them [`GrassFieldCell`]; the app gives them the
//! ground-cover material (wind, unit push, ground tie, distance fade), which lives beside the other
//! cover in `wrathplus-app-world::custom_gltf::cover_fx`. What each vertex carries for that shader:
//!
//! * colour: the terrain palette colour under the blade (linear), darker at the root, lighter and a
//!   touch warmer at the tip; **alpha 0 marks the vertex as field grass**;
//! * UV_0.x: the fade-out distance in yards (blades shrink into the ground toward it);
//! * UV_1: the packed blade root and the height above it, as `cover_fx::pack` does for tufts.
//!
//! Tunables: `WOW_GRASS_RADIUS` (yd, 40), `WOW_GRASS_DENSITY` (clumps per sq yd, 9),
//! `WOW_GRASS_BLADES` (blades per clump, 6), `WOW_GRASS_SCALE` (1.0), `WOW_GRASS_GAIN` (colour, 0.95).

use std::collections::HashMap;

use bevy::asset::RenderAssetUsages;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;

use crate::grass_feronia::{env_f32, layer_grass, rng_next, weights};
use crate::terrain_stream::TerrainStreamer;
use crate::view::WorldCamera;
use wrathplus_assets::coords::wow_to_bevy;
use wrathplus_assets::AdtTile;
use wrathplus_formats::{ChunkMesh, CHUNK_SIZE};

pub(crate) struct GrassFieldPlugin;

impl Plugin for GrassFieldPlugin {
    fn build(&self, app: &mut App) {
        // On by default since 2026-12-14; `WOW_GRASS=0` turns it off, `feronia` hands over to the card trial.
        if matches!(std::env::var("WOW_GRASS").as_deref(), Ok("0" | "feronia")) {
            return;
        }
        app.init_resource::<FieldState>().add_systems(Update, stream_field);
    }
}

/// One merged sub-cell of field grass, waiting for (or wearing) the app's cover material.
#[derive(Component)]
pub struct GrassFieldCell;

const MAX_SLOPE: f32 = 0.8;
const BUILD_MARGIN: f32 = 4.0;
const DROP_HYSTERESIS: f32 = 10.0;
const SUB: usize = 4;

struct Built {
    asset: AssetId<AdtTile>,
    ents: Vec<Entity>,
}

#[derive(Resource, Default)]
struct FieldState {
    chunks: HashMap<(i32, i32, u16), Built>,
}

#[derive(Clone, Copy)]
struct Cfg {
    radius: f32,
    density: f32,
    blades: usize,
    scale: f32,
    gain: f32,
}

#[derive(Default)]
struct CellMesh {
    pos: Vec<[f32; 3]>,
    nrm: Vec<[f32; 3]>,
    col: Vec<[f32; 4]>,
    uv0: Vec<[f32; 2]>,
    uv1: Vec<[f32; 2]>,
    idx: Vec<u32>,
}

/// `cover_fx::pack`: a root (x, z in the mesh's space, within 48 yd of its origin) and a height.
fn pack(root_x: f32, root_z: f32, height: f32) -> [f32; 2] {
    let q = |v: f32| ((v + 48.0) * 42.0).round().clamp(0.0, 4095.0);
    [q(root_x) * 4096.0 + q(root_z), height.max(0.0)]
}

/// One tapered, leaning blade: two base corners, two mid corners, a tip (5 vertices, 3 triangles).
fn push_blade(m: &mut CellMesh, root: Vec3, yaw: f32, lean: f32, height: f32, width: f32, rgb: Vec3, fade: f32) {
    let (s, c) = yaw.sin_cos();
    let side = Vec3::new(c, 0.0, s);
    let fwd = Vec3::new(-s, 0.0, c);
    // (along the side, height fraction, forward lean fraction)
    let pts = [(-0.5, 0.0, 0.0), (0.5, 0.0, 0.0), (-0.36, 0.5, 0.22), (0.36, 0.5, 0.22), (0.0, 1.0, 1.0)];
    let base = m.pos.len() as u32;
    // The quantised root the shader will decode: heights must be measured from the same point.
    let uv_root = pack(root.x, root.z, 0.0)[0];
    let n = (Vec3::Y * 0.85 + fwd * 0.15 * lean.signum()).normalize();
    for (a, h, l) in pts {
        let p = root + side * (a * width) + Vec3::Y * (h * height) + fwd * (l * lean * height);
        m.pos.push(p.to_array());
        m.nrm.push(n.to_array());
        // root 0.80x the ground colour, tip 1.45x and a little warmer
        let k = 0.80 + 0.65 * h;
        let warm = Vec3::new(1.0 + 0.10 * h, 1.0 + 0.04 * h, 1.0 - 0.12 * h);
        let cl = rgb * k * warm;
        m.col.push([cl.x, cl.y, cl.z, 0.0]);
        m.uv0.push([fade, 0.0]);
        m.uv1.push([uv_root, h * height]);
    }
    m.idx.extend_from_slice(&[base, base + 1, base + 2, base + 1, base + 3, base + 2, base + 2, base + 3, base + 4]);
}

/// Scatter one chunk into 4x4 sub-cell meshes; returns the entities and the blade count.
fn build_chunk(commands: &mut Commands, meshes: &mut Assets<Mesh>, chunk: &ChunkMesh, seed: u64, cfg: Cfg) -> (Vec<Entity>, usize) {
    let layers = layer_grass(chunk);
    if chunk.positions.len() < 145 || layers.iter().all(Option::is_none) {
        return (Vec::new(), 0);
    }
    let (nx, ny) = (chunk.positions[0][0], chunk.positions[0][1]);
    let n = ((cfg.density * CHUNK_SIZE * CHUNK_SIZE).sqrt().ceil() as usize).max(1);
    let step = CHUNK_SIZE / n as f32;
    let sub = CHUNK_SIZE / SUB as f32;
    let mut rng = seed;
    let mut cells: Vec<CellMesh> = (0..SUB * SUB).map(|_| CellMesh::default()).collect();
    // Sub-cell origins (Bevy space): the centre of each sub-cell at the chunk's corner height.
    let origin = |ci: usize, cj: usize| wow_to_bevy([nx - (ci as f32 + 0.5) * sub, ny - (cj as f32 + 0.5) * sub, chunk.positions[0][2]]);
    let h = |x: f32, y: f32| chunk.height_at([x, y, 0.0]);
    let mut total = 0;
    for i in 0..n {
        for j in 0..n {
            let (fi, fj) = ((i as f32 + rng_next(&mut rng)) * step, (j as f32 + rng_next(&mut rng)) * step);
            let (keep, sc) = (rng_next(&mut rng), rng_next(&mut rng));
            let (x, y) = (nx - fi, ny - fj);
            let Some(z) = h(x, y) else { continue };
            let dx = h(x - 0.5, y).map_or(0.0, |a| a - h(x + 0.5, y).unwrap_or(a));
            let dy = h(x, y - 0.5).map_or(0.0, |a| a - h(x, y + 0.5).unwrap_or(a));
            if dx.hypot(dy) > MAX_SLOPE {
                continue;
            }
            let (row, col) = (((fi / CHUNK_SIZE) * 64.0) as usize, ((fj / CHUNK_SIZE) * 64.0) as usize);
            let w = weights(chunk, row.min(63), col.min(63), layers.len());
            let (mut mask, mut rgb) = (0.0, Vec3::ZERO);
            for (k, g) in layers.iter().enumerate().take(8) {
                if let Some(c) = g {
                    mask += w[k];
                    rgb += *c * w[k];
                }
            }
            // Grass thins out toward paths and bare ground: fewer and shorter where the paint is weak.
            if mask < 0.5 || keep > (mask - 0.4) / 0.5 {
                continue;
            }
            // The palette greens read bluer and brighter under the cover lighting than the painted ground beside them:
            // pull them toward its yellow-green.
            let rgb = rgb / mask * Vec3::new(0.94, 0.85, 0.61) * cfg.gain;
            let (ci, cj) = ((i * SUB / n).min(SUB - 1), (j * SUB / n).min(SUB - 1));
            let o = origin(ci, cj);
            let cell = &mut cells[ci * SUB + cj];
            let clump_h = cfg.scale * (0.18 + 0.16 * sc) * (0.25 + 0.75 * ((mask - 0.5) / 0.4).clamp(0.0, 1.0)); // short at path edges, full in solid grass
            for _ in 0..cfg.blades {
                let (r, a) = (rng_next(&mut rng).sqrt() * 0.20, rng_next(&mut rng) * std::f32::consts::TAU);
                let (bx, by) = (x + r * a.cos(), y + r * a.sin());
                let bz = h(bx, by).unwrap_or(z);
                let root = wow_to_bevy([bx, by, bz]) - o - Vec3::Y * 0.02;
                let yaw = rng_next(&mut rng) * std::f32::consts::TAU;
                let lean = 0.15 + 0.45 * rng_next(&mut rng);
                let hgt = clump_h * (0.65 + 0.6 * rng_next(&mut rng));
                let tint = 0.88 + 0.24 * rng_next(&mut rng);
                push_blade(cell, root, yaw, lean, hgt, 0.035 + 0.025 * rng_next(&mut rng), rgb * tint, cfg.radius);
                total += 1;
            }
        }
    }
    let mut ents = Vec::new();
    for (k, c) in cells.into_iter().enumerate() {
        if c.idx.is_empty() {
            continue;
        }
        let mut mesh = Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::RENDER_WORLD);
        mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, c.pos);
        mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, c.nrm);
        mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, c.col);
        mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, c.uv0);
        mesh.insert_attribute(Mesh::ATTRIBUTE_UV_1, c.uv1);
        mesh.insert_indices(Indices::U32(c.idx));
        ents.push(commands.spawn((GrassFieldCell, Mesh3d(meshes.add(mesh)), Transform::from_translation(origin(k / SUB, k % SUB)), Visibility::default())).id());
    }
    (ents, total)
}

fn stream_field(
    mut commands: Commands,
    mut state: ResMut<FieldState>,
    cam: Query<&GlobalTransform, With<WorldCamera>>,
    streamer: Option<Res<TerrainStreamer>>,
    tiles: Res<Assets<AdtTile>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut changes: MessageReader<crate::world_map::MapChange>,
) {
    let Some(streamer) = streamer else { return };
    let Some(cam) = cam.iter().next() else { return };
    if !changes.is_empty() {
        changes.clear();
        for (_, b) in state.chunks.drain() {
            b.ents.into_iter().for_each(|e| commands.entity(e).try_despawn());
        }
    }
    let cfg = Cfg {
        radius: env_f32("WOW_GRASS_RADIUS", 40.0).max(5.0),
        density: env_f32("WOW_GRASS_DENSITY", 9.0).max(0.1),
        blades: env_f32("WOW_GRASS_BLADES", 6.0).clamp(1.0, 12.0) as usize,
        scale: env_f32("WOW_GRASS_SCALE", 1.0),
        gain: env_f32("WOW_GRASS_GAIN", 0.95),
    };
    let (build_d, drop_d) = (cfg.radius + BUILD_MARGIN, cfg.radius + BUILD_MARGIN + DROP_HYSTERESIS);
    let c = Vec2::new(cam.translation().x, cam.translation().z);
    // Horizontal distance from the camera to a chunk's footprint (Bevy x = -wow y, z = -wow x).
    let dist = |nw: [f32; 3], size: f32| {
        let (lo, hi) = (Vec2::new(-nw[1], -nw[0]), Vec2::new(-nw[1] + size, -nw[0] + size));
        (lo - c).max(c - hi).max(Vec2::ZERO).length()
    };
    let live: HashMap<(i32, i32), AssetId<AdtTile>> = streamer.loaded_tiles().map(|(k, h)| (k, h.id())).collect();
    let mut stale = Vec::new();
    for (key, b) in &state.chunks {
        let far = live
            .get(&(key.0, key.1))
            .and_then(|id| tiles.get(*id))
            .and_then(|t| t.chunks.get(key.2 as usize))
            .is_none_or(|ch| ch.positions.first().is_none_or(|p| dist(*p, CHUNK_SIZE) > drop_d));
        if far || live.get(&(key.0, key.1)) != Some(&b.asset) {
            stale.push(*key);
        }
    }
    for k in stale {
        if let Some(b) = state.chunks.remove(&k) {
            b.ents.into_iter().for_each(|e| commands.entity(e).try_despawn());
        }
    }
    // The nearest missing chunk: one build a frame keeps the hitch to a single chunk's blades.
    let mut best: Option<(f32, (i32, i32, u16), AssetId<AdtTile>)> = None;
    for (&(tx, ty), &id) in &live {
        let Some(tile) = tiles.get(id) else { continue };
        if tile.chunks.len() == 256 && dist(tile.chunks[0].positions.first().copied().unwrap_or_default(), CHUNK_SIZE * 16.0) > build_d {
            continue;
        }
        for (i, ch) in tile.chunks.iter().enumerate() {
            let Some(p) = ch.positions.first() else { continue };
            let d = dist(*p, CHUNK_SIZE);
            if d <= build_d && !state.chunks.contains_key(&(tx, ty, i as u16)) && best.is_none_or(|b| d < b.0) {
                best = Some((d, (tx, ty, i as u16), id));
            }
        }
    }
    let Some((_, key, id)) = best else { return };
    let Some(ch) = tiles.get(id).and_then(|t| t.chunks.get(key.2 as usize)) else { return };
    let seed = ((key.0 as u64) << 40) ^ ((key.1 as u64) << 24) ^ ((ch.index_x as u64) << 12) ^ ch.index_y as u64 ^ 0x6669_656c_64;
    let (ents, n) = build_chunk(&mut commands, &mut meshes, ch, seed, cfg);
    if n > 0 {
        debug!("grass field: chunk {key:?} {n} blades in {} cells", ents.len());
    }
    state.chunks.insert(key, Built { asset: id, ents });
}
