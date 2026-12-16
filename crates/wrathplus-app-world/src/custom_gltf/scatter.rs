//! Generated world scatter (the lab's `tools/world_scatter.py`): trees, grass, rocks and cliff bands for a
//! continent-sized map, streamed by distance instead of spawned all at once like the layout's props.
//!
//! Files: `<layout dir>/scatter/<map>/<tx>_<ty>.json`, one per ADT tile, read lazily as the camera nears them:
//! `{"v": 1, "models": [{"m": "<model>", "r": <stream range yd>, "k": "<kind>"}], "p": [[model, x, y, z, yaw, scale]]}`
//! (WoW coordinates). Tile `tx` holds WoW y in `(OFF - (tx+1) TILE, OFF - tx TILE]`, `ty` likewise WoW x.
//! Each tile's props are grouped by 66 yd cell and model range; a group is spawned while the camera is within its
//! range of the cell (nearest edge) and dropped past 1.15 x that, so grass lives tens of yards out and cliff bands
//! hundreds: the density and LOD budget lives in the files. At most [`SPAWN_BUDGET`] props spawn per frame.
//!
//! Grass is not stored as props. The JSON's optional `"grass"` block (`{"r", "step", "sets": [[{"m","lo","hi","w"}]]}`)
//! plus the sibling `<tx>_<ty>.grs` name the cells of a `step` yd grid that carry a clump. The .grs is zlib of `n: u32`
//! then six columns of `n` records sorted by cell: `a: u16`, `b: u16`, `set: u8`, `z: i16` (1/16 yd, delta from the
//! previous record), `gx: i8`, `gy: i8` (uphill gradient, 1/20). Where in its cell a clump stands, and its tufts, come
//! from a splitmix seed of tile and cell (`tools/world_scatter.py` repeats the hash to test the spot), so the same
//! file always grows the same grass. The tile JSON itself is zlib too (`<tx>_<ty>.json.z`).
//! A map with no scatter folder costs one failed `read_dir`.

use std::collections::HashMap;
use std::path::PathBuf;

use bevy::prelude::*;

use wrathplus_world::view::WorldCamera;

use super::{spawn_prop, trunks, GrassSettings, GroundCover, LoadedLayout, PlacedProp, Prop, PROPS_ENV};

const TILE: f32 = 533.333_3;
const OFF: f32 = 32.0 * TILE;
const CELL: f32 = TILE / 8.0;
const GRASS_CELL: f32 = TILE / 32.0;
/// Props spawned per frame at most: crossing into new ground spreads the scene spawns over a few frames.
const SPAWN_BUDGET: usize = 1500;
/// A cell's tree trunks (cylinder colliders, `trunks.rs`) stand while the camera is within this many yd of the cell
/// (dropped past 1.25 x): a gallop is ~14 yd/s, so about four seconds of warning. Trunks are not in the scene range of
/// the trees (270 yd): colliders for every visible tree would put tens of thousands of bodies in the broadphase.
const TRUNK_RANGE: f32 = 60.0;

#[derive(serde::Deserialize)]
struct TileFile {
    models: Vec<ModelDef>,
    p: Vec<[f32; 6]>,
    #[serde(default)]
    grass: Option<GrassDef>,
}

#[derive(serde::Deserialize)]
struct GrassDef {
    r: f32,
    step: f32,
    /// Width (yd) of the box a clump's tufts scatter in; absent: 3.2.
    #[serde(default = "default_spread")]
    spread: f32,
    sets: Vec<Vec<GrassModel>>,
}

fn default_spread() -> f32 {
    3.2
}

#[derive(serde::Deserialize)]
struct GrassModel {
    m: String,
    lo: f32,
    hi: f32,
    w: f32,
}

#[derive(serde::Deserialize)]
struct ModelDef {
    m: String,
    r: f32,
    k: String,
}

struct Group {
    /// Cell box in WoW x, y: min corner (the box is `size` square).
    lo: Vec2,
    size: f32,
    range: f32,
    grass: bool,
    cover: bool,
    rows: Vec<(u16, [f32; 5])>,
    live: Vec<Entity>,
    /// Tree trunks of the cell: WoW x, y, z and world radius. Spawned as colliders only while the camera is near.
    trees: Vec<[f32; 4]>,
    trunks: Vec<Entity>,
}

struct Tile {
    models: Vec<ModelDef>,
    groups: Vec<Group>,
}

#[derive(Default)]
pub(super) struct ScatterState {
    map: Option<u32>,
    dir: Option<PathBuf>,
    /// None: no file for the tile (open sea, or not generated).
    tiles: HashMap<(i32, i32), Option<Tile>>,
    reach: f32,
    /// Settings sliders the live cover was spawned with.
    seen: (f32, f32),
    /// The layout reload this state was built for (`LayoutReload`).
    generation: u32,
}

fn tile_of(x: f32, y: f32) -> (i32, i32) {
    (((OFF - y) / TILE).floor() as i32, ((OFF - x) / TILE).floor() as i32)
}

fn mix(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Next uniform value in [0, 1) of a splitmix stream.
fn next(s: &mut u64) -> f32 {
    *s = mix(*s);
    (*s >> 40) as f32 / (1u64 << 24) as f32
}

/// Seed of one grass cell: tile and cell index (`world_scatter.py` `_cell_seed` mirrors it).
fn cell_seed(tile: (i32, i32), a: u16, b: u16) -> u64 {
    mix(((tile.0 as u64) << 48) ^ ((tile.1 as u64) << 32) ^ ((a as u64) << 8) ^ b as u64)
}

/// Grass records (see the module doc) to `[model, x, y, z, yaw, scale]` rows, appending the grass models to `models`.
static RINGS: std::sync::OnceLock<[(usize, f32); 2]> = std::sync::OnceLock::new();

/// `slopes` gets one (gx, gy) ground slope per pushed row, so a ring twin offset from its centre can follow the ground.
fn expand_grass(tile: (i32, i32), g: &GrassDef, grs: &[u8], models: &mut Vec<ModelDef>, rows: &mut Vec<[f32; 6]>, slopes: &mut Vec<(f32, f32)>) {
    let first: Vec<usize> = g
        .sets
        .iter()
        .map(|set| {
            let at = models.len();
            models.extend(set.iter().map(|m| ModelDef { m: m.m.clone(), r: g.r, k: "grass".into() }));
            at
        })
        .collect();
    let n = grs.get(..4).map_or(0, |h| u32::from_le_bytes([h[0], h[1], h[2], h[3]]) as usize);
    if n == 0 || grs.len() != 4 + 9 * n {
        return;
    }
    let col = &grs[4..];
    let (x1, y1) = (OFF - tile.1 as f32 * TILE, OFF - tile.0 as f32 * TILE);
    let mut z16 = 0i32;
    for i in 0..n {
        let (a, b) = (u16::from_le_bytes([col[2 * i], col[2 * i + 1]]), u16::from_le_bytes([col[2 * n + 2 * i], col[2 * n + 2 * i + 1]]));
        let set = col[4 * n + i] as usize;
        z16 += i16::from_le_bytes([col[5 * n + 2 * i], col[5 * n + 2 * i + 1]]) as i32;
        let (gx, gy) = (col[7 * n + i] as i8 as f32 / 20.0, col[8 * n + i] as i8 as f32 / 20.0);
        let Some(items) = g.sets.get(set) else { continue };
        let mut s = cell_seed(tile, a, b);
        let (cx, cy) = (x1 - (a as f32 + next(&mut s)) * g.step, y1 - (b as f32 + next(&mut s)) * g.step);
        let z0 = z16 as f32 / 16.0;
        let total: f32 = items.iter().map(|m| m.w).sum();
        for k in 0..2 + (next(&mut s) * 3.0) as usize {
            let (dx, dy) = if k == 0 { (0.0, 0.0) } else { ((next(&mut s) - 0.5) * g.spread, (next(&mut s) - 0.5) * g.spread) };
            let mut t = next(&mut s) * total;
            let mi = items.iter().position(|m| { t -= m.w; t <= 0.0 }).unwrap_or(items.len() - 1);
            let m = &items[mi];
            let sc = (m.lo + next(&mut s) * (m.hi - m.lo)) * if k == 0 { 1.0 } else { 0.85 };
            let yaw = next(&mut s) * std::f32::consts::TAU;
            // the ground under a member: the centre's height along its slope
            rows.push([(first[set] + mi) as f32, cx + dx, cy + dy, z0 + gx * dx + gy * dy - 0.05, yaw, sc]);
            slopes.push((gx, gy));
        }
    }
}

fn load(dir: &PathBuf, (tx, ty): (i32, i32)) -> Option<Tile> {
    let z = std::fs::read(dir.join(format!("{tx}_{ty}.json.z"))).ok()?;
    let mut bytes = Vec::new();
    if let Err(e) = std::io::Read::read_to_end(&mut flate2::read::ZlibDecoder::new(&z[..]), &mut bytes) {
        error!("scatter: {tx}_{ty}.json.z rejected: {e}");
        return None;
    }
    let mut f: TileFile = match serde_json::from_slice(&bytes) {
        Ok(f) => f,
        Err(e) => {
            error!("scatter: {tx}_{ty}.json rejected: {e}");
            return None;
        }
    };
    let mut slopes: Vec<(f32, f32)> = Vec::new();
    let mut slope_base = usize::MAX;
    if let Some(g) = &f.grass {
        let mut grs = Vec::new();
        if let Ok(z) = std::fs::read(dir.join(format!("{tx}_{ty}.grs"))) {
            if std::io::Read::read_to_end(&mut flate2::read::ZlibDecoder::new(&z[..]), &mut grs).is_err() {
                error!("scatter: {tx}_{ty}.grs rejected");
                grs.clear();
            }
        }
        slope_base = f.p.len();
        expand_grass((tx, ty), g, &grs, &mut f.models, &mut f.p, &mut slopes);
    }
    // Grass is the entity hog (tens of thousands of tufts in view), so it streams on a finer cell grid and fades by
    // distance: every tuft stands to a hashed share of its range (full cover close, thinning outward), and jittered
    // twins of each stand only close up, so the foreground reads dense for fewer entities than one flat band.
    let flat = std::env::var_os("WOW_GRASS_FLAT").is_some(); // A/B: the old one-band grass on the coarse cell grid
    let mut by: HashMap<(i32, i32, u32, bool), Group> = HashMap::new();
    let mut put = |row: &[f32; 6], md: &ModelDef, range: f32| {
        let grass = md.k == "grass";
        let cell = if grass && !flat { GRASS_CELL } else { CELL };
        let (cx, cy) = (((OFF - row[1]) / cell).floor(), ((OFF - row[2]) / cell).floor());
        let g = by.entry((cx as i32, cy as i32, range as u32, grass)).or_insert_with(|| Group {
            lo: Vec2::new(OFF - (cx + 1.0) * cell, OFF - (cy + 1.0) * cell),
            size: cell,
            range,
            grass,
            cover: is_cover(&md.k),
            rows: Vec::new(),
            live: Vec::new(),
            trees: Vec::new(),
            trunks: Vec::new(),
        });
        if md.k == "tree" {
            g.trees.push([row[1], row[2], row[3], trunks::scatter_radius(&md.m, row[5])]);
        }
        g.rows.push((row[0] as u16, [row[1], row[2], row[3], row[4], row[5]]));
    };
    for (ri, row) in f.p.iter().enumerate() {
        let Some(md) = f.models.get(row[0] as usize) else { continue };
        // the ground slope under an expanded grass row (0 for a placed one): twins stand on it, not on the centre's plane
        let (gx, gy) = ri.checked_sub(slope_base).and_then(|i| slopes.get(i)).copied().unwrap_or((0.0, 0.0));
        if md.k != "grass" || flat {
            put(row, md, md.r);
            continue;
        }
        let h = (mix(row[1].to_bits() as u64 ^ (row[2].to_bits() as u64) << 32) >> 40) as f32 / (1u64 << 24) as f32;
        // a quarter each stand to 2x, 1.4x, 1x and 0.65x of the file's range: sparse far cover, full near
        put(row, md, md.r * if h < 0.25 { 2.0 } else if h < 0.5 { 1.4 } else if h < 0.75 { 1.0 } else { 0.65 });
        // near rings: jittered twins stand only close up (2 out to half the range, 3 out to 0.3), same range tiers as
        // the base so the cell count is unchanged: 6 tufts per stand inside 10 yd, 3 to 17 yd, 1 (hash-thinned) beyond
        let mut s = mix(row[1].to_bits() as u64 ^ (row[2].to_bits() as u64) << 32 ^ 0x9e37);
        let rings = *RINGS.get_or_init(|| {
            // twins out to 0.5x and 0.3x of the range; WOW_COVER_RINGS="a,b" overrides (A/B), "1,1" is the old layout
            let v: Vec<usize> = std::env::var("WOW_COVER_RINGS").ok().map_or(vec![2, 3], |t| t.split(',').filter_map(|x| x.parse().ok()).collect());
            [(v.first().copied().unwrap_or(2), 0.5_f32), (v.get(1).copied().unwrap_or(3), 0.3)]
        });
        for (n, f) in rings {
            for _ in 0..n {
                let (dx, dy) = ((next(&mut s) - 0.5) * 2.6, (next(&mut s) - 0.5) * 2.6);
                let twin = [row[0], row[1] + dx, row[2] + dy, row[3] + gx * dx + gy * dy, next(&mut s) * std::f32::consts::TAU, row[5] * (0.75 + 0.25 * next(&mut s))];
                put(&twin, md, md.r * f);
            }
        }
    }
    Some(Tile { models: f.models, groups: by.into_values().collect() })
}

/// Ground cover kinds: small, countless, never collided with; these merge per cell instead of one entity each.
fn is_cover(kind: &str) -> bool {
    matches!(kind, "grass" | "flower" | "reed")
}

/// The instances (relative to the entity) a merged cover scene draws: its meshes are swapped for all of them baked into one.
#[derive(Component)]
pub(super) struct MergedCover(pub(super) Vec<Transform>);

/// Bake every instance of a cover scene's meshes into one mesh per mesh node: thousands of tuft entities (each a scene
/// hierarchy, visibility check, draw and shadow draw) become a handful per cell. Per-tuft entities stay with
/// `WOW_COVER_ENTITIES=1`.
pub(super) fn merge_cover(
    ready: On<bevy::world_serialization::WorldInstanceReady>,
    cover: Query<&MergedCover>,
    fade: Query<&super::tree_lod::CoverFade>,
    children: Query<&Children>,
    mesh_q: Query<&Mesh3d>,
    tf_q: Query<&Transform>,
    parent_q: Query<&ChildOf>,
    mut meshes: ResMut<Assets<Mesh>>,
    std_mats: Res<Assets<StandardMaterial>>,
    cover_mats: Option<ResMut<Assets<super::cover_fx::CoverMaterial>>>,
    mat_q: Query<&MeshMaterial3d<StandardMaterial>>,
    mut swapped: Local<HashMap<AssetId<StandardMaterial>, Handle<super::cover_fx::CoverMaterial>>>,
    mut commands: Commands,
) {
    use bevy::mesh::PrimitiveTopology;
    let Ok(MergedCover(inst)) = cover.get(ready.entity) else { return };
    // tree_lod's layout cells (CoverFade) never cast; the scatter cells cast with the stock material, as with WOW_COVER_FX=0
    let no_cast = !super::cover_fx::shadow() && (fade.get(ready.entity).is_ok() || !super::cover_fx::shadow());
    // WOW_COVER_SHADOW=1 (trial): every cell casts and keeps the sway material
    let fx = super::cover_fx::enabled() && (no_cast || super::cover_fx::shadow());
    let mut cover_mats = cover_mats;
    for e in children.iter_descendants(ready.entity) {
        let Ok(Mesh3d(h)) = mesh_q.get(e) else { continue };
        let Some(src) = meshes.get(h) else { continue };
        if src.primitive_topology() != PrimitiveTopology::TriangleList {
            continue;
        }
        // the node's place in the scene (the chain up to the root entity) is baked into the vertices too
        let mut up = Transform::IDENTITY;
        let mut cur = parent_q.get(e).ok().map(|c| c.parent());
        while let Some(p) = cur.filter(|p| *p != ready.entity) {
            up = tf_q.get(p).copied().unwrap_or_default() * up;
            cur = parent_q.get(p).ok().map(|c| c.parent());
        }
        let local = up * tf_q.get(e).copied().unwrap_or_default();
        let Some((out, lo, hi)) = merge_mesh(src, inst, local, fx) else { continue };
        // the merged mesh lives in the render world only, so its bounds are set here (calculate_bounds can't read it)
        let up_inv = Transform::from_matrix(up.to_matrix().inverse());
        commands.entity(e).insert((
            Mesh3d(meshes.add(out)),
            up_inv,
            bevy::camera::primitives::Aabb::from_min_max(lo, hi),
        ));
        // the bend/sway material: a copy of the model's own (already lit-adjusted) material plus the cover vertex stage
        if fx {
            if let (Ok(MeshMaterial3d(h)), Some(cover_mats)) = (mat_q.get(e), cover_mats.as_mut()) {
                let id = h.id();
                let nh = match swapped.get(&id) {
                    Some(nh) => Some(nh.clone()),
                    None => std_mats.get(h).map(|m| {
                        let nh = cover_mats.add(super::cover_fx::CoverMaterial { base: m.clone(), extension: Default::default() });
                        swapped.insert(id, nh.clone());
                        nh
                    }),
                };
                if let Some(nh) = nh {
                    commands.entity(e).remove::<MeshMaterial3d<StandardMaterial>>().insert(MeshMaterial3d(nh));
                }
            }
        }
        if no_cast {
            commands.entity(e).insert(bevy::light::NotShadowCaster);
        }
    }
}

/// `src` once per instance (each placed by `instance * local`) as one triangle-list mesh, with its bounds; None for an
/// attribute type it can't repeat.
fn merge_mesh(src: &Mesh, inst: &[Transform], local: Transform, fx: bool) -> Option<(Mesh, Vec3, Vec3)> {
    use bevy::asset::RenderAssetUsages;
    use bevy::mesh::{Indices, PrimitiveTopology, VertexAttributeValues as V};
    let nv = src.count_vertices();
    let idx: Vec<u32> = match src.indices() {
        Some(Indices::U32(i)) => i.clone(),
        Some(Indices::U16(i)) => i.iter().map(|&x| x as u32).collect(),
        None => (0..nv as u32).collect(),
    };
    let mut out = Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::RENDER_WORLD);
    let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
    let mut ok = true;
    for (attr, vals) in src.attributes() {
        let id = attr.id;
        if fx && id == Mesh::ATTRIBUTE_UV_1.id {
            continue;
        }
        let merged = match vals {
            V::Float32x3(v) if id == Mesh::ATTRIBUTE_POSITION.id => {
                let mut o = Vec::with_capacity(v.len() * inst.len());
                for t in inst {
                    let m = (*t * local).to_matrix();
                    for p in v {
                        let q = m.transform_point3(Vec3::from(*p));
                        (lo, hi) = (lo.min(q), hi.max(q));
                        o.push(q.to_array());
                    }
                }
                V::Float32x3(o)
            }
            V::Float32x3(v) if id == Mesh::ATTRIBUTE_NORMAL.id => {
                let mut o = Vec::with_capacity(v.len() * inst.len());
                for t in inst {
                    let n = (*t * local).to_matrix().inverse().transpose();
                    o.extend(v.iter().map(|p| n.transform_vector3(Vec3::from(*p)).normalize_or_zero().to_array()));
                }
                V::Float32x3(o)
            }
            V::Float32x4(v) if id == Mesh::ATTRIBUTE_TANGENT.id => {
                let mut o = Vec::with_capacity(v.len() * inst.len());
                for t in inst {
                    let m = (*t * local).to_matrix();
                    o.extend(v.iter().map(|p| {
                        let d = m.transform_vector3(Vec3::new(p[0], p[1], p[2])).normalize_or_zero();
                        [d.x, d.y, d.z, p[3]]
                    }));
                }
                V::Float32x4(o)
            }
            V::Float32x2(v) => V::Float32x2(v.repeat(inst.len())),
            V::Float32x3(v) => V::Float32x3(v.repeat(inst.len())),
            V::Float32x4(v) => V::Float32x4(v.repeat(inst.len())),
            _ => {
                ok = false;
                break;
            }
        };
        out.insert_attribute(attr.clone(), merged);
    }
    if !ok || inst.is_empty() {
        return None;
    }
    if fx {
        // UV_1: each tuft's root (x, z) packed, and the vertex's height above the root (cover_fx.wesl)
        if let Some(V::Float32x3(pos)) = src.attribute(Mesh::ATTRIBUTE_POSITION) {
            let mut o = Vec::with_capacity(pos.len() * inst.len());
            for t in inst {
                let m = (*t * local).to_matrix();
                for p in pos {
                    let q = m.transform_point3(Vec3::from(*p));
                    o.push(super::cover_fx::pack(t.translation.x, t.translation.z, q.y - t.translation.y));
                }
            }
            out.insert_attribute(Mesh::ATTRIBUTE_UV_1, V::Float32x2(o));
        }
    }
    let mut all = Vec::with_capacity(idx.len() * inst.len());
    for k in 0..inst.len() as u32 {
        all.extend(idx.iter().map(|i| i + k * nv as u32));
    }
    out.insert_indices(Indices::U32(all));
    Some((out, lo, hi))
}

fn box_dist(p: Vec2, lo: Vec2, size: f32) -> f32 {
    let d = (lo - p).max(p - (lo + Vec2::splat(size))).max(Vec2::ZERO);
    d.length()
}

/// Load tiles near the camera, spawn groups coming into range, drop groups and tiles going out of it.
pub(super) fn stream_scatter(
    mut commands: Commands,
    mut st: Local<ScatterState>,
    layout: Option<Res<LoadedLayout>>,
    map: Option<Res<wrathplus_world::world_map::CurrentMap>>,
    camera: Query<&GlobalTransform, With<WorldCamera>>,
    assets: Res<AssetServer>,
    grass: Option<Res<GrassSettings>>,
    reload: Res<super::LayoutReload>,
) {
    let (Some(layout), Some(map), Ok(cam)) = (layout, map, camera.single()) else {
        return;
    };
    if st.map != Some(map.0) || st.generation != reload.generation {
        st.generation = reload.generation;
        // place_props despawns every PlacedProp on a map change; ours included.
        st.tiles.clear();
        st.map = Some(map.0);
        st.dir = std::env::var_os(PROPS_ENV)
            .map(PathBuf::from)
            .and_then(|p| p.parent().map(|d| d.join("scatter").join(map.0.to_string())))
            .filter(|d| d.is_dir() && std::env::var_os("WOW_NO_SCATTER").is_none()); // WOW_NO_SCATTER=1: the fps baseline
        st.reach = 0.0;
        if let Some(d) = &st.dir {
            info!("scatter: streaming map {} from {d:?}", map.0);
        }
    }
    let Some(dir) = st.dir.clone() else { return };
    let w = wrathplus_assets::coords::bevy_to_wow(cam.translation());
    let eye = Vec2::new(w[0], w[1]);
    let (tx, ty) = tile_of(eye.x, eye.y);
    let ring = ((st.reach.max(600.0) + CELL) / TILE).ceil() as i32;
    // one new tile per frame: a tile file is a few hundred KB of JSON
    'load: for d in 0..=ring {
        for a in -d..=d {
            for b in -d..=d {
                if a.abs().max(b.abs()) != d || st.tiles.contains_key(&(tx + a, ty + b)) {
                    continue;
                }
                let t = load(&dir, (tx + a, ty + b));
                if let Some(t) = &t {
                    st.reach = t.models.iter().fold(st.reach, |r, m| r.max(m.r * 1.15));
                }
                st.tiles.insert((tx + a, ty + b), t);
                break 'load;
            }
        }
    }
    let mut budget = SPAWN_BUDGET;
    let merge_on = std::env::var_os("WOW_COVER_ENTITIES").is_none(); // A/B: one entity per tuft, as before
    let (density, reach_mul) = grass.map_or((1.0, 1.0), |g| (g.density, g.range));
    // a Settings slider moved: drop the live cover, it respawns (budgeted) with the new density and reach
    let moved = st.seen != (density, reach_mul);
    st.seen = (density, reach_mul);
    let far: Vec<(i32, i32)> = st
        .tiles
        .keys()
        .filter(|(a, b)| (a - tx).abs().max((b - ty).abs()) > ring + 1)
        .copied()
        .collect();
    for k in far {
        if let Some(Some(t)) = st.tiles.remove(&k) {
            for g in t.groups {
                for e in g.live.into_iter().chain(g.trunks) {
                    commands.entity(e).try_despawn();
                }
            }
        }
    }
    for t in st.tiles.values_mut().flatten() {
        for g in &mut t.groups {
            let d = box_dist(eye, g.lo, g.size);
            let range = if g.cover { g.range * reach_mul } else { g.range };
            if moved && g.cover && !g.live.is_empty() {
                for e in g.live.drain(..) {
                    commands.entity(e).try_despawn();
                }
            }
            if g.live.is_empty() && d < range && budget >= g.rows.len().min(SPAWN_BUDGET) {
                budget = budget.saturating_sub(g.rows.len());
                if merge_on && g.rows.first().is_some_and(|(mi, _)| is_cover(&t.models[*mi as usize].k)) {
                    // ground cover: one scene per (cell, model) whose meshes become every row's instances merged
                    let mut by_model: HashMap<u16, Vec<[f32; 5]>> = HashMap::new();
                    for (mi, r) in &g.rows {
                        by_model.entry(*mi).or_default().push(*r);
                    }
                    let centre = g.lo + Vec2::splat(g.size * 0.5);
                    for (mi, rows) in by_model {
                        let md = &t.models[mi as usize];
                        let at = [centre.x, centre.y, rows[0][2]];
                        let root = wrathplus_assets::coords::wow_to_bevy(at);
                        let tfs = rows
                            .iter()
                            .filter(|r| {
                                // the Settings density slider, per tuft (GroundCover's hash), applied when the cell spawns
                                let h = (r[0] * 12.9898 + r[1] * 78.233).sin() * 43758.547;
                                !md.m.contains("grass") || h - h.floor() < density
                            })
                            .map(|r| {
                                Transform::from_translation(wrathplus_assets::coords::wow_to_bevy([r[0], r[1], r[2]]) - root)
                                    .with_rotation(Quat::from_rotation_y(r[3]))
                                    .with_scale(Vec3::splat(r[4]))
                            })
                            .collect::<Vec<_>>();
                        if tfs.is_empty() {
                            continue;
                        }
                        let p = Prop {
                            model: md.m.clone(),
                            flame: None,
                            tilt: None,
                            pos: at,
                            yaw: 0.0,
                            scale: 1.0,
                            radius: 0.0,
                            kind: format!("scatter_{}", md.k),
                            room: None,
                            map: Some(map.0),
                            glow: Some(0.0),
                            home: None,
                            terrain_rock: false,
                        };
                        let e = spawn_prop(&mut commands, &assets, &layout.0, &p);
                        commands.entity(e).remove::<GroundCover>().insert(MergedCover(tfs)).observe(merge_cover);
                        g.live.push(e);
                    }
                    continue;
                }
                for (mi, r) in &g.rows {
                    let md = &t.models[*mi as usize];
                    let p = Prop {
                        model: md.m.clone(),
                        flame: None,
                        tilt: None,
                        pos: [r[0], r[1], r[2]],
                        yaw: r[3],
                        scale: r[4],
                        radius: 0.0,
                        // own kinds: gen_zone's "rock" would give every scatter boulder a trimesh collider
                        kind: format!("scatter_{}", md.k),
                        room: None,
                        map: Some(map.0),
                        glow: Some(0.0),
                        home: None,
                        terrain_rock: false,
                    };
                    g.live.push(spawn_prop(&mut commands, &assets, &layout.0, &p));
                }
            } else if !g.live.is_empty() && d > range * 1.15 {
                for e in g.live.drain(..) {
                    commands.entity(e).try_despawn();
                }
            }
            // trunk colliders: only for the cells round the camera, one static cylinder per tree
            if g.trunks.is_empty() && !g.trees.is_empty() && d < TRUNK_RANGE {
                for &[x, y, z, r] in &g.trees {
                    let at = wrathplus_assets::coords::wow_to_bevy([x, y, z]);
                    g.trunks.push(commands.spawn((PlacedProp, trunks::bundle(at, r, 1.0))).id());
                    g.trunks.push(commands.spawn((PlacedProp, trunks::camera_bundle(at, r, 1.0))).id());
                }
            } else if !g.trunks.is_empty() && d > TRUNK_RANGE * 1.25 {
                for e in g.trunks.drain(..) {
                    commands.entity(e).try_despawn();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merged_cover_repeats_the_mesh_per_instance() {
        use bevy::asset::RenderAssetUsages;
        use bevy::mesh::{Indices, PrimitiveTopology};
        let mut tri = Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::default());
        tri.insert_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]);
        tri.insert_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0, 0.0, 1.0]; 3]);
        tri.insert_attribute(Mesh::ATTRIBUTE_UV_0, vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]);
        tri.insert_indices(Indices::U16(vec![0, 1, 2]));
        let inst = [Transform::IDENTITY, Transform::from_xyz(10.0, 0.0, 0.0).with_scale(Vec3::splat(2.0))];
        let (m, lo, hi) = merge_mesh(&tri, &inst, Transform::IDENTITY, false).unwrap();
        assert_eq!(m.count_vertices(), 6);
        let Some(Indices::U32(i)) = m.indices() else { panic!("u32 indices") };
        assert_eq!(i, &vec![0, 1, 2, 3, 4, 5]);
        assert_eq!((lo, hi), (Vec3::ZERO, Vec3::new(12.0, 2.0, 0.0)));
        assert!(merge_mesh(&tri, &[], Transform::IDENTITY, false).is_none());
    }

    #[test]
    fn tiles_and_cells_follow_the_generator() {
        // world_scatter.py: tile tx holds wow y in (OFF - (tx+1) TILE, OFF - tx TILE]
        assert_eq!(tile_of(OFF - 10.0, OFF - 10.0), (0, 0));
        assert_eq!(tile_of(0.0 + 1.0, 0.0 - 1.0), (32, 31));
        assert_eq!(box_dist(Vec2::new(5.0, 5.0), Vec2::ZERO, CELL), 0.0);
        assert!((box_dist(Vec2::new(CELL + 3.0, 1.0), Vec2::ZERO, CELL) - 3.0).abs() < 1e-3);
    }

    #[test]
    fn grass_expands_the_same_every_time() {
        let g = GrassDef { r: 55.0, step: 3.4, spread: 3.2, sets: vec![vec![GrassModel { m: "a.glb".into(), lo: 1.0, hi: 2.0, w: 1.0 }]] };
        // one record: cell (2, 3), set 0, z = 10 yd, no slope
        let mut rec = 1u32.to_le_bytes().to_vec();
        rec.extend_from_slice(&2u16.to_le_bytes());
        rec.extend_from_slice(&3u16.to_le_bytes());
        rec.push(0);
        rec.extend_from_slice(&160i16.to_le_bytes());
        rec.extend_from_slice(&[0, 0]);
        let run = || {
            let (mut m, mut rows) = (Vec::new(), Vec::new());
            expand_grass((4, 5), &g, &rec, &mut m, &mut rows, &mut Vec::new());
            (m.len(), rows)
        };
        let (n, a) = run();
        assert_eq!(n, 1);
        assert!((2..=4).contains(&a.len()), "{}", a.len());
        assert_eq!(a, run().1);
        let mut s = cell_seed((4, 5), 2, 3);
        let (x0, y0) = (OFF - 5.0 * TILE - (2.0 + next(&mut s)) * 3.4, OFF - 4.0 * TILE - (3.0 + next(&mut s)) * 3.4);
        assert!((a[0][1] - x0).abs() < 1e-2 && (a[0][2] - y0).abs() < 1e-2 && (a[0][3] - 9.95).abs() < 1e-3);
        assert!(a.iter().all(|r| (r[1] - x0).abs() <= 1.7 && (r[2] - y0).abs() <= 1.7));
        // golden values the generator's Python mirror must reproduce
        assert_eq!(cell_seed((4, 5), 2, 3), 0x60fc_ceef_da1e_2354);
    }
}
