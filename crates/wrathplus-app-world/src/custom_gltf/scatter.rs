//! Generated world scatter (the lab's `tools/world_scatter.py`): trees, grass, rocks and cliff bands for a
//! continent-sized map, streamed by distance instead of spawned all at once like the layout's props.
//!
//! Files: `<layout dir>/scatter/<map>/<tx>_<ty>.json`, one per ADT tile, read lazily as the camera nears them:
//! `{"v": 1, "models": [{"m": "<model>", "r": <stream range yd>, "k": "<kind>"}], "p": [[model, x, y, z, yaw, scale]]}`
//! (WoW coordinates). Tile `tx` holds WoW y in `(OFF - (tx+1) TILE, OFF - tx TILE]`, `ty` likewise WoW x.
//! Each tile's props are grouped by 66 yd cell and model range; a group is spawned while the camera is within its
//! range of the cell (nearest edge) and dropped past 1.15 x that, so grass lives tens of yards out and cliff bands
//! hundreds: the density and LOD budget lives in the files. At most [`SPAWN_BUDGET`] props spawn per frame.
//! A map with no scatter folder costs one failed `read_dir`.

use std::collections::HashMap;
use std::path::PathBuf;

use bevy::prelude::*;

use wrathplus_world::view::WorldCamera;

use super::{spawn_prop, LoadedLayout, Prop, PROPS_ENV};

const TILE: f32 = 533.333_3;
const OFF: f32 = 32.0 * TILE;
const CELL: f32 = TILE / 8.0;
/// Props spawned per frame at most: crossing into new ground spreads the scene spawns over a few frames.
const SPAWN_BUDGET: usize = 1500;

#[derive(serde::Deserialize)]
struct TileFile {
    models: Vec<ModelDef>,
    p: Vec<[f32; 6]>,
}

#[derive(serde::Deserialize)]
struct ModelDef {
    m: String,
    r: f32,
    k: String,
}

struct Group {
    /// Cell box in WoW x, y: min corner (the box is CELL square).
    lo: Vec2,
    range: f32,
    rows: Vec<(u16, [f32; 5])>,
    live: Vec<Entity>,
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
}

fn tile_of(x: f32, y: f32) -> (i32, i32) {
    (((OFF - y) / TILE).floor() as i32, ((OFF - x) / TILE).floor() as i32)
}

fn load(dir: &PathBuf, (tx, ty): (i32, i32)) -> Option<Tile> {
    let bytes = std::fs::read(dir.join(format!("{tx}_{ty}.json"))).ok()?;
    let f: TileFile = match serde_json::from_slice(&bytes) {
        Ok(f) => f,
        Err(e) => {
            error!("scatter: {tx}_{ty}.json rejected: {e}");
            return None;
        }
    };
    let mut by: HashMap<(i32, i32, u32), Group> = HashMap::new();
    for row in &f.p {
        let mi = row[0] as usize;
        let Some(md) = f.models.get(mi) else { continue };
        let (cx, cy) = (((OFF - row[1]) / CELL).floor(), ((OFF - row[2]) / CELL).floor());
        let g = by.entry((cx as i32, cy as i32, md.r as u32)).or_insert_with(|| Group {
            lo: Vec2::new(OFF - (cx + 1.0) * CELL, OFF - (cy + 1.0) * CELL),
            range: md.r,
            rows: Vec::new(),
            live: Vec::new(),
        });
        g.rows.push((mi as u16, [row[1], row[2], row[3], row[4], row[5]]));
    }
    Some(Tile { models: f.models, groups: by.into_values().collect() })
}

fn box_dist(p: Vec2, lo: Vec2) -> f32 {
    let d = (lo - p).max(p - (lo + Vec2::splat(CELL))).max(Vec2::ZERO);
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
) {
    let (Some(layout), Some(map), Ok(cam)) = (layout, map, camera.single()) else {
        return;
    };
    if st.map != Some(map.0) {
        // place_props despawns every PlacedProp on a map change; ours included.
        st.tiles.clear();
        st.map = Some(map.0);
        st.dir = std::env::var_os(PROPS_ENV)
            .map(PathBuf::from)
            .and_then(|p| p.parent().map(|d| d.join("scatter").join(map.0.to_string())))
            .filter(|d| d.is_dir());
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
    let far: Vec<(i32, i32)> = st
        .tiles
        .keys()
        .filter(|(a, b)| (a - tx).abs().max((b - ty).abs()) > ring + 1)
        .copied()
        .collect();
    for k in far {
        if let Some(Some(t)) = st.tiles.remove(&k) {
            for g in t.groups {
                for e in g.live {
                    commands.entity(e).try_despawn();
                }
            }
        }
    }
    for t in st.tiles.values_mut().flatten() {
        for g in &mut t.groups {
            let d = box_dist(eye, g.lo);
            if g.live.is_empty() && d < g.range && budget >= g.rows.len().min(SPAWN_BUDGET) {
                budget = budget.saturating_sub(g.rows.len());
                for (mi, r) in &g.rows {
                    let md = &t.models[*mi as usize];
                    let p = Prop {
                        model: md.m.clone(),
                        flame: None,
                        pos: [r[0], r[1], r[2]],
                        yaw: r[3],
                        scale: r[4],
                        radius: 0.0,
                        // own kinds: gen_zone's "rock" would give every scatter boulder a trimesh collider
                        kind: format!("scatter_{}", md.k),
                        room: None,
                        map: Some(map.0),
                        glow: Some(0.0),
                    };
                    g.live.push(spawn_prop(&mut commands, &assets, &layout.0, &p));
                }
            } else if !g.live.is_empty() && d > g.range * 1.15 {
                for e in g.live.drain(..) {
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
    fn tiles_and_cells_follow_the_generator() {
        // world_scatter.py: tile tx holds wow y in (OFF - (tx+1) TILE, OFF - tx TILE]
        assert_eq!(tile_of(OFF - 10.0, OFF - 10.0), (0, 0));
        assert_eq!(tile_of(0.0 + 1.0, 0.0 - 1.0), (32, 31));
        assert_eq!(box_dist(Vec2::new(5.0, 5.0), Vec2::ZERO), 0.0);
        assert!((box_dist(Vec2::new(CELL + 3.0, 1.0), Vec2::ZERO) - 3.0).abs() < 1e-3);
    }
}
