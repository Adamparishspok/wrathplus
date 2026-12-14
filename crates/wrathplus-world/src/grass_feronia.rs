//! Opt-in dense grass near the camera, drawn as `bevy_feronia` instanced wind-affected blades.
//! Off unless `WOW_GRASS=feronia` (`WOW_GRASS=1` is the blade-geometry field in `grass_field`). Tunables: `WOW_GRASS_RADIUS` (yd, 45), `WOW_GRASS_DENSITY` (blades per
//! sq yd, 2.0), `WOW_GRASS_SCALE` (blade scale, 1.0), `WOW_GRASS_GAIN` (colour gain, 1.0).
//! The scatter pipeline is bypassed: each terrain chunk near the camera is scattered here from its
//! alpha maps and heights, split into 4x4 sub-cells (one entity and one colour each).

use std::collections::HashMap;
use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::camera::primitives::Aabb;
use bevy::camera::visibility::NoAutoAabb;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use bevy::render::batching::NoAutomaticBatching;
use bevy_eidolon::prelude::{InstanceData, InstanceMaterialData, InstancedMeshMaterial};
use bevy_feronia::prelude::*;

use crate::clutter::GroundClutter;
use crate::terrain_stream::TerrainStreamer;
use crate::view::WorldCamera;
use wrathplus_assets::coords::wow_to_bevy;
use wrathplus_assets::{AdtTile, LockRecover, WorldAssets};
use wrathplus_formats::{load_m2_mesh, ChunkMesh, CHUNK_SIZE};

pub(crate) struct GrassFeroniaPlugin;

impl Plugin for GrassFeroniaPlugin {
    fn build(&self, app: &mut App) {
        if std::env::var("WOW_GRASS").as_deref() != Ok("feronia") {
            return;
        }
        app.add_plugins((WindPlugin, InstancedWindAffectedPlugin))
            .insert_resource(GlobalWind::from(WindPreset::Mild))
            .init_resource::<GrassState>()
            .add_systems(Update, (stream_grass, sync_grass_wind).chain());
    }
}

/// Grass layers (lowercase texture stem) and the sRGB colour of each, from `PAL_RGB` in `world_gen.py`.
const GRASS_COLOURS: [(&str, [u8; 3]); 7] = [
    ("labgrass", [96, 138, 60]),
    ("labgrass2", [120, 140, 62]),
    ("labgrass3", [80, 132, 64]),
    ("labmeadow", [76, 128, 44]),
    ("labmeadow2", [104, 146, 52]),
    ("lablushmeadow", [67, 111, 43]),
    ("labalpineturf", [112, 112, 34]),
];
const MAX_SLOPE: f32 = 0.8; // rise over run, about 39 degrees
const BUILDS_PER_FRAME: usize = 3;
const BUILD_MARGIN: f32 = 6.0;
const DROP_HYSTERESIS: f32 = 10.0;
const SUB: usize = 4;

struct Built {
    asset: AssetId<AdtTile>,
    ents: Vec<Entity>,
}

#[derive(Resource, Default)]
struct GrassState {
    /// Blade mesh and its material, made once the first grass tile is loaded.
    blade: Option<(Handle<Mesh>, Handle<InstancedWindAffectedMaterial>, Vec3)>,
    searched_at: u32,
    frame: u32,
    chunks: HashMap<(i32, i32, u16), Built>,
}

pub(crate) fn env_f32(k: &str, d: f32) -> f32 {
    std::env::var(k).ok().and_then(|s| s.parse().ok()).unwrap_or(d)
}

/// Per-layer grass colour (linear), `None` for a non-grass layer.
pub(crate) fn layer_grass(chunk: &ChunkMesh) -> Vec<Option<Vec3>> {
    chunk
        .layer_textures
        .iter()
        .map(|t| {
            let stem = t.rsplit(['\\', '/']).next().unwrap_or(t).to_lowercase();
            let stem = stem.strip_suffix(".blp").unwrap_or(&stem);
            GRASS_COLOURS.iter().find(|(n, _)| *n == stem).map(|(_, c)| {
                let l = Color::srgb_u8(c[0], c[1], c[2]).to_linear();
                Vec3::new(l.red, l.green, l.blue)
            })
        })
        .collect()
}

/// Layer weights at a chunk texel: `w_k = a_k * prod_{j>k}(1 - a_j)`, `w_0 = prod(1 - a_i)`.
pub(crate) fn weights(chunk: &ChunkMesh, row: usize, col: usize, n: usize) -> [f32; 8] {
    let at = |m: &Option<Vec<u8>>, c: usize| {
        m.as_ref().map_or(0.0, |v| v.get((row * 64 + col) * 4 + c).copied().unwrap_or(0) as f32 / 255.0)
    };
    let mut a = [0.0f32; 8];
    for k in 1..n.min(8) {
        a[k] = if k < 4 { at(&chunk.alpha_map, k - 1) } else { at(&chunk.alpha_map_hi, k - 4) };
    }
    let mut w = [0.0f32; 8];
    let mut cover = 1.0;
    for k in (0..n.min(8)).rev() {
        w[k] = if k == 0 { cover } else { a[k] * cover };
        cover *= 1.0 - a[k];
    }
    w
}

pub(crate) fn rng_next(s: &mut u64) -> f32 {
    *s = s.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *s;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    ((z ^ (z >> 31)) >> 40) as f32 / (1u64 << 24) as f32
}

/// A ground-cover model that reads as grass: stock `*grass*` doodads and our own `LabTuft*` tufts.
fn is_blade(m: &str) -> bool {
    let m = m.to_lowercase();
    m.contains("grass") || m.contains("tuft")
}

/// Find a grass blade model through the ground-effect catalog and build the mesh and material.
fn make_blade(
    chunk_sets: &[&ChunkMesh],
    catalog: &GroundClutter,
    assets: &mut WorldAssets,
    meshes: &mut Assets<Mesh>,
    mats: &mut Assets<InstancedWindAffectedMaterial>,
    noise: Handle<Image>,
) -> Option<(Handle<Mesh>, Handle<InstancedWindAffectedMaterial>, Vec3)> {
    let model_for = |grass_only: bool| {
        chunk_sets.iter().find_map(|c| {
            let g = layer_grass(c);
            c.layer_effect_ids.iter().enumerate().find_map(|(k, id)| {
                if grass_only && g.get(k).copied().flatten().is_none() {
                    return None;
                }
                let e = catalog.catalog.effect(*id)?;
                e.models().into_iter().find(|m| !grass_only || is_blade(m)).map(String::from)
            })
        })
    };
    let path = model_for(true).or_else(|| model_for(false).filter(|m| is_blade(m)))?;
    let subs = load_m2_mesh(&mut assets.chain.lock_recover(), &path).ok()?;
    let sub = subs.iter().find(|s| !s.indices.is_empty() && !s.positions.is_empty())?;
    let pos: Vec<[f32; 3]> = sub.positions.iter().map(|p| wow_to_bevy(*p).to_array()).collect();
    let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
    for p in &pos {
        lo = lo.min(Vec3::from(*p));
        hi = hi.max(Vec3::from(*p));
    }
    let normals: Vec<[f32; 3]> = if sub.normals.len() == pos.len() {
        sub.normals.iter().map(|n| wow_to_bevy(*n).to_array()).collect()
    } else {
        vec![[0.0, 1.0, 0.0]; pos.len()]
    };
    let mut mesh = Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::default());
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, pos);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, sub.uvs.clone());
    mesh.insert_indices(Indices::U32(sub.indices.clone()));
    info!("grass: blade model {path} ({} verts, {} tris, height {:.2} yd)", sub.positions.len(), sub.indices.len() / 3, hi.y - lo.y);
    let props = ScatterAssetProperties {
        wind: Wind::from(WindPreset::Mild),
        options: ScatterMaterialOptions {
            color: ColorOptions {
                top_color: Some(Color::WHITE),
                bottom_color: Some(Color::srgb(0.8, 0.8, 0.8)), // small gradient: the terrain colour leads
                tint_factor: 0.25,
                gradient_start: 0.0,
                gradient_end: 1.0,
                ..default()
            },
            ..default()
        },
        aabb: Aabb::from_min_max(lo, hi),
        wind_affected: true,
        ..default()
    };
    let half = ((hi - lo) * 0.5).max_element().max(0.5);
    Some((meshes.add(mesh), mats.add(InstancedWindAffectedMaterial::new(&props, noise)), Vec3::splat(half)))
}

fn sync_grass_wind(wind: Res<GlobalWind>, state: Res<GrassState>, mut mats: ResMut<Assets<InstancedWindAffectedMaterial>>) {
    let Some((_, h, _)) = &state.blade else { return };
    let Some(m) = mats.get(h) else { return };
    if m.current != wind.current || m.previous != wind.previous {
        if let Some(mut m) = mats.get_mut(h) {
            m.current = wind.current;
            m.previous = wind.previous;
        }
    }
}

/// Scatter one chunk into 4x4 sub-cell entities; returns the entities and the instance count.
fn build_chunk(
    commands: &mut Commands,
    chunk: &ChunkMesh,
    seed: u64,
    blade: &(Handle<Mesh>, Handle<InstancedWindAffectedMaterial>, Vec3),
    (radius, density, scale, gain): (f32, f32, f32, f32),
) -> (Vec<Entity>, usize) {
    let layers = layer_grass(chunk);
    if chunk.positions.len() < 145 || layers.iter().all(Option::is_none) {
        return (Vec::new(), 0);
    }
    let (nx, ny) = (chunk.positions[0][0], chunk.positions[0][1]);
    let n = ((density * CHUNK_SIZE * CHUNK_SIZE).sqrt().ceil() as usize).max(1);
    let step = CHUNK_SIZE / n as f32;
    let mut rng = seed;
    let mut cells: Vec<(Vec<InstanceData>, Vec3, Vec3, Vec3)> = (0..SUB * SUB)
        .map(|_| (Vec::new(), Vec3::ZERO, Vec3::splat(f32::MAX), Vec3::splat(f32::MIN)))
        .collect();
    let h = |x: f32, y: f32| chunk.height_at([x, y, 0.0]);
    for i in 0..n {
        for j in 0..n {
            // Jittered grid in the chunk: i runs south (x down), j runs east (y down).
            let (fi, fj) = ((i as f32 + rng_next(&mut rng)) * step, (j as f32 + rng_next(&mut rng)) * step);
            let (keep, yaw, sc, seed32) = (rng_next(&mut rng), rng_next(&mut rng) * std::f32::consts::TAU, rng_next(&mut rng), (rng_next(&mut rng) * 65535.0) as u32);
            let (x, y) = (nx - fi, ny - fj);
            let Some(z) = h(x, y) else { continue };
            let dx = h(x - 0.5, y).map_or(0.0, |a| (a - h(x + 0.5, y).unwrap_or(a)).abs());
            let dy = h(x, y - 0.5).map_or(0.0, |a| (a - h(x, y + 0.5).unwrap_or(a)).abs());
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
            if mask < 0.2 || keep > mask {
                continue;
            }
            let pos = wow_to_bevy([x, y, z]);
            let cell = &mut cells[((i * SUB / n) * SUB) + (j * SUB / n)];
            let s = scale * (0.8 + 0.5 * sc) * (0.6 + 0.4 * mask);
            cell.0.push(InstanceData { position: pos, scale: s, rotation: yaw, index: cell.0.len() as u32, seed: seed32 | (seed32 << 16), ..default() });
            cell.1 += rgb;
            cell.2 = cell.2.min(pos);
            cell.3 = cell.3.max(pos);
        }
    }
    let (mut ents, mut total) = (Vec::new(), 0);
    let vis = Vec4::new(0.0, 0.0, radius * 0.8, radius);
    for (inst, rgb, lo, hi) in cells {
        if inst.is_empty() {
            continue;
        }
        total += inst.len();
        let c = rgb / inst.len() as f32 * gain;
        let grow = blade.2 * scale * 1.4;
        ents.push(
            commands
                .spawn((
                    InstancedMeshMaterial(blade.1.clone()),
                    Mesh3d(blade.0.clone()),
                    InstanceMaterialData { instances: Arc::new(inst), color: LinearRgba::new(c.x, c.y, c.z, 1.0), visibility_range: vis },
                    NoAutomaticBatching,
                    Transform::default(),
                    Aabb::from_min_max(lo - grow, hi + grow),
                    NoAutoAabb,
                    WindAffected,
                ))
                .id(),
        );
    }
    (ents, total)
}

fn stream_grass(
    mut commands: Commands,
    mut state: ResMut<GrassState>,
    cam: Query<&GlobalTransform, With<WorldCamera>>,
    streamer: Option<Res<TerrainStreamer>>,
    tiles: Res<Assets<AdtTile>>,
    catalog: Option<Res<GroundClutter>>,
    assets: Option<ResMut<WorldAssets>>,
    wind_tex: Option<Res<WindTexture>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut mats: ResMut<Assets<InstancedWindAffectedMaterial>>,
    mut changes: MessageReader<crate::world_map::MapChange>,
) {
    let (Some(streamer), Some(catalog), Some(mut assets), Some(wind_tex)) = (streamer, catalog, assets, wind_tex) else { return };
    let Some(cam) = cam.iter().next() else { return };
    if !changes.is_empty() {
        changes.clear();
        for (_, b) in state.chunks.drain() {
            b.ents.into_iter().for_each(|e| commands.entity(e).try_despawn());
        }
    }
    let cfg = (env_f32("WOW_GRASS_RADIUS", 45.0).max(5.0), env_f32("WOW_GRASS_DENSITY", 2.0).max(0.1), env_f32("WOW_GRASS_SCALE", 1.0), env_f32("WOW_GRASS_GAIN", 1.0));
    let (build_d, drop_d) = (cfg.0 + BUILD_MARGIN, cfg.0 + BUILD_MARGIN + DROP_HYSTERESIS);
    let c = Vec2::new(cam.translation().x, cam.translation().z);
    // Horizontal distance from the camera to a chunk's footprint (Bevy x = -wow y, z = -wow x).
    let dist = |nw: [f32; 3], size: f32| {
        let (lo, hi) = (Vec2::new(-nw[1], -nw[0]), Vec2::new(-nw[1] + size, -nw[0] + size));
        (lo - c).max(c - hi).max(Vec2::ZERO).length()
    };
    let live: HashMap<(i32, i32), AssetId<AdtTile>> = streamer.loaded_tiles().map(|(k, h)| (k, h.id())).collect();
    // Tear down: tile gone or replaced, or beyond the hysteresis radius.
    let mut stale = Vec::new();
    for (key, b) in &state.chunks {
        let far = live.get(&(key.0, key.1)).and_then(|id| tiles.get(*id)).and_then(|t| t.chunks.get(key.2 as usize)).is_none_or(|ch| ch.positions.first().is_none_or(|p| dist(*p, CHUNK_SIZE) > drop_d));
        if far || live.get(&(key.0, key.1)) != Some(&b.asset) {
            stale.push(*key);
        }
    }
    for k in stale {
        if let Some(b) = state.chunks.remove(&k) {
            b.ents.into_iter().for_each(|e| commands.entity(e).try_despawn());
        }
    }
    // Candidates, nearest first.
    let mut want: Vec<(f32, (i32, i32, u16), AssetId<AdtTile>)> = Vec::new();
    for (&(tx, ty), &id) in &live {
        let Some(tile) = tiles.get(id) else { continue };
        if tile.chunks.len() == 256 && dist(tile.chunks[0].positions.first().copied().unwrap_or_default(), CHUNK_SIZE * 16.0) > build_d {
            continue;
        }
        for (i, ch) in tile.chunks.iter().enumerate() {
            let Some(p) = ch.positions.first() else { continue };
            let d = dist(*p, CHUNK_SIZE);
            if d <= build_d && !state.chunks.contains_key(&(tx, ty, i as u16)) {
                want.push((d, (tx, ty, i as u16), id));
            }
        }
    }
    if want.is_empty() {
        return;
    }
    if state.blade.is_none() {
        state.frame += 1;
        if state.frame < state.searched_at {
            return;
        }
        let sets: Vec<&ChunkMesh> = want.iter().filter_map(|w| tiles.get(w.2)).flat_map(|t| t.chunks.iter()).collect();
        state.blade = make_blade(&sets, &catalog, &mut assets, &mut meshes, &mut mats, wind_tex.0.clone());
        if state.blade.is_none() {
            if state.searched_at == 0 {
                warn!("grass: no grass blade model found in the ground-effect catalog; drawing nothing (retrying)");
            }
            state.searched_at = state.frame + 120;
            return;
        }
    }
    want.sort_by(|a, b| a.0.total_cmp(&b.0));
    let blade = state.blade.clone().unwrap();
    for (_, key, id) in want.into_iter().take(BUILDS_PER_FRAME) {
        let Some(ch) = tiles.get(id).and_then(|t| t.chunks.get(key.2 as usize)) else { continue };
        let seed = ((key.0 as u64) << 40) ^ ((key.1 as u64) << 24) ^ ((ch.index_x as u64) << 12) ^ ch.index_y as u64 ^ 0x6772_6173_73;
        let (ents, n) = build_chunk(&mut commands, ch, seed, &blade, cfg);
        if n > 0 {
            debug!("grass: chunk {key:?} {n} blades in {} cells", ents.len());
        }
        state.chunks.insert(key, Built { asset: id, ents });
    }
}
