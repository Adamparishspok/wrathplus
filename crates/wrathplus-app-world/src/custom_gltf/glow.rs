//! Warm glow on placed glTF lanterns and flames (never windows: those are glass, see glass.rs), night and dusk only.
//!
//! Art convention (no code needed): a material whose name contains `glow` or `window_lit` (any case)
//! is emissive warm gold ([`GOLD`]). A material with a real glTF emissive factor or emissive map is
//! honoured too, with the same time-of-day scaling. Scale = `day_floor + (1 - day_floor) * night`,
//! where `night` follows the visible sun's elevation (full at or below 5 deg, ~0.7 at 15 deg, zero above 34 deg).
//! Each scene with lit materials gets at most one point light (not per window), only within
//! [`CULL`] yd of the camera, and at most [`MAX_LIGHTS`] in the world; the lake's reflections
//! pick it up for gold streaks.
//!
//! Painted windows (art convention, no code): a `<stem>.glow.png` beside `<stem>.glb` (or `<stem>.glow<N>.png`
//! for glTF material N when the file has several textures) is a mask in the base colour's UV space,
//! white = window. It becomes the material's emissive map, so only those pixels glow gold, with the same
//! time-of-day scaling, point light and switch. Make it with `tools/glow_mask.py`. `custom://` props only.
//!
//! Switches (env): `WOW_WINDOW_GLOW=0` turns it all off; `WOW_WINDOW_GLOW_STRENGTH` (emissive
//! multiplier, default 3), `WOW_WINDOW_GLOW_DAY` (noon floor 0..1, default 0.06),
//! `WOW_WINDOW_GLOW_LIGHT` (point light lumens at full night, default 15000, 0 = no light).
//! Needs lit models (`WorldTuning::model_light.lit`): an unlit `StandardMaterial` ignores emissive.

use std::collections::HashMap;

use bevy::prelude::*;
use wrathplus_world::lighting::WowLighting;
use wrathplus_world::view::WorldCamera;

pub(super) const GOLD: [f32; 3] = [1.0, 0.45, 0.12]; // ~2200 K lantern amber
const CULL: f32 = 70.0; // lights really cost and show now (clusters on): far windows read from the emissive core + halo
const MAX_LIGHTS: usize = 8;
const LIGHT_RANGE: f32 = 12.0;
/// Lantern light reaches only a few yd: a wall 2 yd away must not clip.
const LANTERN_RANGE: f32 = 5.0;
/// Halo cards vanish past this distance; the emissive glow itself has no distance limit (only point lights cull, at CULL).
const HALO_FAR: f32 = 300.0;
/// Visible-sun elevation (degrees) where the glow is full / gone.
const FULL_AT: f32 = 5.0;
const GONE_AT: f32 = 42.0; // smoothstep: ~0.82 at 15 deg (9694a8d4c widened it from 18 deg so lamps ramp in earlier)

#[derive(Resource, Clone, Copy, Debug)]
pub(crate) struct GlowParams {
    pub enabled: bool,
    pub strength: f32,
    pub day_floor: f32,
    pub light: f32,
}

impl GlowParams {
    pub(crate) fn from_env() -> Self {
        let f = |k: &str, d: f32| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
        Self {
            enabled: std::env::var("WOW_WINDOW_GLOW").as_deref() != Ok("0"),
            strength: f("WOW_WINDOW_GLOW_STRENGTH", 1.5),
            day_floor: f("WOW_WINDOW_GLOW_DAY", 0.0).clamp(0.0, 1.0), // 2026-12-06: an unlit lamp is clear/smoky glass by day, no amber floor (was 0.15: salmon panes at noon)
            light: f("WOW_WINDOW_GLOW_LIGHT", 15_000.0).max(0.0),
        }
    }
}

/// Lit materials and their emissive colour at full strength (before time of day).
#[derive(Resource, Default)]
pub(crate) struct GlowMaterials {
    base: HashMap<AssetId<StandardMaterial>, [f32; 3]>,
    last: f32,
}

impl GlowMaterials {
    pub(super) fn base_of(&self, id: AssetId<StandardMaterial>) -> Option<[f32; 3]> {
        self.base.get(&id).copied()
    }
    pub(super) fn set_base(&mut self, id: AssetId<StandardMaterial>, base: [f32; 3]) {
        self.base.insert(id, base);
        self.last = f32::NAN;
    }
}

/// On a scene root that has lit materials; the one point light exists only while near and dark.
#[derive(Component, Default)]
pub(super) struct GlowBuilding {
    pub meshes: Vec<Entity>,
    pub light: Option<Entity>,
    /// Halo card size in yd at close range (lantern 1.2, windows 2.5).
    pub halo_size: f32,
    pub built: bool,
    /// World spot of the lit glass (lanterns only): the point light hangs just below it.
    pub anchor: Option<Vec3>,
    /// This instance's glow 0..1 (PropGlow); 0 = dark house: no halos, no light.
    pub factor: f32,
}

/// Per-instance window glow 0..1 from the layout's `glow` (or [`auto_factor`]).
#[derive(Component)]
pub(crate) struct PropGlow(pub f32);

/// Houses with no explicit `glow` vary by position: 0 (30%), 0.6 (30%), 1 (40%); only village/building houses.
pub(super) fn auto_factor(model: &str, kind: &str, pos: [f32; 3]) -> Option<f32> {
    // The position-hash lottery was the source of "random" lit windows (2026-12-04, user): off unless WOW_BUILDING_LIGHT=old.
    // A house is lit or dark by its placement data now (`home` in the layout, see interior.rs), never by this hash.
    if !super::glass::building_light_old() {
        return None;
    }
    if !model.contains("house") || !(kind == "building" || kind == "village") {
        return None;
    }
    let h = ((pos[0] * 12.9898 + pos[1] * 78.233 + pos[2] * 37.719).sin() * 43758.5453).fract().abs();
    Some(if h < 0.3 { 0.0 } else if h < 0.6 { 0.6 } else { 1.0 })
}

/// A soft additive amber card at a lit window or lantern glass; top-level, follows `owner`.
#[derive(Component)]
pub(super) struct Halo {
    owner: Entity,
    pos: Vec3,
    size: f32,
}

#[derive(Resource)]
pub(super) struct HaloAssets {
    quad: Handle<Mesh>,
    mat: Handle<StandardMaterial>,
}

pub(super) fn init_halo(
    mut commands: Commands,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut meshes: ResMut<Assets<Mesh>>,
) {
    use bevy::asset::RenderAssetUsages;
    use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
    const N: u32 = 64;
    let mut px = Vec::with_capacity((N * N * 4) as usize);
    for y in 0..N {
        for x in 0..N {
            let (dx, dy) = ((x as f32 + 0.5) / N as f32 * 2.0 - 1.0, (y as f32 + 0.5) / N as f32 * 2.0 - 1.0);
            let a = (1.0 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
            px.extend_from_slice(&[255, 255, 255, (a * a * 255.0) as u8]);
        }
    }
    let img = Image::new(
        Extent3d { width: N, height: N, depth_or_array_layers: 1 },
        TextureDimension::D2,
        px,
        TextureFormat::Rgba8Unorm,
        RenderAssetUsages::default(),
    );
    let mat = materials.add(StandardMaterial {
        base_color: Color::linear_rgba(GOLD[0], GOLD[1], GOLD[2], 0.0),
        base_color_texture: Some(images.add(img)),
        unlit: true,
        alpha_mode: AlphaMode::Add,
        cull_mode: None,
        fog_enabled: false,
        ..default()
    });
    commands.insert_resource(HaloAssets { quad: meshes.add(Rectangle::new(1.0, 1.0)), mat });
}

/// Once a building's mask has loaded: cluster the mesh vertices whose UV lands on a white mask pixel
/// and hang a halo card on each cluster (<= 6). shortcut: needs vertices inside the window UVs.
pub(super) fn build_halos(
    mut commands: Commands,
    halo: Option<Res<HaloAssets>>,
    mut buildings: Query<(Entity, &mut GlowBuilding)>,
    parts: Query<(&Mesh3d, &MeshMaterial3d<StandardMaterial>, &GlobalTransform)>,
    meshes: Res<Assets<Mesh>>,
    materials: Res<Assets<StandardMaterial>>,
    images: Res<Assets<Image>>,
) {
    use bevy::mesh::VertexAttributeValues as V;
    let Some(halo) = halo else { return };
    for (e, mut b) in &mut buildings {
        if b.built {
            continue;
        }
        if b.factor < 0.05 {
            b.built = true; // a dark house: no halo cards
            continue;
        }
        let mut pts: Vec<Vec3> = Vec::new();
        let mut pending = false;
        for m in &b.meshes {
            let Ok((mesh, mat, gt)) = parts.get(*m) else { continue };
            let (Some(mesh), Some(mat)) = (meshes.get(&mesh.0), materials.get(&mat.0)) else {
                pending = true;
                continue;
            };
            let Some(h) = mat.emissive_texture.as_ref() else { continue };
            let Some(img) = images.get(h) else {
                pending = true;
                continue;
            };
            let (Some(V::Float32x3(pos)), Some(V::Float32x2(uv))) =
                (mesh.attribute(Mesh::ATTRIBUTE_POSITION), mesh.attribute(Mesh::ATTRIBUTE_UV_0))
            else {
                continue;
            };
            let (w, hh) = (img.width() as f32, img.height() as f32);
            let mut lit: Vec<Vec3> = Vec::new();
            for (p, t) in pos.iter().zip(uv) {
                let (x, y) = ((t[0].rem_euclid(1.0) * (w - 1.0)) as u32, (t[1].rem_euclid(1.0) * (hh - 1.0)) as u32);
                if img.get_color_at(x, y).map(|c| c.to_srgba().red > 0.5).unwrap_or(false) {
                    lit.push(gt.transform_point(Vec3::from_array(*p)));
                }
            }
            let (lo, hi) = pos.iter().fold((Vec3::MAX, Vec3::MIN), |(l, h), p| {
                (l.min(Vec3::from_array(*p)), h.max(Vec3::from_array(*p)))
            });
            let r = (hi - lo).length() * gt.compute_transform().scale.max_element() * 0.06;
            // Greedy clusters by distance to a running mean.
            let mut cl: Vec<(Vec3, f32)> = Vec::new();
            for p in lit {
                match cl.iter_mut().find(|(c, _)| c.distance(p) < r) {
                    Some((c, n)) => {
                        *c = (*c * *n + p) / (*n + 1.0);
                        *n += 1.0;
                    }
                    None => cl.push((p, 1.0)),
                }
            }
            if b.halo_size < 2.0 {
                cl.sort_by(|a, b| b.1.total_cmp(&a.1));
                cl.truncate(1); // a lantern has one glass
            }
            pts.extend(cl.into_iter().map(|c| c.0));
        }
        if pending {
            continue;
        }
        b.built = true;
        pts.truncate(6);
        info!("glow: {e:?} {} halos", pts.len());
        if b.halo_size < 2.0 {
            b.anchor = pts.first().map(|p| *p - Vec3::Y * 0.4);
        }
        for p in pts {
            commands.spawn((
                Halo { owner: e, pos: p, size: b.halo_size },
                Mesh3d(halo.quad.clone()),
                MeshMaterial3d(halo.mat.clone()),
                Transform::from_translation(p),
                bevy::light::NotShadowCaster,
            ));
        }
    }
}

/// Face the camera, keep ~6-10 px wide at range, follow the building, fade with the glow scale.
pub(super) fn face_halos(
    mut commands: Commands,
    params: Res<GlowParams>,
    lighting: Option<Res<WowLighting>>,
    halo: Option<Res<HaloAssets>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    camera: Query<&GlobalTransform, With<WorldCamera>>,
    owners: Query<(), With<GlowBuilding>>,
    mut halos: Query<(Entity, &Halo, &mut Transform, &mut Visibility)>,

) {
    let (Some(halo), Some(l), Ok(cam)) = (halo, lighting, camera.single()) else { return };
    let k = glow_scale(night_factor(l.celestial_dir.y), params.day_floor);
    if let Some(mut m) = materials.get_mut(&halo.mat) {
        m.base_color = Color::linear_rgba(GOLD[0] * 0.9, GOLD[1] * 0.9, GOLD[2] * 0.9, k.min(1.0) * 0.55);
    }
    let eye = cam.translation();
    for (e, h, mut tf, mut vis) in &mut halos {
        if owners.get(h.owner).is_err() {
            commands.entity(e).despawn();
            continue;
        }
        let d = eye.distance(h.pos);
        tf.translation = h.pos;
        tf.look_at(eye, Vec3::Y);
        // Far windows (the castle at ~700 yd) read from the emissive mask alone: no card.
        if d > HALO_FAR {
            vis.set_if_neq(Visibility::Hidden);
            continue;
        }
        vis.set_if_neq(Visibility::Inherited);
        tf.scale = Vec3::splat((d * 0.016).clamp(h.size * 0.3, h.size * 1.1));
    }
}

pub(super) fn is_glow_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.contains("glow")
}

/// LAB_RAIN_LIGHT=1: how far overcast darkness (0..0.6) lights the lanterns by day, so rain gets warm pools. 0 with the knob off.
pub(super) fn rain_dark(painted: Option<&wrathplus_world::sky::PaintedSky>) -> f32 {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var("LAB_RAIN_LIGHT").as_deref() == Ok("1")) {
        return 0.0;
    }
    let t = painted.map_or(0.0, |p| ((p.cloud_cover - 0.55) / 0.40).clamp(0.0, 1.0));
    0.6 * t * t * (3.0 - 2.0 * t)
}

/// LAB_RAIN_LAMPS (default on, `=0` restores the old behaviour: lanterns stay dark by day in rain unless LAB_RAIN_LIGHT=1): under a rain deck
/// street lanterns and braziers light, so the grey gets warm pools. Flames only: window glow and interior room lights are not touched.
pub(super) fn rain_lamps_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LAB_RAIN_LAMPS").as_deref() != Ok("0"))
}

/// The lantern lever in rain (0..0.85 by the overcast deck); the old [`rain_dark`] when LAB_RAIN_LAMPS=0.
pub(super) fn rain_dark_lamps(painted: Option<&wrathplus_world::sky::PaintedSky>) -> f32 {
    if !rain_lamps_on() {
        return rain_dark(painted);
    }
    let t = painted.map_or(0.0, |p| ((p.cloud_cover - 0.55) / 0.40).clamp(0.0, 1.0));
    0.85 * t * t * (3.0 - 2.0 * t)
}

/// 1 at night, 0 by day, from the visible sun's height (`celestial_dir.y`).
pub(super) fn night_factor(sun_y: f32) -> f32 {
    let el = sun_y.clamp(-1.0, 1.0).asin().to_degrees();
    let t = ((GONE_AT - el) / (GONE_AT - FULL_AT)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

pub(super) fn glow_scale(night: f32, day_floor: f32) -> f32 {
    day_floor + (1.0 - day_floor) * night
}

/// The painted-window mask beside a `custom://` glb for this material handle, if the file exists.
pub(super) fn mask_for(h: &Handle<StandardMaterial>, assets: &AssetServer) -> Option<Handle<Image>> {
    let path = h.path();
    let path = path?;
    if !path.source().to_string().contains("custom") {
        return None;
    }
    let n: String = path.label()?.strip_prefix("Material")?.chars().take_while(char::is_ascii_digit).collect();
    let stem = path.path().with_extension("").to_string_lossy().into_owned();
    let root = super::custom_root()?;
    [format!("{stem}.glow{n}.png"), format!("{stem}.glow.png")]
        .into_iter()
        .find(|f| root.join(f).is_file())
        .map(|f| assets.load(format!("custom://{f}")))
}

/// Mark a material as lit if its name or emissive says so; true when it is.
/// The first sight of a handle records its base; later instances reuse it.
pub(super) fn register(
    set: &mut GlowMaterials,
    id: AssetId<StandardMaterial>,
    m: &mut StandardMaterial,
    name: Option<&str>,
    masked: bool,
) -> bool {
    if set.base.contains_key(&id) {
        return true;
    }
    let named = masked || name.is_some_and(is_glow_name);
    let e = m.emissive;
    let real = m.emissive_texture.is_some() || e.red + e.green + e.blue > 0.0;
    if !named && !real {
        return false;
    }
    let base = if named {
        GOLD
    } else if e.red + e.green + e.blue > 0.0 {
        [e.red, e.green, e.blue]
    } else {
        [1.0, 1.0, 1.0] // emissive map with a zero factor: the map is the colour
    };
    set.base.insert(id, base);
    set.last = f32::NAN; // force tend_glow to paint late-streamed materials even when the sun is steady
    m.emissive = LinearRgba::new(0.0, 0.0, 0.0, 0.0);
    true
}

fn paint(m: &mut StandardMaterial, base: [f32; 3], k: f32) {
    // Alpha 0: exposure-independent emissive (Bevy mixes exposure by emissive.a).
    m.emissive = LinearRgba::new(base[0] * k, base[1] * k, base[2] * k, 0.0);
}

/// A lantern's glow light: `base` is the strength `tend_glow` set; [`flicker_lamps`] waves it every frame.
#[derive(Component)]
pub(super) struct GlowLamp {
    base: f32,
    phase: f32,
}

/// The same two-sine candle waver as the flame sockets, so lanterns and fires breathe alike.
pub(super) fn flicker_lamps(
    time: Res<Time>,
    tuning: Option<Res<crate::tuning::WorldTuning>>,
    mut lamps: Query<(&GlowLamp, &mut PointLight)>,
) {
    let ft = crate::tuning::WorldTuning::get(&tuning).flames;
    let ts = time.elapsed_secs() * ft.flicker_speed;
    for (g, mut l) in &mut lamps {
        if g.base <= 0.0 {
            continue;
        }
        let w = 0.6 * (ts * 9.0 + g.phase).sin() + 0.4 * (ts * 23.0 + g.phase * 2.3).sin();
        l.intensity = g.base * (1.0 + 0.12 * ft.flicker * w);
    }
}

pub(super) fn tend_glow(
    mut commands: Commands,
    time: Res<Time>,
    params: Res<GlowParams>,
    lighting: Option<Res<WowLighting>>,
    mut set: ResMut<GlowMaterials>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    camera: Query<&GlobalTransform, With<WorldCamera>>,
    mut buildings: Query<(Entity, &mut GlowBuilding)>,
    globals: Query<&GlobalTransform>,
    mut lights: Query<(&mut PointLight, &mut GlowLamp)>,
    painted: Option<Res<wrathplus_world::sky::PaintedSky>>,
    mut tick: Local<f32>,
) {
    let Some(l) = lighting else { return };
    let night = night_factor(l.celestial_dir.y);
    let rd = rain_dark(painted.as_deref());
    let lantern_k = super::flames::lamp_k(l.celestial_dir.y, rd);
    let lantern_range = if rd > 0.0 { 7.0 } else { LANTERN_RANGE };
    let k = glow_scale(night, params.day_floor) * params.strength;
    if set.last.is_nan() || (k - set.last).abs() > 0.004 {
        set.last = k;
        for (id, base) in &set.base {
            if let Some(mut m) = materials.get_mut(*id) {
                paint(&mut *m, *base, k);
            }
        }
    }
    *tick += time.delta_secs();
    if *tick < 0.5 {
        return;
    }
    *tick = 0.0;
    let Ok(cam) = camera.single() else { return };
    let eye = cam.translation();
    // Nearest first; only MAX_LIGHTS get one.
    let mut near: Vec<(f32, Entity, Vec3)> = Vec::new();
    for (e, b) in &buildings {
        // Only once the halos are built (every mesh loaded): a light placed from a half-loaded
        // building froze at a different spot each run (lake facade cream in one shot, grey the next).
        if !b.built {
            continue;
        }
        let pts: Vec<Vec3> = b.meshes.iter().filter_map(|m| globals.get(*m).ok()).map(|g| g.translation()).collect();
        if pts.is_empty() {
            continue;
        }
        let c = b.anchor.unwrap_or_else(|| pts.iter().sum::<Vec3>() / pts.len() as f32);
        if b.factor >= 0.05 {
            near.push((c.distance(eye), e, c));
        }
    }
    near.sort_by(|a, b| a.0.total_cmp(&b.0));
    let want = params.light > 0.0 && (night > 0.05 || rd > 0.05);
    let keep: Vec<_> = near.iter().take(MAX_LIGHTS).filter(|n| want && n.0 < CULL).map(|n| n.1).collect();
    // The nearest lanterns cast real, soft shadows (a cube map each); the rest stay shadowless.
    let shadowed: Vec<Entity> = near
        .iter()
        .filter(|n| keep.contains(&n.1))
        .take(super::flames::lamp_shadow_count())
        .map(|n| n.1)
        .collect();
    let soft = wrathplus_world::modern_shadows::soft_sun_size().is_some();
    for (e, mut b) in &mut buildings {
        let casts = b.halo_size < 2.0 && shadowed.contains(&e);
        match (keep.contains(&e), b.light) {
            (true, None) => {
                let Some(c) = near.iter().find(|n| n.1 == e).map(|n| n.2) else { continue };
                let inv = globals.get(e).map(|g| g.affine().inverse()).unwrap_or_default();
                let id = commands
                    .spawn((
                        PointLight {
                            intensity: params.light * if b.halo_size < 2.0 { 0.7 * lantern_k } else { night },
                            color: Color::linear_rgb(GOLD[0], GOLD[1], GOLD[2]),
                            range: if b.halo_size < 2.0 { lantern_range } else { LIGHT_RANGE },
                            shadow_maps_enabled: casts,
                            soft_shadows_enabled: soft,
                            // A lantern is a small glass lamp, not a point: the radius gives a wet road a glint.
                            radius: 0.15,
                            ..default()
                        },
                        GlowLamp { base: 0.0, phase: c.x * 1.3 + c.z * 0.7 },
                        Transform::from_translation(inv.transform_point3(c)),
                    ))
                    .id();
                info!("glow: light on {e:?} at {c:?}, {} lm", params.light * night);
                commands.entity(e).add_child(id);
                b.light = Some(id);
            }
            (true, Some(id)) => {
                if let Ok((mut pl, mut gl)) = lights.get_mut(id) {
                    pl.intensity = params.light * if b.halo_size < 2.0 { 0.7 * lantern_k } else { night };
                    gl.base = pl.intensity;
                    if pl.shadow_maps_enabled != casts {
                        pl.shadow_maps_enabled = casts;
                    }
                    if b.halo_size < 2.0 {
                        pl.range = lantern_range;
                    }
                }
            }
            (false, Some(id)) => {
                commands.entity(id).despawn();
                b.light = None;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_glow() {
        assert!(is_glow_name("Window_Glow"));
        assert!(!is_glow_name("window"));
        assert!(!is_glow_name("wall_stone"));
    }

    #[test]
    fn dark_at_noon_lit_at_dusk_and_night() {
        let y = |deg: f32| deg.to_radians().sin();
        assert_eq!(night_factor(y(60.0)), 0.0);
        assert_eq!(night_factor(y(5.0)), 1.0);
        // FULL_AT 5, GONE_AT 42: smoothstep(27/37) = 0.82 (the 0.7 this pinned was the pre-9694a8d4c curve).
        assert!((night_factor(y(15.0)) - 0.82).abs() < 0.02);
        assert_eq!(night_factor(y(-20.0)), 1.0);
        assert!((glow_scale(0.0, 0.06) - 0.06).abs() < 1e-6);
        assert_eq!(glow_scale(1.0, 0.06), 1.0);
    }

    #[test]
    fn a_painted_mask_makes_gold() {
        let mut set = GlowMaterials::default();
        let mut m = StandardMaterial::default();
        assert!(register(&mut set, AssetId::invalid(), &mut m, None, true));
        assert_eq!(set.base[&AssetId::invalid()], GOLD);
    }

    #[test]
    fn register_by_name_and_real_emissive() {
        let mut set = GlowMaterials::default();
        let mut m = StandardMaterial::default();
        assert!(!register(&mut set, AssetId::invalid(), &mut m, Some("stone"), false));
        assert!(register(&mut set, AssetId::invalid(), &mut m, Some("window_glow"), false));
        assert_eq!(set.base[&AssetId::invalid()], GOLD);
    }
}
