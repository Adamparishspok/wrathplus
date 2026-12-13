//! Contact shadows and canopy dapple for placed props (render lane round 3, items 1-2).
//!
//! The sun's shadow map is soft and far away; where an object meets the ground it reads as floating. This is the unit blob
//! shadow's trick (`blob_shadow.rs`) for the layout's trees, rocks, bushes and buildings: a soft multiply decal draped on
//! the terrain colliders by the shared projector, drawn through the effect stream (three draws in all).
//!
//! * Trunk / rock / bush: a small radial blob, strong at the foot.
//! * Buildings: a rounded-box gradient that darkens the ground against the walls.
//! * Tree canopies: a large weak decal with leaf-gap blotches (a different one per tree yaw), the ambient occlusion
//!   under a crown that the cascaded shadow map (2-3 cascades, hard at range) cannot show.
//!
//! Only items within [`NEAR`] yd of the camera hold geometry; each is projected once (a few per frame) and the per-item
//! far fade is applied while the cached triangles are copied onto the stream. `LAB_CONTACT_PROPS=0` turns it off.

use std::collections::HashMap;

use bevy::asset::RenderAssetUsages;
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use wrathplus_world::decal::{DecalFrame, WorldDecal};
use wrathplus_world::particles::buffer::{begin_effect_frame, EffectVertex};
use wrathplus_world::view::WorldCamera;


/// Items hold geometry out to here (yd); the alpha fades over the last 30.
const NEAR: f32 = 95.0;
/// Items projected per frame at most.
const BUDGET: usize = 28;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Look {
    /// Round blob (trunk, rock, bush).
    Blob,
    /// Rounded-box gradient (buildings).
    Box,
    /// Leaf-gap blotches under a crown.
    Dapple,
}

#[derive(Clone)]
struct Item {
    at: Vec3,
    half: f32,
    strength: f32,
    yaw: f32,
    look: Look,
    alive: bool,
}

/// The current map's items, set by `place_props` at every map change.
#[derive(Resource, Default)]
pub(super) struct ContactItems {
    items: Vec<Item>,
    by_entity: HashMap<Entity, Vec<usize>>,
    free: Vec<usize>,
    gone: Vec<usize>,
}

#[derive(Resource)]
struct ContactAssets {
    tex: [Handle<Image>; 3],
    owner: [Entity; 3],
}

pub(super) fn enabled() -> bool {
    static M: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *M.get_or_init(|| std::env::var("LAB_CONTACT_PROPS").as_deref() != Ok("0"))
}

pub(super) struct ContactPlugin;

impl Plugin for ContactPlugin {
    fn build(&self, app: &mut App) {
        if !enabled() {
            return;
        }
        app.init_resource::<ContactItems>()
            .add_systems(Update, collect)
            .init_resource::<ContactCache>()
            .add_systems(Startup, setup)
            .add_systems(Update, update)
            .add_systems(PostUpdate, push.after(begin_effect_frame));
    }
}

fn setup(mut commands: Commands, mut images: ResMut<Assets<Image>>) {
    let mk = |images: &mut Assets<Image>, w: u32, f: &dyn Fn(f32, f32) -> f32| {
        let mut data = Vec::with_capacity((w * w * 4) as usize);
        for y in 0..w {
            for x in 0..w {
                let (u, v) = ((x as f32 + 0.5) / w as f32 * 2.0 - 1.0, (y as f32 + 0.5) / w as f32 * 2.0 - 1.0);
                let a = f(u, v).clamp(0.0, 1.0);
                // a cool, slightly warm-brown dark: multiplied into the lit ground
                data.extend_from_slice(&[(0.17 * 255.0) as u8, (0.19 * 255.0) as u8, (0.25 * 255.0) as u8, (a * 255.0) as u8]);
            }
        }
        images.add(Image::new(
            Extent3d { width: w, height: w, depth_or_array_layers: 1 },
            TextureDimension::D2,
            data,
            TextureFormat::Rgba8Unorm,
            RenderAssetUsages::RENDER_WORLD,
        ))
    };
    let blob = mk(&mut images, 64, &|u, v| smooth(0.45, 1.0, (u * u + v * v).sqrt()));
    // a rounded box: full inside 0.62, falling to 0 at 1.0 (superellipse norm)
    let boxy = mk(&mut images, 64, &|u, v| {
        let n = (u.abs().powf(4.0) + v.abs().powf(4.0)).powf(0.25);
        smooth(0.55, 1.0, n)
    });
    let dapple = mk(&mut images, 128, &|u, v| {
        let r = (u * u + v * v).sqrt();
        let env = smooth(0.25, 1.0, r);
        // two octaves of value noise: gaps in the crown let the sun through (alpha drops)
        let n = 0.62 * vnoise(u * 5.5 + 11.0, v * 5.5 + 3.0) + 0.38 * vnoise(u * 12.0 + 40.0, v * 12.0 + 17.0);
        env * (0.35 + 0.65 * smooth(0.62, 0.28, n))
    });
    let owner = [(); 3].map(|_| commands.spawn_empty().id());
    commands.insert_resource(ContactAssets { tex: [blob, boxy, dapple], owner });
}

/// 1 at `hi`, 0 at `lo` (smoothstep), either order.
fn smooth(hi: f32, lo: f32, x: f32) -> f32 {
    let t = ((x - lo) / (hi - lo)).clamp(0.0, 1.0);
    1.0 - (1.0 - t) * (1.0 - t) * (3.0 - 2.0 * (1.0 - t))
}

fn hash(x: i32, y: i32) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x9E37_79B1) ^ (y as u32).wrapping_mul(0x85EB_CA77);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B_3C6D);
    h ^= h >> 12;
    (h & 0xFFFF) as f32 / 65535.0
}

fn vnoise(x: f32, y: f32) -> f32 {
    let (xi, yi) = (x.floor(), y.floor());
    let (fx, fy) = (x - xi, y - yi);
    let (sx, sy) = (fx * fx * (3.0 - 2.0 * fx), fy * fy * (3.0 - 2.0 * fy));
    let (xi, yi) = (xi as i32, yi as i32);
    let a = hash(xi, yi) * (1.0 - sx) + hash(xi + 1, yi) * sx;
    let b = hash(xi, yi + 1) * (1.0 - sx) + hash(xi + 1, yi + 1) * sx;
    a * (1.0 - sy) + b * sy
}

/// Model bounds (half extents x, y(height), z) from the glTF accessors, node scale and translation applied.
fn extent(model: &str, cache: &mut HashMap<String, Option<Vec3>>) -> Option<Vec3> {
    if let Some(e) = cache.get(model) {
        return *e;
    }
    let e = (|| {
        let path = super::custom_root()?.join(model);
        let bytes = std::fs::read(&path).ok()?;
        let json: serde_json::Value = if bytes.starts_with(b"glTF") {
            let len = u32::from_le_bytes(bytes.get(12..16)?.try_into().ok()?) as usize;
            serde_json::from_slice(bytes.get(20..20 + len)?).ok()?
        } else {
            serde_json::from_slice(&bytes).ok()?
        };
        let acc = json["accessors"].as_array()?;
        let meshes = json["meshes"].as_array()?;
        let nodes = json["nodes"].as_array()?;
        let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        let mut stack: Vec<(usize, Vec3, Vec3)> = Vec::new();
        let scene = json["scenes"].get(json["scene"].as_u64().unwrap_or(0) as usize)?;
        for r in scene["nodes"].as_array()? {
            stack.push((r.as_u64()? as usize, Vec3::ONE, Vec3::ZERO));
        }
        while let Some((n, s, t)) = stack.pop() {
            let node = nodes.get(n)?;
            let v3 = |k: &str, d: Vec3| {
                node[k].as_array().and_then(|a| Some(Vec3::new(a.first()?.as_f64()? as f32, a.get(1)?.as_f64()? as f32, a.get(2)?.as_f64()? as f32))).unwrap_or(d)
            };
            let ns = v3("scale", Vec3::ONE);
            let nt = v3("translation", Vec3::ZERO);
            let (s2, t2) = (s * ns, t + s * nt);
            if let Some(m) = node["mesh"].as_u64() {
                for prim in meshes.get(m as usize)?["primitives"].as_array()? {
                    let a = acc.get(prim["attributes"]["POSITION"].as_u64()? as usize)?;
                    let g = |k: &str| {
                        let v = a[k].as_array()?;
                        Some(Vec3::new(v[0].as_f64()? as f32, v[1].as_f64()? as f32, v[2].as_f64()? as f32))
                    };
                    let (mn, mx) = (g("min")?, g("max")?);
                    for c in [mn, mx] {
                        let p = t2 + s2 * c;
                        lo = lo.min(p);
                        hi = hi.max(p);
                    }
                }
            }
            for c in node["children"].as_array().into_iter().flatten() {
                stack.push((c.as_u64()? as usize, s2, t2));
            }
        }
        (lo.x <= hi.x).then(|| (hi - lo) * 0.5)
    })();
    cache.insert(model.to_string(), e);
    e
}

/// Items for one spawned prop (none for ground cover, fences and the like).
fn classify(model: &str, kind: &str, scale: f32, at: Vec3, yaw: f32, cache: &mut HashMap<String, Option<Vec3>>) -> Vec<Item> {
    let mut out = Vec::new();
    if model.is_empty() {
        return out;
    }
    let kind = kind.strip_prefix("scatter_").unwrap_or(kind);
    let stem = model.rsplit('/').next().unwrap_or("");
    let is_tree = matches!(kind, "tree" | "vale_tree")
        || (matches!(kind, "vale_dress" | "rimcliff" | "dress" | "basedress" | "lakedress") && ["pine", "oak", "birch", "maple", "tall", "willow", "aspen", "elm", "cedar", "spruce", "fir", "chestnut", "tree_"].iter().any(|t| stem.contains(t)));
    let is_rock = matches!(kind, "rock" | "vale_rock" | "deadwood") || (matches!(kind, "rimcliff" | "dress") && (stem.starts_with("boulder") || stem.starts_with("mossy_rocks")));
    let is_bush = matches!(kind, "bush" | "vale_bush" | "dress") && (stem.starts_with("bush") || stem.starts_with("bramble") || stem.starts_with("flowerbush"));
    let is_building = matches!(kind, "building" | "vale_building" | "camp" | "village" | "dress") && (stem.contains("house") || stem.starts_with("hub_") || stem.starts_with("smithy") || stem.starts_with("cottage") || stem.starts_with("tavern") || stem.starts_with("camp_tent") || stem.starts_with("church") || stem.starts_with("vale_") && !stem.contains("bridge"));
    if !(is_tree || is_rock || is_bush || is_building) {
        return out;
    }
    let Some(e) = extent(model, cache) else { return out };
    let (hx, hy, hz) = (e.x * scale, e.y * scale, e.z * scale);
    let foot = hx.max(hz);
    let mk = |half: f32, strength: f32, yaw: f32, look: Look| Item { at, half, strength, yaw, look, alive: true };
    if is_tree {
        out.push(mk((0.45 * scale * 2.6 + 0.6).max(1.1), 0.62, yaw, Look::Blob));
        if foot > 1.5 && hy > 3.0 {
            let crown = foot * if stem.contains("pine") { 1.15 } else { 1.0 };
            out.push(mk(crown, 0.40, yaw + at.x * 7.1, Look::Dapple));
        }
    } else if is_building {
        if foot < 1.2 || hx.max(hz) > 3.0 * hx.min(hz) {
            return out;
        }
        out.push(mk(foot / 0.55, 0.62, 0.0, Look::Box));
    } else if is_rock {
        if foot < 0.3 {
            return out;
        }
        out.push(mk(foot / 0.5 + 0.1, 0.60, yaw, Look::Blob));
    } else {
        out.push(mk(foot / 0.5 + 0.15, 0.48, yaw, Look::Blob));
    }
    out
}

/// Register each prop as it spawns (layout, streamed trees, spawned-in props), drop it when it goes.
fn collect(
    mut items: ResMut<ContactItems>,
    added: Query<(Entity, &super::PropKey, &Transform), Added<super::PropKey>>,
    mut removed: RemovedComponents<super::PropKey>,
    mut ext: Local<HashMap<String, Option<Vec3>>>,
) {
    for e in removed.read() {
        if let Some(ix) = items.by_entity.remove(&e) {
            for i in ix {
                items.items[i].alive = false;
                items.free.push(i);
                items.gone.push(i);
            }
        }
    }
    for (e, key, tf) in &added {
        let yaw = tf.rotation.to_euler(EulerRot::YXZ).0;
        let made = classify(&key.model, &key.kind, key.scale, tf.translation, yaw, &mut ext);
        let mut ids = Vec::new();
        for it in made {
            let i = match items.free.pop() {
                Some(i) => {
                    items.items[i] = it;
                    i
                }
                None => {
                    items.items.push(it);
                    items.items.len() - 1
                }
            };
            ids.push(i);
        }
        if !ids.is_empty() {
            items.by_entity.insert(e, ids);
        }
    }
}

#[derive(Default)]
struct Cached {
    verts: Vec<EffectVertex>,
    surfaces: usize,
}

#[derive(Resource, Default)]
struct ContactCache(HashMap<usize, Cached>);

#[derive(Default)]
struct State {
    near: Vec<usize>,
    last_eye: Vec3,
    last_surfaces: usize,
    last_items: usize,
    stamp: f32,
    logged: f32,
}

fn update(
    time: Res<Time>,
    mut items: ResMut<ContactItems>,
    decals: WorldDecal,
    cam: Query<&GlobalTransform, With<WorldCamera>>,
    mut cache: ResMut<ContactCache>,
    mut st: Local<State>,
) {
    let Ok(cam) = cam.single() else { return };
    let eye = cam.translation();
    let surfaces = decals.receiver_count();
    // pop the removed/recycled indices out of the cache, and re-gather the near set when the registry changed
    if items.is_changed() {
        st.last_eye = Vec3::splat(1.0e9);
    }
    let gone = std::mem::take(&mut items.bypass_change_detection().gone);
    for i in gone {
        cache.0.remove(&i);
    }
    let now = time.elapsed_secs();
    if eye.distance(st.last_eye) > 4.0 || now - st.stamp > 1.0 {
        st.last_eye = eye;
        st.stamp = now;
        let r2 = (NEAR + 12.0) * (NEAR + 12.0);
        let near: Vec<usize> = items.items.iter().enumerate().filter(|(_, i)| i.alive && i.at.distance_squared(eye) < r2).map(|(k, _)| k).collect();
        let keep: std::collections::HashSet<usize> = near.iter().copied().collect();
        cache.0.retain(|k, _| keep.contains(k));
        st.near = near;
    }
    if surfaces == 0 {
        return;
    }
    st.last_surfaces = surfaces;
    if now - st.logged > 5.0 {
        st.logged = now;
        let with = cache.0.values().filter(|c| !c.verts.is_empty()).count();
        let tris: usize = cache.0.values().map(|c| c.verts.len() / 3).sum();
        let mut nn: Vec<(f32, usize)> = st.near.iter().filter(|k| items.items[**k].look == Look::Dapple).map(|k| (items.items[*k].at.distance(eye), *k)).collect();
        nn.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (d, k) in nn.iter().take(10) {
            let it = &items.items[*k];
            info!("contact near: d {:.1} half {:.1} {:?} str {:.2} verts {}", d, it.half, it.look, it.strength, cache.0.get(k).map_or(0, |c| c.verts.len()));
        }
        info!("contact: {} near, {} cached ({} with ground, {} tris), {} surfaces", st.near.len(), cache.0.len(), with, tris, surfaces);
    }
    let mut budget = BUDGET;
    let near = st.near.clone();
    for k in near {
        let stale = cache.0.get(&k).is_none_or(|c| c.surfaces != surfaces);
        if !stale {
            continue;
        }
        if budget == 0 {
            break;
        }
        budget -= 1;
        let it = &items.items[k];
        let (s, c) = it.yaw.sin_cos();
        let frame = DecalFrame {
            center: it.at,
            sin: s,
            cos: c,
            min_x: -it.half,
            max_x: it.half,
            min_z: -it.half,
            max_z: it.half,
            min_y: -(it.half * 0.6).max(1.2),
            max_y: (it.half * 0.5).max(1.5),
        };
        let mut verts = Vec::new();
        let strength = (it.strength * k_env()).min(0.72); // default: a multiply decal at full strength is pure black (the dusk foreground band under rocks); 0.72 keeps the ground's colour
        let ok = decals.project(&mut verts, &frame, |_| strength, |x, z| frame.rect_uv(x, z));
        if !ok {
            verts.clear();
        }
        // the colliders are the coarse ground: lift the decal off it so it clears the drawn (finer) terrain
        let lift = lift_env();
        for v in verts.iter_mut() {
            v.pos[1] += lift;
        }
        cache.0.insert(k, Cached { verts, surfaces });
    }
}

/// Copy the cached decals onto the effect stream: three multiply draws, with the far fade applied per item.
fn push(
    assets: Option<Res<ContactAssets>>,
    items: Res<ContactItems>,
    cache: Res<ContactCache>,
    cam: Query<(Entity, &GlobalTransform), With<WorldCamera>>,
    mut draw: wrathplus_world::particles::buffer::WorldEffectDraw,
    mut scratch: Local<[Vec<EffectVertex>; 3]>,
) {
    let Some(assets) = assets else { return };
    let Ok((cam_e, cam_tf)) = cam.single() else { return };
    let eye = cam_tf.translation();
    // the sort key is the anchor's view depth (`sky_order` rungs assume a point in front of the camera, like a unit's feet)
    let anchor = eye + cam_tf.forward() * 8.0;
    for v in scratch.iter_mut() {
        v.clear();
    }
    for (k, cached) in cache.0.iter() {
        let Some(it) = items.items.get(*k).filter(|i| i.alive) else { continue };
        let d = it.at.distance(eye);
        let fade = 1.0 - ((d - (NEAR - 30.0)) / 30.0).clamp(0.0, 1.0);
        if fade <= 0.0 {
            continue;
        }
        let slot = match it.look {
            Look::Blob => 0,
            Look::Box => 1,
            Look::Dapple => 2,
        };
        scratch[slot].extend(cached.verts.iter().map(|v| EffectVertex { color: [1.0, 1.0, 1.0, v.color[3] * fade], ..*v }));
    }
    let rb = wrathplus_world::sky_order::Rung::DECAL_RASTER * rb_env();
    for slot in 0..3 {
        if scratch[slot].is_empty() {
            continue;
        }
        let mut batch = draw
            .batch(cam_e, assets.tex[slot].id())
            .multiply()
            .anchored(anchor)
            .rung(wrathplus_world::sky_order::Rung::SHADOW_SORT, rb)
            .owner(assets.owner[slot]);
        batch.vertices(&scratch[slot]);
        batch.tris();
    }
}

fn rb_env() -> i32 {
    static M: std::sync::OnceLock<i32> = std::sync::OnceLock::new();
    *M.get_or_init(|| std::env::var("LAB_CONTACT_RB").ok().and_then(|v| v.parse().ok()).unwrap_or(64))
}

/// `LAB_CONTACT_K`: strength multiplier (a visibility test knob).
fn k_env() -> f32 {
    static M: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *M.get_or_init(|| std::env::var("LAB_CONTACT_K").ok().and_then(|v| v.parse().ok()).unwrap_or(if wrathplus_world::light2_on() { 0.8 } else { 2.2 })) // LAB_LIGHT2: 0.6 x 2.2 saturated the multiply decal to black under rocks and props (the dusk foreground band)
}

/// `LAB_CONTACT_LIFT`: yards the decals ride above the collider ground.
fn lift_env() -> f32 {
    static M: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *M.get_or_init(|| std::env::var("LAB_CONTACT_LIFT").ok().and_then(|v| v.parse().ok()).unwrap_or(0.03))
}
