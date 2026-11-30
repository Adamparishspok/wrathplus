//! Warm window glow on placed glTF props and buildings, night and dusk only.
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
//! `WOW_WINDOW_GLOW_LIGHT` (point light lumens at full night, default 40000, 0 = no light).
//! Needs lit models (`WorldTuning::model_light.lit`): an unlit `StandardMaterial` ignores emissive.

use std::collections::HashMap;

use bevy::prelude::*;
use wrathplus_world::lighting::WowLighting;
use wrathplus_world::view::WorldCamera;

pub(super) const GOLD: [f32; 3] = [1.0, 0.55, 0.22]; // ~2200 K lantern amber
const CULL: f32 = 70.0;
const MAX_LIGHTS: usize = 8;
const LIGHT_RANGE: f32 = 14.0;
/// Visible-sun elevation (degrees) where the glow is full / gone.
const FULL_AT: f32 = 5.0;
const GONE_AT: f32 = 34.0; // smoothstep: ~0.7 at 15 deg (painting's lit windows at sunset)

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
            strength: f("WOW_WINDOW_GLOW_STRENGTH", 3.0),
            day_floor: f("WOW_WINDOW_GLOW_DAY", 0.06).clamp(0.0, 1.0),
            light: f("WOW_WINDOW_GLOW_LIGHT", 40_000.0).max(0.0),
        }
    }
}

/// Lit materials and their emissive colour at full strength (before time of day).
#[derive(Resource, Default)]
pub(crate) struct GlowMaterials {
    base: HashMap<AssetId<StandardMaterial>, [f32; 3]>,
    last: f32,
}

/// On a scene root that has lit materials; the one point light exists only while near and dark.
#[derive(Component, Default)]
pub(super) struct GlowBuilding {
    pub meshes: Vec<Entity>,
    pub light: Option<Entity>,
}

pub(super) fn is_glow_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.contains("glow") || n.contains("window_lit")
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
    debug!("glow: mask_for path {path:?}");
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
    mut lights: Query<&mut PointLight>,
    mut tick: Local<f32>,
) {
    let Some(l) = lighting else { return };
    let night = night_factor(l.celestial_dir.y);
    let k = glow_scale(night, params.day_floor) * params.strength;
    if set.last.is_nan() || (k - set.last).abs() > 0.004 {
        set.last = k;
        for (id, base) in &set.base {
            if let Some(m) = materials.get_mut(*id) {
                paint(m, *base, k);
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
        let pts: Vec<Vec3> = b.meshes.iter().filter_map(|m| globals.get(*m).ok()).map(|g| g.translation()).collect();
        if pts.is_empty() {
            continue;
        }
        let c = pts.iter().sum::<Vec3>() / pts.len() as f32;
        near.push((c.distance(eye), e, c));
    }
    near.sort_by(|a, b| a.0.total_cmp(&b.0));
    let want = params.light > 0.0 && night > 0.05;
    let keep: Vec<_> = near.iter().take(MAX_LIGHTS).filter(|n| want && n.0 < CULL).map(|n| n.1).collect();
    for (e, mut b) in &mut buildings {
        match (keep.contains(&e), b.light) {
            (true, None) => {
                let Some(c) = near.iter().find(|n| n.1 == e).map(|n| n.2) else { continue };
                let inv = globals.get(e).map(|g| g.affine().inverse()).unwrap_or_default();
                let id = commands
                    .spawn((
                        PointLight {
                            intensity: params.light * night,
                            color: Color::linear_rgb(GOLD[0], GOLD[1], GOLD[2]),
                            range: LIGHT_RANGE,
                            shadows_enabled: false,
                            ..default()
                        },
                        Transform::from_translation(inv.transform_point3(c)),
                    ))
                    .id();
                commands.entity(e).add_child(id);
                b.light = Some(id);
            }
            (true, Some(id)) => {
                if let Ok(mut pl) = lights.get_mut(id) {
                    pl.intensity = params.light * night;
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
        assert!(is_glow_name("wall_window_lit_01"));
        assert!(!is_glow_name("wall_stone"));
    }

    #[test]
    fn dark_at_noon_lit_at_dusk_and_night() {
        let y = |deg: f32| deg.to_radians().sin();
        assert_eq!(night_factor(y(60.0)), 0.0);
        assert_eq!(night_factor(y(5.0)), 1.0);
        assert!((night_factor(y(15.0)) - 0.7).abs() < 0.05);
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
