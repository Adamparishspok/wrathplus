//! ADT terrain tile loader: the decoded MCNK chunks with a [`ChunkShading`] each, the tile's three
//! `texture_2d_array`s (ground layers, per-chunk alpha, per-chunk MCSH shadow) and the raw doodad
//! and WMO placements. It builds no meshes: a tile's chunk meshes built here would all land in one
//! frame, so the app builds them a few per frame. Every vertex carries its chunk's array indices,
//! `COLOR` the first 4 layers and `UV1` the alpha (`.x`) and shadow (`.y`, `-1` none), so a whole tile
//! shares one material. A chunk with more than 4 layers (up to 8, ours) also carries layers 4 to 7 in
//! `TANGENT` (index + 1, 0 = none; the terrain shader has no tangent use) and its second alpha map in
//! the slice after its first: a mesh without such a chunk has no `TANGENT`, so it draws the 4-layer
//! shader variant unchanged (lab docs/terrain-paint-layers.md).

use std::collections::HashMap;
use std::path::Path;

use bevy::asset::io::Reader;
use bevy::asset::{Asset, AssetLoader, LoadContext, RenderAssetUsages};
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use bevy::reflect::TypePath;
use wrathplus_formats::wrath_liquid_surface::WrathLiquidSurface;
use wrathplus_formats::{
    adt_to_tile_mesh_with_options, blp_bytes_to_native_chain, ChunkMesh, Doodad, Mh2oChunk,
    TerrainDecodeOptions, TileMesh, WmoInstance, ALPHA_MAP_SIZE, MAX_GROUND_LAYERS, SHADOW_MAP_SIZE,
};

use crate::coords::wow_to_bevy;
use crate::terrain::{
    alpha_array_image, layer_array_image, pack_layers, shadow_array_image, RawLayer, layer_tex_size,
};

/// A loaded ADT tile; the app builds its meshes with [`chunk_to_mesh`].
#[derive(Asset, TypePath)]
pub struct AdtTile {
    /// The array indices of each entry of `chunks`; a hole-emptied chunk carries the default.
    pub shading: Vec<ChunkShading>,
    /// `texture_2d_array` of the tile's ground textures, authored mips verbatim.
    pub layer_array: Handle<Image>,
    /// `texture_2d_array` of per-chunk alpha (blend-weight) maps.
    pub alpha_array: Handle<Image>,
    /// `texture_2d_array` of per-chunk MCSH baked shadow maps.
    pub shadow_array: Handle<Image>,
    /// Ground PBR maps, 2 slices per layer of `layer_array` (see `ground_pbr`); a 1x1 stand-in
    /// when `pbr_on` is false.
    pub pbr_array: Handle<Image>,
    /// At least one layer of this tile has PBR maps (never under `WOW_NO_PBR_GROUND=1`).
    pub pbr_on: bool,
    /// Layer-array index of the lab's cliff rock (`Tileset\\Lab\\LabCliff.blp`), appended to every tile that has PBR maps
    /// so the terrain shader can lay triplanar rock on steep faces; 0 when absent (the shader then keeps its old steep path).
    pub cliff_layer: u32,
    /// M2 doodad placements (raw WoW coords).
    pub doodads: Vec<Doodad>,
    /// WMO building placements (raw WoW coords).
    pub wmos: Vec<WmoInstance>,
    /// The decoded MCNK chunks, kept resident: the app derives the collider, the MCLQ liquids and
    /// the ground clutter from them.
    pub chunks: Vec<ChunkMesh>,
    /// Parsed Wrath MH2O layers. They are retained for renderer integration but are not yet
    /// rendered; unlike legacy MCLQ, their liquid type still needs `LiquidType.dbc` resolution.
    pub mh2o: Option<Mh2oChunk>,
    /// Raw WoW-space MH2O surfaces; separate from the unchanged MCLQ path.
    pub wrath_liquids: Vec<WrathLiquidSurface>,
}

/// One drawn chunk's array indices, uniform over its vertices.
#[derive(Clone, Copy)]
pub struct ChunkShading {
    /// Up to 8 layer-array indices: 0 to 3 in vertex `COLOR` (an unused slot repeats slot 0 and never
    /// shows, as its alpha weight is 0), 4 to 7 in `TANGENT` when `count > 4`.
    pub layers: [u32; MAX_GROUND_LAYERS],
    /// How many of `layers` are the chunk's own.
    pub count: u32,
    /// The alpha-array index (vertex `UV1.x`); 0 when the chunk has no map. With `count > 4` the
    /// slice after it holds layers 4 to 7.
    pub alpha: u32,
    /// The shadow-array index (vertex `UV1.y`); `-1.0` when there is no MCSH map.
    pub shadow: f32,
}

impl Default for ChunkShading {
    fn default() -> Self {
        Self {
            layers: [0; MAX_GROUND_LAYERS],
            count: 0,
            alpha: 0,
            shadow: -1.0,
        }
    }
}

/// One drawn MCNK chunk's mesh in Bevy space and absolute world coords; `None` for a chunk the
/// hole mask emptied. The reference's exterior cull tests one AABB per 33.333 yd chunk
/// (`0x683bf0`). The mesh is `RENDER_WORLD` only, so the caller takes its `Aabb` first
/// (`Mesh::compute_aabb`): the exterior cull fails open without one.
pub fn chunk_to_mesh(chunk: &ChunkMesh, shading: &ChunkShading) -> Option<Mesh> {
    chunks_to_mesh(&[(chunk, shading)])
}

/// [`chunk_to_mesh`] over several chunks of one tile as one mesh, the terrain cell: the indices
/// the shader reads are per vertex and the tile shares one material, so the merge draws the same
/// pixels in one draw. `None` when every chunk is a hole.
pub fn chunks_to_mesh(parts: &[(&ChunkMesh, &ChunkShading)]) -> Option<Mesh> {
    let live: Vec<&(&ChunkMesh, &ChunkShading)> =
        parts.iter().filter(|(c, _)| c.indices.len() >= 3).collect();
    if live.is_empty() {
        return None;
    }
    let total: usize = live.iter().map(|(c, _)| c.positions.len()).sum();
    let mut positions: Vec<[f32; 3]> = Vec::with_capacity(total);
    let mut normals: Vec<[f32; 3]> = Vec::with_capacity(total);
    let mut uvs: Vec<[f32; 2]> = Vec::with_capacity(total);
    let mut uv1: Vec<[f32; 2]> = Vec::with_capacity(total);
    let mut colors: Vec<[f32; 4]> = Vec::with_capacity(total);
    // Layers 4 to 7 (index + 1, 0 = none), only when some chunk of this mesh has them.
    let any_hi = live.iter().any(|(_, s)| s.count > 4);
    let mut hi: Vec<[f32; 4]> = Vec::with_capacity(if any_hi { total } else { 0 });
    let mut indices: Vec<u32> = Vec::with_capacity(live.iter().map(|(c, _)| c.indices.len()).sum());
    for (chunk, shading) in live {
        let base = u32::try_from(positions.len()).expect("a cell's vertex count fits u32");
        let chunk_positions: Vec<[f32; 3]> = chunk
            .positions
            .iter()
            .map(|p| wow_to_bevy(*p).to_array())
            .collect();
        if chunk.normals.len() == chunk.positions.len() {
            normals.extend(chunk.normals.iter().map(|n| wow_to_bevy(*n).to_array()));
        } else {
            normals.extend(computed_normals(&chunk_positions, &chunk.indices));
        }
        let li = shading.layers;
        let col = [li[0] as f32, li[1] as f32, li[2] as f32, li[3] as f32];
        let n = chunk_positions.len();
        if any_hi {
            let id = |k: usize| if (k as u32) < shading.count { li[k] as f32 + 1.0 } else { 0.0 };
            hi.extend(std::iter::repeat_n([id(4), id(5), id(6), id(7)], n));
        }
        uv1.extend(std::iter::repeat_n(
            [shading.alpha as f32, shading.shadow],
            n,
        ));
        if chunk.tint.len() == n {
            // A tinted vertex carries its tint in the same floats: layer index + 1024 * (tint byte + 1).
            // The terrain shader splits them again; 0 in the upper part means "no tint".
            colors.extend(chunk.tint.iter().map(|t| {
                [
                    col[0] + 1024.0 * (t[0] as f32 + 1.0),
                    col[1] + 1024.0 * (t[1] as f32 + 1.0),
                    col[2] + 1024.0 * (t[2] as f32 + 1.0),
                    col[3],
                ]
            }));
        } else {
            colors.extend(std::iter::repeat_n(col, n));
        }
        uvs.extend_from_slice(&chunk.uvs);
        indices.extend(chunk.indices.iter().map(|i| i + base));
        positions.extend(chunk_positions);
    }
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_1, uv1);
    mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, colors);
    if any_hi {
        mesh.insert_attribute(Mesh::ATTRIBUTE_TANGENT, hi);
    }
    mesh.insert_indices(Indices::U32(indices));
    Some(mesh)
}

/// Wrath ADT loader. Its MCAL dialect comes only from the matching WDT's `MPHD` flags.
#[derive(Default, TypePath)]
pub struct WrathAdtLoader;

impl AssetLoader for WrathAdtLoader {
    type Asset = AdtTile;
    type Settings = ();
    type Error = std::io::Error;

    async fn load(
        &self,
        reader: &mut dyn Reader,
        _settings: &(),
        ctx: &mut LoadContext<'_>,
    ) -> Result<AdtTile, Self::Error> {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).await?;
        let wdt_name = matching_wdt_filename(ctx.path().path())?;
        let wdt_path = ctx
            .path()
            .parent()
            .expect("validated ADT path has a parent")
            .resolve(
                &bevy::asset::AssetPath::try_parse(&wdt_name)
                    .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error))?,
            );
        let wdt = ctx
            .read_asset_bytes(wdt_path)
            .await
            .map_err(|error| std::io::Error::other(format!("reading matching WDT: {error}")))?;
        let flags = crate::wdt::mphd_flags(&wdt)?;
        let options = TerrainDecodeOptions {
            big_alpha: flags & (0x4 | 0x80) != 0,
            fix_alpha: true,
            honor_do_not_fix_alpha: true,
        };
        let tile = adt_to_tile_mesh_with_options(&bytes, options)
            .map_err(|error| std::io::Error::other(format!("{error:#}")))?;
        finish_tile(tile, ctx).await
    }

    fn extensions(&self) -> &[&str] {
        &["adt"]
    }
}

/// Derive `{map}.wdt` only from `world/maps/{map}/{map}_x_y.adt` paths.
fn matching_wdt_filename(path: &Path) -> std::io::Result<String> {
    let invalid = || {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "Wrath ADT path must be world/maps/{{map}}/{{map}}_x_y.adt: {}",
                path.display()
            ),
        )
    };
    let file = path
        .file_name()
        .and_then(|part| part.to_str())
        .ok_or_else(invalid)?;
    let parent = path.parent().ok_or_else(invalid)?;
    let map = parent
        .file_name()
        .and_then(|part| part.to_str())
        .ok_or_else(invalid)?;
    let maps = parent
        .parent()
        .and_then(Path::file_name)
        .and_then(|part| part.to_str())
        .ok_or_else(invalid)?;
    let world = parent
        .parent()
        .and_then(Path::parent)
        .and_then(Path::file_name)
        .and_then(|part| part.to_str())
        .ok_or_else(invalid)?;
    if !world.eq_ignore_ascii_case("world") || !maps.eq_ignore_ascii_case("maps") {
        return Err(invalid());
    }
    let stem = file
        .strip_suffix(".adt")
        .or_else(|| file.strip_suffix(".ADT"))
        .ok_or_else(invalid)?;
    let (prefix_and_x, y) = stem.rsplit_once('_').ok_or_else(invalid)?;
    let (prefix, x) = prefix_and_x.rsplit_once('_').ok_or_else(invalid)?;
    if !prefix.eq_ignore_ascii_case(map)
        || x.is_empty()
        || y.is_empty()
        || !x.bytes().all(|byte| byte.is_ascii_digit())
        || !y.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(invalid());
    }
    Ok(format!("{map}.wdt"))
}

/// The normalised BLP path of the lab's cliff rock.
const CLIFF_KEY: &str = "tileset\\lab\\labcliff.blp";

async fn finish_tile(tile: TileMesh, ctx: &mut LoadContext<'_>) -> Result<AdtTile, std::io::Error> {
    // Layer array: a solid-green fallback at index 0, then each unique layer texture, packed
    // once the whole tile is read.
    let mut layers: Vec<RawLayer> = Vec::new();
    let mut layer_index: HashMap<String, u32> = HashMap::new();
    // Ground PBR maps per layer, same order as `layers` (None: draws colour-only).
    let mut layer_pbr: Vec<Option<std::sync::Arc<crate::ground_pbr::PbrMaterial>>> = Vec::new();

    let mut alpha_buf: Vec<u8> = Vec::new();
    let mut alpha_count = 0u32;
    let mut shadow_buf: Vec<u8> = Vec::new();
    let mut shadow_count = 0u32;

    let mut shading: Vec<ChunkShading> = Vec::with_capacity(tile.chunks.len());

    for chunk in tile.chunks.iter() {
        // A hole-emptied chunk takes no alpha or shadow slot either.
        if chunk.indices.len() < 3 {
            shading.push(ChunkShading::default());
            continue;
        }
        let mut li = [0u32; MAX_GROUND_LAYERS];
        let count = chunk.layer_textures.len().min(MAX_GROUND_LAYERS);
        for (slot, name) in chunk.layer_textures.iter().take(MAX_GROUND_LAYERS).enumerate() {
            let key = normalize_path(name);
            li[slot] = if let Some(&i) = layer_index.get(&key) {
                i
            } else if let Some(layer) = read_layer(ctx, &key).await {
                // +1: index 0 is the fallback layer, which is not in `layers`.
                let index = layers.len() as u32 + 1;
                layers.push(layer);
                layer_pbr.push(crate::ground_pbr::material_for(&key));
                layer_index.insert(key, index);
                index
            } else {
                0
            };
        }
        for slot in count..MAX_GROUND_LAYERS {
            li[slot] = li[0];
        }

        // A chunk past 4 layers takes two consecutive slices: layers 1-3, then 4-7.
        let hi_map = chunk.alpha_map_hi.as_ref().filter(|_| count > 4);
        let ai = match &chunk.alpha_map {
            Some(rgba) => {
                alpha_buf.extend_from_slice(rgba);
                alpha_count += 1;
                let first = alpha_count - 1;
                if let Some(hi) = hi_map {
                    alpha_buf.extend_from_slice(hi);
                    alpha_count += 1;
                }
                first
            }
            None => 0,
        };
        // Without its second map a chunk draws its first 4 layers only.
        let count = if hi_map.is_some() && chunk.alpha_map.is_some() { count } else { count.min(4) };
        let si: f32 = match &chunk.shadow {
            Some(map) => {
                shadow_buf.extend_from_slice(map);
                shadow_count += 1;
                (shadow_count - 1) as f32
            }
            None => -1.0,
        };
        shading.push(ChunkShading {
            layers: li,
            count: count as u32,
            alpha: ai,
            shadow: si,
        });
    }

    // A `texture_2d_array` needs ≥1 layer even when a tile carries no alpha / shadow maps.
    if alpha_count == 0 {
        alpha_buf = vec![0u8; (ALPHA_MAP_SIZE * ALPHA_MAP_SIZE * 4) as usize];
        alpha_count = 1;
    }
    if shadow_count == 0 {
        shadow_buf = vec![0u8; (SHADOW_MAP_SIZE * SHADOW_MAP_SIZE) as usize];
        shadow_count = 1;
    }

    // The cliff rock rides every tile (once, at the end), whether or not a chunk paints it: steep faces of any chunk take it.
    let mut cliff_layer = 0u32;
    if !layers.is_empty() && crate::ground_pbr::material_for(CLIFF_KEY).is_some() {
        if let Some(&i) = layer_index.get(CLIFF_KEY) {
            cliff_layer = i;
        } else if let Some(layer) = read_layer(ctx, CLIFF_KEY).await {
            layers.push(layer);
            layer_pbr.push(crate::ground_pbr::material_for(CLIFF_KEY));
            cliff_layer = layers.len() as u32;
        }
    }
    let layer_count = layers.len() as u32 + 1;
    let packed = pack_layers([107, 133, 82, 0], layers);
    // Per tile, so a log shows which tiles fell back to the decoded format.
    debug!(
        "adt {}: layer array {layer_count} x {:?}, {} KiB",
        ctx.path(),
        packed.format,
        packed.data.len() >> 10
    );
    let layer_array = layer_array_image(layer_tex_size(), layer_count, packed);
    let alpha_array = alpha_array_image(ALPHA_MAP_SIZE, alpha_count, alpha_buf);
    let shadow_array = shadow_array_image(SHADOW_MAP_SIZE, shadow_count, shadow_buf);
    let pbr_img = crate::ground_pbr::tile_array(&layer_pbr);
    let pbr_on = pbr_img.is_some();
    debug!("adt {}: ground pbr {} ({} of {} layers)", ctx.path(), pbr_on, layer_pbr.iter().flatten().count(), layer_pbr.len());
    let pbr_array = pbr_img.unwrap_or_else(crate::ground_pbr::dummy_image);

    Ok(AdtTile {
        shading,
        layer_array: ctx.add_labeled_asset("layer_array".to_string(), layer_array),
        alpha_array: ctx.add_labeled_asset("alpha_array".to_string(), alpha_array),
        shadow_array: ctx.add_labeled_asset("shadow_array".to_string(), shadow_array),
        pbr_array: ctx.add_labeled_asset("pbr_array".to_string(), pbr_array),
        pbr_on,
        cliff_layer,
        doodads: tile.doodads,
        wmos: tile.wmos,
        chunks: tile.chunks,
        mh2o: tile.mh2o,
        wrath_liquids: tile.wrath_liquids,
    })
}

/// Read a layer texture with its blocks intact, preferring the `_s` specular variant (sheen mask in
/// alpha); the base BLP alone is flagged `matte`.
async fn read_layer(ctx: &mut LoadContext<'_>, key: &str) -> Option<RawLayer> {
    if let Some(spec) = key.strip_suffix(".blp").map(|stem| format!("{stem}_s.blp")) {
        if let Ok(bytes) = ctx.read_asset_bytes(mpq_url(&spec)).await {
            if let Ok(chain) = blp_bytes_to_native_chain(&bytes) {
                return Some(RawLayer {
                    chain,
                    matte: false,
                });
            }
        }
    }
    let bytes = ctx.read_asset_bytes(mpq_url(key)).await.ok()?;
    let chain = blp_bytes_to_native_chain(&bytes).ok()?;
    Some(RawLayer { chain, matte: true })
}

/// Ground textures packed as one layer array with its matching PBR array: what a tile's ground material
/// binds. For a host that repaints the ground while it runs (the lab's world editor) and so needs textures
/// a tile did not load with. `index[i]` is the array layer of `names[i]`, 0 (the fallback) if it failed
/// to read.
pub struct GroundLayerSet {
    pub layer_array: Image,
    pub pbr_array: Image,
    pub pbr_on: bool,
    pub index: Vec<u32>,
}

/// Reads and packs `names` (internal paths such as `Tileset\\Lab\\LabRock.blp`) the way a tile load does.
pub async fn ground_layer_set(server: AssetServer, names: Vec<String>) -> GroundLayerSet {
    let mut layers: Vec<RawLayer> = Vec::new();
    let mut layer_pbr = Vec::new();
    let mut index = Vec::with_capacity(names.len());
    for name in &names {
        let key = normalize_path(name);
        match read_layer_from_source(&server, &key).await {
            Some(layer) => {
                layers.push(layer);
                layer_pbr.push(crate::ground_pbr::material_for(&key));
                index.push(layers.len() as u32);
            }
            None => index.push(0),
        }
    }
    let layer_count = layers.len() as u32 + 1;
    let layer_array = layer_array_image(layer_tex_size(), layer_count, pack_layers([107, 133, 82, 0], layers));
    let pbr_img = crate::ground_pbr::tile_array(&layer_pbr);
    let pbr_on = pbr_img.is_some();
    GroundLayerSet {
        layer_array,
        pbr_array: pbr_img.unwrap_or_else(crate::ground_pbr::dummy_image),
        pbr_on,
        index,
    }
}

/// An alpha array like a tile's (64 x 64 RGBA per slice: R, G, B are layers 1, 2 and 3; a chunk past 4
/// layers has a second slice right after, R, G, B, A = layers 4 to 7), kept in the main
/// world as well so a host can rewrite its bytes.
pub fn paint_alpha_image(slice_count: u32, rgba: Vec<u8>) -> Image {
    let mut image = alpha_array_image(ALPHA_MAP_SIZE, slice_count, rgba);
    image.asset_usage = RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD;
    image
}

/// [`read_layer`] outside a loader: straight from the `mpq` asset source.
async fn read_layer_from_source(server: &AssetServer, key: &str) -> Option<RawLayer> {
    async fn bytes(server: &AssetServer, key: &str) -> Option<Vec<u8>> {
        let source = server.get_source("mpq").ok()?;
        let path = key.replace('\\', "/");
        let mut reader = source.reader().read(Path::new(&path)).await.ok()?;
        let mut out = Vec::new();
        reader.read_to_end(&mut out).await.ok()?;
        Some(out)
    }
    if let Some(spec) = key.strip_suffix(".blp").map(|stem| format!("{stem}_s.blp")) {
        if let Some(b) = bytes(server, &spec).await {
            if let Ok(chain) = blp_bytes_to_native_chain(&b) {
                return Some(RawLayer { chain, matte: false });
            }
        }
    }
    let b = bytes(server, key).await?;
    let chain = blp_bytes_to_native_chain(&b).ok()?;
    Some(RawLayer { chain, matte: true })
}

/// An internal path as an `mpq://` URL.
fn mpq_url(key: &str) -> String {
    format!("mpq://{}", key.replace('\\', "/"))
}

/// Normalize an internal asset path so case and slash variants share one layer-array index.
fn normalize_path(path: &str) -> String {
    path.replace('/', "\\").to_ascii_lowercase()
}

/// Normals for the rare chunk without authored MCNR.
fn computed_normals(positions: &[[f32; 3]], indices: &[u32]) -> Vec<[f32; 3]> {
    let mut acc = vec![Vec3::ZERO; positions.len()];
    for tri in indices.as_chunks::<3>().0 {
        let [a, b, c] = [tri[0] as usize, tri[1] as usize, tri[2] as usize];
        let (va, vb, vc) = (
            Vec3::from(positions[a]),
            Vec3::from(positions[b]),
            Vec3::from(positions[c]),
        );
        let n = (vb - va).cross(vc - va);
        acc[a] += n;
        acc[b] += n;
        acc[c] += n;
    }
    acc.into_iter()
        .map(|n| n.normalize_or_zero().to_array())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derives_matching_wdt_from_tile_filename() {
        assert_eq!(
            matching_wdt_filename(Path::new("World/Maps/Northrend/Northrend_31_22.adt")).unwrap(),
            "Northrend.wdt"
        );
        assert_eq!(
            matching_wdt_filename(Path::new("world/maps/azeroth/AZEROTH_0_63.ADT")).unwrap(),
            "azeroth.wdt"
        );
        for invalid in [
            "World/Maps/Northrend/Other_31_22.adt",
            "World/Northrend/Northrend_31_22.adt",
            "World/Maps/Northrend/Northrend_x_22.adt",
            "Northrend_31_22.adt",
        ] {
            assert!(
                matching_wdt_filename(Path::new(invalid)).is_err(),
                "{invalid}"
            );
        }
    }
    fn flat_chunk() -> ChunkMesh {
        let mut positions = Vec::new();
        for r in 0..17 {
            let n = if r % 2 == 0 { 9 } else { 8 };
            for c in 0..n {
                positions.push([r as f32, c as f32, 0.0]);
            }
        }
        ChunkMesh {
            uvs: vec![[0.0, 0.0]; positions.len()],
            normals: Vec::new(),
            indices: vec![0, 1, 9],
            positions,
            tint: Vec::new(),
            holes: 0,
            base_texture: None,
            layer_textures: Vec::new(),
            layer_effect_ids: Vec::new(),
            alpha_map: None,
            alpha_map_hi: None,
            shadow: None,
            pred_tex: [0; 64],
            no_effect_doodad: [false; 64],
            index_x: 0,
            index_y: 0,
            area_id: 0,
            impassable: false,
            liquids: Vec::new(),
        }
    }

    /// A 4-layer cell has no TANGENT (the shader's old variant); a cell with an 8-layer chunk carries layers
    /// 4 to 7 as index + 1 there, and 0 on its 4-layer chunks.
    #[test]
    fn layers_past_four_ride_the_tangent_slot() {
        let c = flat_chunk();
        let four = ChunkShading { layers: [3, 4, 5, 6, 3, 3, 3, 3], count: 4, alpha: 0, shadow: -1.0 };
        let mesh = chunks_to_mesh(&[(&c, &four)]).unwrap();
        assert!(mesh.attribute(Mesh::ATTRIBUTE_TANGENT).is_none());
        let eight = ChunkShading { layers: [1, 2, 3, 4, 5, 6, 7, 8], count: 6, alpha: 2, shadow: -1.0 };
        let mesh = chunks_to_mesh(&[(&c, &four), (&c, &eight)]).unwrap();
        let Some(bevy::mesh::VertexAttributeValues::Float32x4(t)) = mesh.attribute(Mesh::ATTRIBUTE_TANGENT) else {
            panic!("no tangent")
        };
        assert_eq!(t[0], [0.0; 4]);
        assert_eq!(t[145], [6.0, 7.0, 0.0, 0.0]);
    }
}
