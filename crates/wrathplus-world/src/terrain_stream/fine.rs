//! Finer render mesh from baked heights (docs/world-format.md section 5, step 1).
//!
//! `assets/world/<map>/baked/<tx>_<ty>/height.png` (513 x 513, 16-bit, 1.042 yd apart, written by
//! `tools/world_gen.py bake`) replaces the ADT's 145-vertex chunk fans in the *drawn* terrain only. Collision,
//! height queries, water, clutter and the server keep reading the ADT's `ChunkMesh`. A tile without the file,
//! a chunk whose ADT disagrees with the file, or `WOW_NO_FINE_TERRAIN=1` draws exactly the ADT mesh as before.
//! A chunk with a near-vertical face (slope over `WOW_FINE_MAX_SLOPE`, default 4.0 = 76 degrees, 0 = no limit) also keeps
//! its ADT mesh: a vertical face running diagonally across the grid aliases into a comb of fins at 2 yd. Fine chunks
//! next to such a chunk straighten their shared edge to the ADT's line, so no cracks open.
//! `WOW_FINE_STEP=1|2|4` picks the sample step (default 2, 2.08 yd; 1 is the full 1.04 yd grid, 4 the ADT's grid).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use bevy::prelude::*;
use wrathplus_assets::{chunks_to_mesh, ChunkShading};
use wrathplus_formats::ChunkMesh;

const SAMPLES: usize = 513;
const TILE: f32 = 533.333_3;
const STEP: f32 = TILE / 512.0;
const ORIGIN: f32 = 32.0 * TILE;
/// z = v / 32 - 256 yd (one global scale, tools/world_gen.py H_OFF / H_SCALE).
const SCALE: f32 = 32.0;
const BIAS: f32 = 256.0;
/// A baked outer vertex further than this from the ADT's own means the file is stale or mis-oriented.
const AGREE: f32 = 0.1;

type Heights = Arc<Vec<u16>>;

fn disabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("WOW_NO_FINE_TERRAIN").is_some())
}

fn sample_step() -> usize {
    static S: OnceLock<usize> = OnceLock::new();
    *S.get_or_init(|| match std::env::var("WOW_FINE_STEP").ok().and_then(|v| v.parse().ok()) {
        Some(1) => 1,
        Some(4) => 4,
        _ => 2,
    })
}

/// Slope (rise over run) above which a chunk keeps the ADT mesh; `WOW_FINE_MAX_SLOPE=0` turns the rule off.
fn max_slope() -> f32 {
    static S: OnceLock<f32> = OnceLock::new();
    *S.get_or_init(|| std::env::var("WOW_FINE_MAX_SLOPE").ok().and_then(|v| v.parse().ok()).unwrap_or(4.0))
}

/// True when the 32 x 32 sample chunk at (row0, col0) has a face steeper than [`max_slope`], seen at the drawn step.
fn steep_chunk(h: &[u16], row0: usize, col0: usize) -> bool {
    let lim = max_slope();
    if lim <= 0.0 {
        return false;
    }
    let z = |r: usize, c: usize| h[r * SAMPLES + c] as f32 / SCALE;
    let s = sample_step().min(2); // judge at 2 samples even when drawing 1, so the flag does not depend on the step
    let dz = lim * s as f32 * STEP;
    let mut r = 0;
    while r <= 32 {
        let mut c = 0;
        while c <= 32 {
            if c + s <= 32 && (z(row0 + r, col0 + c) - z(row0 + r, col0 + c + s)).abs() > dz {
                return true;
            }
            if r + s <= 32 && (z(row0 + r, col0 + c) - z(row0 + r + s, col0 + c)).abs() > dz {
                return true;
            }
            c += s;
        }
        r += s;
    }
    false
}

/// `<assets>/world`, from `WOW_BAKED_ROOT` or beside the layout file (`WRATHPLUS_CUSTOM_PROPS`, assets/zone/layout.json).
fn world_root() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("WOW_BAKED_ROOT") {
        return Some(PathBuf::from(p));
    }
    let props = PathBuf::from(std::env::var_os("WRATHPLUS_CUSTOM_PROPS")?);
    Some(props.parent()?.parent()?.join("world"))
}

/// The `baked` directory of the map whose ADT directory is `map_dir` (`world.json` names it), once per map.
fn baked_dir(map_dir: &str) -> Option<PathBuf> {
    static DIRS: OnceLock<Mutex<HashMap<String, Option<PathBuf>>>> = OnceLock::new();
    let mut dirs = DIRS.get_or_init(Default::default).lock().ok()?;
    dirs.entry(map_dir.to_string())
        .or_insert_with(|| {
            let root = world_root()?;
            for e in std::fs::read_dir(&root).ok()?.flatten() {
                let Ok(txt) = std::fs::read_to_string(e.path().join("world.json")) else {
                    continue;
                };
                if txt.contains(&format!("\"adt_dir\": \"{map_dir}\"")) && e.path().join("baked").is_dir() {
                    info!("terrain: fine heights from {:?}", e.path().join("baked"));
                    return Some(e.path().join("baked"));
                }
            }
            None
        })
        .clone()
}

static CACHE: OnceLock<Mutex<HashMap<(String, i32, i32), Option<Heights>>>> = OnceLock::new();

/// Forgets every decoded tile, so the next mesh reads the baked files again (a tile was rebuilt on disk).
pub(super) fn forget_heights() {
    if let Some(Ok(mut cache)) = CACHE.get().map(Mutex::lock) {
        cache.clear();
    }
}

/// A tile's decoded heights, or `None` (cached) when it has no baked file or the file is unreadable.
fn tile_heights(map_dir: &str, key: (i32, i32)) -> Option<Heights> {
    let dir = baked_dir(map_dir)?;
    let mut cache = CACHE.get_or_init(Default::default).lock().ok()?;
    if cache.len() > 96 {
        cache.clear(); // ~0.5 MB a tile; a ring of 36 stays well under
    }
    cache
        .entry((map_dir.to_string(), key.0, key.1))
        .or_insert_with(|| {
            let path = dir.join(format!("{}_{}", key.0, key.1)).join("height.png");
            let img = image::open(&path).ok()?.into_luma16();
            if img.width() as usize != SAMPLES || img.height() as usize != SAMPLES {
                warn!("terrain: {path:?} is {}x{}, want {SAMPLES}x{SAMPLES}", img.width(), img.height());
                return None;
            }
            Some(Arc::new(img.into_raw()))
        })
        .clone()
}

/// One cell's mesh (4 x 4 chunks): drawn from the baked heights when the tile has them, else exactly
/// [`chunks_to_mesh`] of the ADT chunks.
pub(super) fn cell_mesh(
    map_dir: Option<&str>,
    key: (i32, i32),
    parts: &[(&ChunkMesh, &ChunkShading)],
) -> Option<Mesh> {
    let heights = if disabled() { None } else { map_dir.and_then(|d| tile_heights(d, key)) };
    let Some(h) = heights else {
        return chunks_to_mesh(parts);
    };
    let step = sample_step();
    let fine: Vec<Option<ChunkMesh>> = parts.iter().map(|(c, _)| fine_chunk(c, key, &h, step, map_dir)).collect();
    let mixed: Vec<(&ChunkMesh, &ChunkShading)> = parts
        .iter()
        .zip(&fine)
        .map(|((c, s), f)| (f.as_ref().unwrap_or(c), *s))
        .collect();
    chunks_to_mesh(&mixed)
}

/// Is the chunk next to (row0, col0) in direction (dr, dc) a steep one (so it draws the ADT mesh)? Crosses into the
/// neighbouring tile's file at the tile edge; a tile without a file counts as not steep (its edge is already straight).
fn neighbour_steep(map_dir: Option<&str>, key: (i32, i32), h: &[u16], row0: i64, col0: i64, dr: i64, dc: i64) -> bool {
    let (r, c) = (row0 + dr * 32, col0 + dc * 32);
    let (mut k, mut rr, mut cc) = (key, r, c);
    if r < 0 || r >= 512 || c < 0 || c >= 512 {
        k = (key.0 + c.div_euclid(512) as i32, key.1 + r.div_euclid(512) as i32);
        rr = r.rem_euclid(512);
        cc = c.rem_euclid(512);
        let Some(nh) = map_dir.and_then(|d| tile_heights(d, k)) else {
            return false;
        };
        return steep_chunk(&nh, rr as usize, cc as usize);
    }
    steep_chunk(h, rr as usize, cc as usize)
}

fn fine_chunk(chunk: &ChunkMesh, key: (i32, i32), h: &[u16], step: usize, map_dir: Option<&str>) -> Option<ChunkMesh> {
    if chunk.positions.len() != 145 || chunk.uvs.len() != 145 || chunk.indices.len() < 3 {
        return None;
    }
    let (p0, pc, pr) = (chunk.positions[0], chunk.positions[8], chunk.positions[136]);
    // Per fine sample along the chunk's rows and columns (WoW x, y); an ADT row steps -x, a column -y.
    let dr = [(pr[0] - p0[0]) / 32.0, (pr[1] - p0[1]) / 32.0];
    let dc = [(pc[0] - p0[0]) / 32.0, (pc[1] - p0[1]) / 32.0];
    if (dr[0] + STEP).abs() > 0.01 || dr[1].abs() > 0.01 || (dc[1] + STEP).abs() > 0.01 || dc[0].abs() > 0.01 {
        return None;
    }
    let row0 = ((ORIGIN - p0[0]) / STEP).round() as i64 - key.1 as i64 * 512;
    let col0 = ((ORIGIN - p0[1]) / STEP).round() as i64 - key.0 as i64 * 512;
    if row0 < 0 || col0 < 0 || row0 + 32 > 512 || col0 + 32 > 512 {
        return None;
    }
    let (row0, col0) = (row0 as usize, col0 as usize);
    let z = |r: usize, c: usize| h[r * SAMPLES + c] as f32 / SCALE - BIAS;
    // The file must agree with the ADT on every outer vertex, or this chunk keeps the ADT mesh.
    for r in 0..9 {
        for c in 0..9 {
            if (z(row0 + r * 4, col0 + c * 4) - chunk.positions[r * 17 + c][2]).abs() > AGREE {
                return None;
            }
        }
    }
    if steep_chunk(h, row0, col0) {
        return None;
    }
    // Edges shared with a steep (ADT-drawn) chunk follow the ADT's straight line between outer vertices.
    let (r0, c0) = (row0 as i64, col0 as i64);
    let lin_n = neighbour_steep(map_dir, key, h, r0, c0, -1, 0);
    let lin_s = neighbour_steep(map_dir, key, h, r0, c0, 1, 0);
    let lin_w = neighbour_steep(map_dir, key, h, r0, c0, 0, -1);
    let lin_e = neighbour_steep(map_dir, key, h, r0, c0, 0, 1);
    let edge_z = |r: usize, c: usize, i: usize, j: usize| -> f32 {
        let (mut zz, mut set) = (z(r, c), false);
        if (i == 0 && lin_n) || (i == 32 && lin_s) {
            let (j0, t) = (j / 4 * 4, j % 4);
            if t != 0 {
                zz = z(r, col0 + j0) + (z(r, col0 + j0 + 4) - z(r, col0 + j0)) * t as f32 / 4.0;
                set = true;
            }
        }
        if !set && ((j == 0 && lin_w) || (j == 32 && lin_e)) {
            let (i0, t) = (i / 4 * 4, i % 4);
            if t != 0 {
                zz = z(row0 + i0, c) + (z(row0 + i0 + 4, c) - z(row0 + i0, c)) * t as f32 / 4.0;
            }
        }
        zz
    };
    let n = 32 / step + 1;
    let mut positions = Vec::with_capacity(n * n);
    let mut normals = Vec::with_capacity(n * n);
    let mut uvs = Vec::with_capacity(n * n);
    let (u0, ur, uc) = (chunk.uvs[0], chunk.uvs[136], chunk.uvs[8]);
    for a in 0..n {
        for b in 0..n {
            let (i, j) = (a * step, b * step);
            let (r, c) = (row0 + i, col0 + j);
            positions.push([p0[0] + i as f32 * dr[0], p0[1] + j as f32 * dc[1], edge_z(r, c, i, j)]);
            // Slope over +-step samples (clamped at the tile edge): rows run -x, columns -y.
            let (rm, rp) = (r.saturating_sub(step), (r + step).min(SAMPLES - 1));
            let (cm, cp) = (c.saturating_sub(step), (c + step).min(SAMPLES - 1));
            let dhdx = -(z(rp, c) - z(rm, c)) / ((rp - rm) as f32 * STEP);
            let dhdy = -(z(r, cp) - z(r, cm)) / ((cp - cm) as f32 * STEP);
            let inv = 1.0 / (dhdx * dhdx + dhdy * dhdy + 1.0).sqrt();
            normals.push([-dhdx * inv, -dhdy * inv, inv]);
            let (fi, fj) = (i as f32 / 32.0, j as f32 / 32.0);
            uvs.push([u0[0] + fi * (ur[0] - u0[0]) + fj * (uc[0] - u0[0]), u0[1] + fi * (ur[1] - u0[1]) + fj * (uc[1] - u0[1])]);
        }
    }
    let mut indices = Vec::with_capacity((n - 1) * (n - 1) * 6);
    for a in 0..n - 1 {
        for b in 0..n - 1 {
            // The ADT's hole bit drops its 2 x 2 cell block (cells are 4 samples).
            let (cr, cc) = (a * step / 4, b * step / 4);
            if chunk.holes & (1u16 << ((cr >> 1) * 4 + (cc >> 1))) != 0 {
                continue;
            }
            let tl = (a * n + b) as u32;
            let (tr, bl, br) = (tl + 1, tl + n as u32, tl + n as u32 + 1);
            // Same winding as the ADT fans (centre, tl, bl): (tl, bl, br) and (tl, br, tr); the diagonal
            // alternates so a ridge never shows a one-way zig-zag.
            if (a + b) % 2 == 0 {
                indices.extend_from_slice(&[tl, bl, br, tl, br, tr]);
            } else {
                indices.extend_from_slice(&[tl, bl, tr, bl, br, tr]);
            }
        }
    }
    if indices.is_empty() {
        return None;
    }
    let mut out = chunk.clone();
    // The tint of the 9 x 9 outer vertices, bilinear onto the fine grid.
    if chunk.tint.len() == 145 {
        let at = |r: usize, c: usize| chunk.tint[r.min(8) * 17 + c.min(8)];
        let mut tint = Vec::with_capacity(n * n);
        for a in 0..n {
            for b in 0..n {
                let (fi, fj) = ((a * step) as f32 / 4.0, (b * step) as f32 / 4.0);
                let (i0, j0) = ((fi as usize).min(7), (fj as usize).min(7));
                let (ti, tj) = (fi - i0 as f32, fj - j0 as f32);
                let mut px = [0u8; 3];
                for (k, out) in px.iter_mut().enumerate() {
                    let v = |r: usize, c: usize| at(r, c)[k] as f32;
                    let top = v(i0, j0) + (v(i0, j0 + 1) - v(i0, j0)) * tj;
                    let bottom = v(i0 + 1, j0) + (v(i0 + 1, j0 + 1) - v(i0 + 1, j0)) * tj;
                    *out = (top + (bottom - top) * ti).round() as u8;
                }
                tint.push(px);
            }
        }
        out.tint = tint;
    } else {
        out.tint.clear();
    }
    out.positions = positions;
    out.normals = normals;
    out.uvs = uvs;
    out.indices = indices;
    Some(out)
}
