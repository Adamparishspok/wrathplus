//! Layout trees and ground clutter streamed by distance (the lab's `docs/tree-lod-plan.md`).
//!
//! Before: `place_props` spawned every layout prop of the map at entry (a lake camera held about 55 000 entities: one scene
//! per tree at 4.5 k to 11 k triangles, one per reed and grass tuft), none of it culled or simplified by distance.
//!
//! Now (`WOW_TREE_LOD=0` restores the old behaviour exactly):
//! * Trees (`gen/trees_lod/trees.json` lists the models that have art for this) get up to three levels, each its own entity:
//!   L0 the full model near, L1 a decimated copy (`<model>.lod1.glb`, `tools/tree_impostors.py --lod1`) at mid range, and
//!   past that an impostor: three crossed cards baked from the model (`tools/tree_impostors.py --tiles`, packed into
//!   `gen/trees_lod/atlas.png`), one shared mesh per (model, fade distance) and one shared material, so the impostors of a
//!   species are one instanced draw. Impostors cast no shadow and dither in over the last yards of the model's range
//!   (`tree_card.wesl`); the model levels are swapped by distance with a hysteresis margin. (Bevy's own `VisibilityRange`
//!   crossfade would do the model side too, but it indexes only the first 32 cameras and the UI's model-preview cameras
//!   fill that table, so every ranged entity reads as out of range.) Levels spawn when the camera comes within their
//!   range; at most [`SPAWN_BUDGET`] scenes spawn a frame. Only L0 carries the trunk collider.
//! * Ground clutter (reeds, grass tufts, ferns, wildflowers, leaf litter) is grouped per 64 yd cell and model and merged into
//!   one mesh per cell (the scatter's `merge_cover`), spawned within the model's range at full density near, half then a
//!   quarter of the tufts (scaled up to cover the ground as before) farther out, casting no shadow.
//! The Settings grass sliders act as before (density at spawn, reach as a multiplier on the range).

use std::collections::HashMap;
use std::path::Path;

use bevy::asset::RenderAssetUsages;
use bevy::camera::visibility::ViewVisibility;
use bevy::pbr::{ExtendedMaterial, MaterialExtension};
use bevy::render::render_resource::AsBindGroup;
use bevy::shader::ShaderRef;
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use wrathplus_assets::coords::{bevy_to_wow, wow_to_bevy};
use wrathplus_world::view::WorldCamera;

use super::scatter::{merge_cover, MergedCover};
use super::{spawn_prop, GrassSettings, LoadedLayout, PlacedProp, Prop, PropKey};

/// Scenes spawned per frame at most (entering a forest spreads the spawns over a few frames).
const SPAWN_BUDGET: usize = 64;
/// Impostors exist out to here (yd); the fog and far clip end the view before it.
const IMP_FAR: f32 = 900.0;
const COVER_CELL: f32 = 64.0;
/// Merged cover meshes spawned per frame at most.
const COVER_BUDGET: usize = 12;

/// `WOW_TREE_LOD`: unset or anything else = trees and clutter, `0` = off (the old behaviour), `trees` = trees only,
/// `cover` = ground clutter only (for A/B of one half).
fn mode() -> (bool, bool) {
    static M: std::sync::OnceLock<(bool, bool)> = std::sync::OnceLock::new();
    *M.get_or_init(|| match std::env::var("WOW_TREE_LOD").as_deref() {
        Ok("0") => (false, false),
        Ok("trees") => (true, false),
        Ok("cover") => (false, true),
        _ => (true, true),
    })
}

pub(crate) fn enabled() -> bool {
    let (t, c) = mode();
    t || c
}

#[derive(serde::Deserialize)]
struct TreesFile {
    tile: u32,
    views: u32,
    rows: u32,
    models: HashMap<String, TreeModel>,
}

#[derive(serde::Deserialize)]
struct TreeModel {
    row: u32,
    side: f32,
    centre: [f32; 3],
    tris: u32,
    height: f32,
    lod1: Option<String>,
}

fn table() -> Option<&'static TreesFile> {
    static T: std::sync::OnceLock<Option<TreesFile>> = std::sync::OnceLock::new();
    T.get_or_init(|| {
        if !mode().0 {
            return None;
        }
        let root = super::custom_root()?;
        let t = std::fs::read(root.join("gen/trees_lod/trees.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<TreesFile>(&b).map_err(|e| error!("tree_lod: trees.json: {e}")).ok());
        if let Some(t) = &t {
            info!("tree_lod: {} tree models with impostors", t.models.len());
        }
        t
    })
    .as_ref()
}

fn is_tree(p: &Prop) -> bool {
    let kind_ok = p.kind == "tree" || (matches!(p.kind.as_str(), "rimcliff" | "dress" | "basedress") && p.model.contains("pine_"));
    kind_ok && table().is_some_and(|t| t.models.contains_key(&p.model))
}

/// (range yd, fade yd) of a ground clutter prop's model, None for anything else.
fn cover_range(p: &Prop) -> Option<(f32, f32)> {
    if !matches!(p.kind.as_str(), "dress" | "basedress" | "cover") || p.radius > 0.0 {
        return None;
    }
    let stem = Path::new(&p.model).file_stem()?.to_str()?;
    Some(if stem.starts_with("reeds") {
        (220.0, 50.0)
    } else if stem.starts_with("grass") || stem.starts_with("fern") {
        (150.0, 40.0)
    } else if stem.starts_with("wildflowers") {
        (110.0, 35.0)
    } else if stem.starts_with("leaf_litter") {
        (80.0, 25.0)
    } else {
        return None;
    })
}

/// Props this module streams instead of `place_props` spawning them at map entry.
pub(super) fn streams(p: &Prop) -> bool {
    (mode().0 && is_tree(p)) || (mode().1 && cover_range(p).is_some())
}

/// The streamed props of the map the player is on, set by `place_props` at every map change.
#[derive(Resource)]
pub(super) struct LodProps {
    generation: u32,
    props: Vec<Prop>,
}

impl LodProps {
    pub(super) fn new(props: Vec<Prop>) -> Self {
        static GEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
        Self { generation: GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed), props }
    }
}

/// On a merged cover scene root: its meshes cast no shadow (`merge_cover` reads it).
#[derive(Component)]
pub(super) struct CoverFade;

/// The impostor material: StandardMaterial plus the dithered distance fade of `tree_card.wesl`.
pub(crate) type TreeCardMaterial = ExtendedMaterial<StandardMaterial, CardExt>;

#[derive(Asset, AsBindGroup, TypePath, Clone, Default)]
pub(crate) struct CardExt {}

impl MaterialExtension for CardExt {
    fn fragment_shader() -> ShaderRef {
        "embedded://wrathplus_app_world/tree_card.wesl".into()
    }
    /// The card's fragment discards by its own distance fade and cut-out, which Bevy's default prepass knows nothing
    /// of: with a camera prepass on (TAA, contact shadows) the whole quad wrote depth and hid the world behind the
    /// discarded texels (E2: pale holes around far trees at dusk). A distant backdrop needs no prepass depth.
    fn enable_prepass() -> bool {
        false
    }
}

struct Tree {
    prop: Prop,
    pos: Vec3,
    /// L0 out to r0, L1 from there to r1, impostor beyond (fading in over the last w1 yards of the model).
    r0: f32,
    r1: f32,
    /// The fade-in yards of the impostor (it is invisible nearer than `r1 - w1`).
    w1: f32,
    l1: Option<String>,
    e0: Option<Entity>,
    e1: Option<Entity>,
    ei: Option<Entity>,
}

struct CoverGroup {
    template: Prop,
    rows: Vec<[f32; 5]>,
    range: f32,
    fade: f32,
    grassy: bool,
    live: Option<(Entity, u8)>,
}

struct CoverCell {
    lo: Vec2,
    groups: Vec<CoverGroup>,
}

#[derive(Default)]
pub(super) struct LodState {
    generation: u32,
    mat: Option<Handle<TreeCardMaterial>>,
    cards: HashMap<(String, u32), Handle<Mesh>>,
    trees: Vec<Tree>,
    cells: Vec<CoverCell>,
    seen: (f32, f32),
}

/// The atlas with mips (tiles are 256 px, five levels), linear and clamped.
fn load_atlas(root: &Path) -> Option<Image> {
    let img = image::open(root.join("gen/trees_lod/atlas.png")).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    let mut data = img.as_raw().clone();
    let (mut cw, mut ch) = (w as usize, h as usize);
    let mut cur = img.into_raw();
    let levels = 5;
    for _ in 1..levels {
        let (nw, nh) = ((cw / 2).max(1), (ch / 2).max(1));
        let mut next = vec![0u8; nw * nh * 4];
        for y in 0..nh {
            for x in 0..nw {
                for c in 0..4 {
                    let mut s = 0u32;
                    for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                        let (sx, sy) = ((x * 2 + dx).min(cw - 1), (y * 2 + dy).min(ch - 1));
                        s += cur[(sy * cw + sx) * 4 + c] as u32;
                    }
                    next[(y * nw + x) * 4 + c] = (s / 4) as u8;
                }
            }
        }
        data.extend_from_slice(&next);
        cur = next;
        (cw, ch) = (nw, nh);
    }
    let mut image = Image::new(
        Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8Unorm,
        RenderAssetUsages::RENDER_WORLD,
    );
    image.texture_descriptor.mip_level_count = levels;
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Linear,
        anisotropy_clamp: 4,
        ..default()
    });
    Some(image)
}

/// Three crossed square cards (0, 60, 120 degrees about Y) showing the baked views, in the model's own frame.
fn card_mesh(t: &TreesFile, m: &TreeModel, fade: (f32, f32)) -> Mesh {
    let c = Vec3::from(m.centre);
    let half = m.side * 0.5;
    let (mut pos, mut nor, mut uv, mut fd, mut idx) = (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (v0, v1) = (m.row as f32 / t.rows as f32, (m.row + 1) as f32 / t.rows as f32);
    for i in 0..t.views {
        let th = (i as f32 * 60.0).to_radians();
        let r = Vec3::new(th.cos(), 0.0, -th.sin());
        let base = pos.len() as u32;
        let (u0, u1) = (i as f32 / t.views as f32, (i + 1) as f32 / t.views as f32);
        for (sx, sy, u, v) in [(-1.0, -1.0, u0, v1), (1.0, -1.0, u1, v1), (1.0, 1.0, u1, v0), (-1.0, 1.0, u0, v0)] {
            pos.push((c + r * (sx * half) + Vec3::Y * (sy * half)).to_array());
            nor.push([0.0, 1.0, 0.0]);
            uv.push([u, v]);
            fd.push([fade.0, fade.1]);
        }
        idx.extend([base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    let mut mesh = Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::default());
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, pos);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, nor);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uv);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_1, fd);
    mesh.insert_indices(Indices::U32(idx));
    mesh
}

fn box_dist(p: Vec2, lo: Vec2, size: f32) -> f32 {
    let d = (lo - p).max(p - (lo + Vec2::splat(size))).max(Vec2::ZERO);
    d.length()
}

/// A cover group's tier from its cell distance: 0 full density, 1 half, 2 a quarter (tufts scaled up to cover as before).
fn cover_tier(d: f32, rg: f32, cur: Option<u8>) -> u8 {
    // 10 yd of hysteresis toward the tier it already has
    let bias = |t: u8| if cur == Some(t) { 10.0 } else { 0.0 };
    if d < rg * 0.45 + bias(0) {
        0
    } else if d < rg * 0.75 + bias(1) {
        1
    } else {
        2
    }
}

/// `more` extra tufts per tuft (fractions by hash): each between a tuft and a neighbour within 4 yd (so the ground height
/// is interpolated), or 0.7 yd beside a lone one.
fn extra_tufts(rows: &[[f32; 5]], more: f32) -> Vec<[f32; 5]> {
    let hash = |a: f32, b: f32, k: f32| {
        let h = ((a * 12.9898 + b * 78.233 + k * 37.719).sin() * 43758.547).fract().abs();
        h
    };
    let mut grid: HashMap<(i32, i32), Vec<usize>> = HashMap::new();
    for (i, r) in rows.iter().enumerate() {
        grid.entry(((r[0] / 4.0).floor() as i32, (r[1] / 4.0).floor() as i32)).or_default().push(i);
    }
    let mut out = Vec::new();
    for (i, r) in rows.iter().enumerate() {
        let n = more.floor() as u32 + (hash(r[0], r[1], 9.0) < more.fract()) as u32;
        for k in 0..n {
            let kf = k as f32 + 1.0;
            let (cx, cy) = ((r[0] / 4.0).floor() as i32, (r[1] / 4.0).floor() as i32);
            let mut near: Vec<usize> = Vec::new();
            for dx in -1..=1 {
                for dy in -1..=1 {
                    if let Some(v) = grid.get(&(cx + dx, cy + dy)) {
                        near.extend(v.iter().copied().filter(|&j| j != i && {
                            let o = &rows[j];
                            (o[0] - r[0]).powi(2) + (o[1] - r[1]).powi(2) < 16.0
                        }));
                    }
                }
            }
            let yaw = hash(r[0], r[1], kf + 1.0) * std::f32::consts::TAU;
            let sc = r[4] * (0.8 + 0.35 * hash(r[0], r[1], kf + 2.0));
            if near.is_empty() {
                let a = hash(r[0], r[1], kf + 3.0) * std::f32::consts::TAU;
                let d = 0.8 + 1.0 * hash(r[0], r[1], kf + 6.0);
                out.push([r[0] + a.cos() * d, r[1] + a.sin() * d, r[2], yaw, sc]);
            } else {
                let o = &rows[near[(hash(r[0], r[1], kf + 4.0) * near.len() as f32) as usize % near.len()]];
                let t = 0.3 + 0.4 * hash(r[0], r[1], kf + 5.0);
                // Spread outward: from the point between the two, 0.8 to 1.8 yd away from the line's middle, so
                // extras fill the gaps round a clump instead of piling into it.
                let (mx, my) = (r[0] + (o[0] - r[0]) * t, r[1] + (o[1] - r[1]) * t);
                let a = hash(r[0], r[1], kf + 3.0) * std::f32::consts::TAU;
                let d = 0.8 + 1.0 * hash(r[0], r[1], kf + 6.0);
                out.push([mx + a.cos() * d, my + a.sin() * d, r[2] + (o[2] - r[2]) * t, yaw, sc]);
            }
        }
    }
    out
}

fn build(
    st: &mut LodState,
    lod: &LodProps,
    meshes: &mut Assets<Mesh>,
    images: &mut Assets<Image>,
    materials: &mut Assets<TreeCardMaterial>,
) {
    st.generation = lod.generation;
    st.trees.clear();
    st.cells.clear();
    st.seen = (f32::NAN, f32::NAN);
    let t = table();
    if st.mat.is_none() && t.is_some() {
        let Some(img) = super::custom_root().and_then(|r| load_atlas(&r)) else {
            error!("tree_lod: atlas.png missing, impostors off");
            return;
        };
        st.mat = Some(materials.add(ExtendedMaterial {
            base: StandardMaterial {
                base_color_texture: Some(images.add(img)),
                alpha_mode: AlphaMode::Mask(0.5),
                double_sided: false,
                cull_mode: None,
                perceptual_roughness: 1.0,
                metallic: 0.0,
                reflectance: 0.0,
                ..default()
            },
            extension: CardExt {},
        }));
    }
    let mut by_cell: HashMap<(i32, i32, String), usize> = HashMap::new();
    let mut cells: Vec<CoverCell> = Vec::new();
    let mut cell_ix: HashMap<(i32, i32), usize> = HashMap::new();
    for p in &lod.props {
        if let (true, Some(t)) = (is_tree(p), t) {
            let m = &t.models[&p.model];
            let h = m.height * p.scale;
            let heavy = m.lod1.is_some() && m.tris > 2000;
            let (r0, r1) = if heavy {
                ((5.0 * h).clamp(55.0, 140.0), (14.0 * h).clamp(150.0, 400.0))
            } else {
                let r = (10.0 * h).clamp(100.0, 350.0);
                (r, r)
            };
            // the card mesh is shared by every tree of this model with the same fade distance: round r1 to 20 yd
            let r1 = (r1 / 20.0).round() * 20.0;
            let w1 = (r1 * 0.08).max(10.0);
            st.cards
                .entry((p.model.clone(), r1 as u32))
                .or_insert_with(|| meshes.add(card_mesh(t, m, (r1 - w1, r1))));
            st.trees.push(Tree {
                prop: p.clone(),
                pos: wow_to_bevy(p.pos),
                r0: r0.min(r1),
                r1,
                w1,
                l1: if heavy { m.lod1.clone() } else { None },
                e0: None,
                e1: None,
                ei: None,
            });
        } else if let Some((rg, fade)) = cover_range(p).filter(|_| mode().1) {
            let key = ((p.pos[0] / COVER_CELL).floor() as i32, (p.pos[1] / COVER_CELL).floor() as i32);
            let ci = *cell_ix.entry(key).or_insert_with(|| {
                cells.push(CoverCell { lo: Vec2::new(key.0 as f32, key.1 as f32) * COVER_CELL, groups: Vec::new() });
                cells.len() - 1
            });
            let gi = *by_cell.entry((key.0, key.1, p.model.clone())).or_insert_with(|| {
                cells[ci].groups.push(CoverGroup {
                    template: p.clone(),
                    rows: Vec::new(),
                    range: rg,
                    fade,
                    grassy: p.model.contains("grass"),
                    live: None,
                });
                cells[ci].groups.len() - 1
            });
            cells[ci].groups[gi].rows.push([p.pos[0], p.pos[1], p.pos[2], p.yaw, p.scale]);
        }
    }
    st.cells = cells;
    info!(
        "tree_lod: {} trees ({} card meshes), {} cover cells ({} groups)",
        st.trees.len(),
        st.cards.len(),
        st.cells.len(),
        st.cells.iter().map(|c| c.groups.len()).sum::<usize>()
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn stream_lod(
    mut commands: Commands,
    mut st: Local<LodState>,
    lod: Option<Res<LodProps>>,
    layout: Option<Res<LoadedLayout>>,
    camera: Query<&GlobalTransform, With<WorldCamera>>,
    assets: Res<AssetServer>,
    grass: Option<Res<GrassSettings>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<TreeCardMaterial>>,
    mut counts: ResMut<LodCounts>,
) {
    let (Some(lod), Some(layout), Ok(cam)) = (lod, layout, camera.single()) else { return };
    if st.generation != lod.generation {
        // place_props despawned every PlacedProp on the map change, our levels and cells included
        build(&mut st, &lod, &mut meshes, &mut images, &mut materials);
    }
    let eye = cam.translation();
    let mut budget = SPAWN_BUDGET;
    let st = &mut *st;
    let (mut n0, mut n1, mut ni) = (0, 0, 0);
    if let Some(mat) = st.mat.clone() {
        for t in &mut st.trees {
            let d = t.pos.distance(eye);
            // L0: the full model out to r0 (out to r1 when the model has no L1)
            let end0 = if t.l1.is_some() { t.r0 } else { t.r1 };
            match t.e0 {
                None if d < end0 && budget > 0 => {
                    budget -= 1;
                    t.e0 = Some(spawn_prop(&mut commands, &assets, &layout.0, &t.prop));
                }
                Some(e) if d > end0 + 10.0 => {
                    commands.entity(e).try_despawn();
                    t.e0 = None;
                }
                _ => {}
            }
            // L1: between r0 and r1
            if let Some(l1) = t.l1.clone() {
                match t.e1 {
                    None if d < t.r1 && d > t.r0 && budget > 0 => {
                        budget -= 1;
                        let mut p = t.prop.clone();
                        p.model = l1;
                        p.radius = 0.0; // L0 owns the trunk collider
                        let e = spawn_prop(&mut commands, &assets, &layout.0, &p);
                        commands.entity(e).insert(PropKey {
                            model: t.prop.model.clone(),
                            map: t.prop.map.unwrap_or(layout.0.map),
                            pos: t.prop.pos,
                            yaw: t.prop.yaw,
                            scale: t.prop.scale,
                            kind: t.prop.kind.clone(),
                        });
                        t.e1 = Some(e);
                    }
                    Some(e) if d > t.r1 + 10.0 || d < t.r0 - 10.0 => {
                        commands.entity(e).try_despawn();
                        t.e1 = None;
                    }
                    _ => {}
                }
            }
            // impostor: exists from a little before its fade-in, out to IMP_FAR
            let from = t.r1 - t.w1;
            match t.ei {
                None if d < IMP_FAR && d > from - 20.0 => {
                    if let Some(cards) = st.cards.get(&(t.prop.model.clone(), t.r1 as u32)) {
                        let tf = Transform::from_translation(t.pos)
                            .with_rotation(t.prop.rotation())
                            .with_scale(Vec3::splat(t.prop.scale));
                        t.ei = Some(
                            commands
                                .spawn((
                                    PlacedProp,
                                    Mesh3d(cards.clone()),
                                    MeshMaterial3d(mat.clone()),
                                    tf,
                                    Visibility::default(),
                                    // Round 4: impostors cast (alpha-masked cards, so a tree-shaped shadow); they used to stop at the near trees,
                                    // so the mid-distance forest threw no shadow at all.
                                ))
                                .id(),
                        );
                    }
                }
                Some(e) if d > IMP_FAR + 80.0 || d < from - 40.0 => {
                    commands.entity(e).try_despawn();
                    t.ei = None;
                }
                _ => {}
            }
            n0 += t.e0.is_some() as u32;
            n1 += t.e1.is_some() as u32;
            ni += t.ei.is_some() as u32;
        }
    }
    // ground clutter, merged per cell and model, thinner with distance
    let w = bevy_to_wow(eye);
    let eye2 = Vec2::new(w[0], w[1]);
    let (density, reach_mul) = grass.map_or((1.0, 1.0), |g| (g.density, g.range));
    let moved = st.seen != (density, reach_mul);
    st.seen = (density, reach_mul);
    let mut cover_budget = COVER_BUDGET;
    let mut ncover = 0;
    for cell in &mut st.cells {
        let d = box_dist(eye2, cell.lo, COVER_CELL);
        for g in &mut cell.groups {
            let rg = g.range * reach_mul;
            if moved {
                if let Some((e, _)) = g.live.take() {
                    commands.entity(e).try_despawn();
                }
            }
            if let Some((e, tier)) = g.live {
                if d > rg + 20.0 || (cover_tier(d, rg, Some(tier)) != tier && cover_budget > 0) {
                    commands.entity(e).try_despawn();
                    g.live = None;
                    if d > rg + 20.0 {
                        continue;
                    }
                }
            }
            if g.live.is_none() && d < rg && cover_budget > 0 && !super::cover_fx::off() {
                let tier = cover_tier(d, rg, None);
                let (keep, grow) = [(1.0, 1.0), (0.5, 1.35), (0.25, 1.7)][tier as usize];
                let centre = cell.lo + Vec2::splat(COVER_CELL * 0.5);
                let at = [centre.x, centre.y, g.rows[0][2]];
                let root = wow_to_bevy(at);
                let kept: Vec<[f32; 5]> = g
                    .rows
                    .iter()
                    .filter(|r| {
                        // the Settings density slider, per tuft (GroundCover's hash), applied when the cell spawns
                        let h = (r[0] * 12.9898 + r[1] * 78.233).sin() * 43758.547;
                        let h = h - h.floor();
                        let h2 = (h * 7.13).fract();
                        (!g.grassy || h < density) && h2 < keep
                    })
                    .copied()
                    .collect();
                // WOW_COVER_DENSITY: more tufts in the near tiers, grown between existing ones (same ground height)
                let dens = if tier < 2 { super::cover_fx::density() } else { 1.0 };
                let extra = if dens > 1.0 { extra_tufts(&kept, dens - 1.0) } else { Vec::new() };
                if std::env::var_os("WOW_COVER_LOG").is_some() {
                    info!("COVERLOG {} tier={tier} kept={} extra={}", g.template.model, kept.len(), extra.len());
                }
                let tfs: Vec<Transform> = kept
                    .iter()
                    .chain(extra.iter())
                    .map(|r| {
                        Transform::from_translation(wow_to_bevy([r[0], r[1], r[2]]) - root)
                            .with_rotation(Quat::from_rotation_y(r[3]))
                            .with_scale(Vec3::splat(r[4] * grow))
                    })
                    .collect();
                if tfs.is_empty() {
                    continue;
                }
                cover_budget -= 1;
                let p = Prop { pos: at, yaw: 0.0, scale: 1.0, radius: 0.0, glow: Some(0.0), ..g.template.clone() };
                let e = spawn_prop(&mut commands, &assets, &layout.0, &p);
                commands.entity(e).remove::<super::GroundCover>().insert((MergedCover(tfs), CoverFade));
                commands.entity(e).observe(merge_cover);
                g.live = Some((e, tier));
            }
            ncover += g.live.is_some() as u32;
        }
    }
    *counts = LodCounts { l0: n0, l1: n1, imp: ni, cover: ncover };
}

/// What `stream_lod` has live, for [`lod_stat`].
#[derive(Resource, Default)]
pub(crate) struct LodCounts {
    l0: u32,
    l1: u32,
    imp: u32,
    cover: u32,
}

/// A once-per-5-second line for the proof runs: what is live and what the camera sees (`vis_mesh` visible mesh entities,
/// `uniq_mesh_mat` distinct mesh and material pairs among them: the instanced draws a batching renderer needs at least).
pub(super) fn lod_stat(
    counts: Res<LodCounts>,
    time: Res<Time>,
    mut at: Local<f32>,
    visible: Query<(
        &ViewVisibility,
        &Mesh3d,
        Option<&MeshMaterial3d<StandardMaterial>>,
        Option<&MeshMaterial3d<TreeCardMaterial>>,
    )>,
    live: Query<&PlacedProp>,
) {
    let now = time.elapsed_secs();
    if now - *at < 5.0 {
        return;
    }
    *at = now;
    let (mut vis, mut std_vis) = (0u32, 0u32);
    let mut uniq = std::collections::HashSet::new();
    for (v, m, mat, card) in &visible {
        if v.get() {
            vis += 1;
            if let Some(mat) = mat {
                std_vis += 1;
                uniq.insert(format!("{:?}{:?}", m.0.id(), mat.0.id()));
            } else if let Some(card) = card {
                std_vis += 1;
                uniq.insert(format!("{:?}{:?}", m.0.id(), card.0.id()));
            }
        }
    }
    info!(
        "TREELOD_STAT l0={} l1={} imp={} cover_groups={} placed={} vis_mesh={vis} vis_std={std_vis} uniq_mesh_mat={}",
        counts.l0,
        counts.l1,
        counts.imp,
        counts.cover,
        live.iter().count(),
        uniq.len()
    );
}
