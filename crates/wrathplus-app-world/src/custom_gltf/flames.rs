//! Flame sockets on placed props. Flames are never painted into a model's atlas (house rule), so a sconce, brazier,
//! lantern or candle is modelled unlit and gets its fire here at run time: one of our own spell effects
//! (`assets/vfx/effects/<name>.json`, docs/vfx.md, played by `spell_fx::own_vfx::spawn_own`) plus an optional warm
//! point light with a gentle flicker. Each light is both a Bevy `PointLight` (glTF props and rooms) and a
//! `WorldPointLight` (the M2 shader's own table: characters and NPCs), flickering together.
//!
//! Data is the layout's `"flames"` table, keyed by a prop's `"flame"` key, or by its model path when it has none, so every
//! placement of a model gets its flame: `{"offset": [x, y, z], "vfx": "prop_flame", "color": [r, g, b],
//! "intensity": lm, "range": yd, "flicker": 0..1}`. `offset` is in the model's own frame (glTF axes, y up) before the
//! prop's scale; `intensity` 0 means the flame only (the interior glbs carry their own KHR lights). A prop with an empty
//! `model` is a bare socket (the kit sconces baked into an interior piece): only the flame stands there.
//!
//! Cost: a socket spawns its effect only within [`FLAME_RANGE`] yd of the camera (hysteresis [`FLAME_HOLD`]), and only the
//! [`MAX_LIGHTS`] nearest lit sockets carry a point light.

use std::sync::Arc;

use bevy::prelude::*;

use wrathplus_world::lighting::WorldPointLight;
use wrathplus_world::view::WorldCamera;

use crate::entities::spell_fx::own_vfx::{spawn_own, OwnVfx};

const FLAME_RANGE: f32 = 60.0;
const FLAME_HOLD: f32 = 66.0;
// A crypt room (the cloister) holds ~27 sconces; 12 left most of a room unlit.
const MAX_LIGHTS: usize = 24;

#[derive(serde::Deserialize, Clone)]
pub(super) struct FlameDef {
    #[serde(default)]
    pub offset: [f32; 3],
    pub vfx: String,
    #[serde(default = "warm")]
    pub color: [f32; 3],
    #[serde(default)]
    pub intensity: f32,
    #[serde(default = "twelve")]
    pub range: f32,
    #[serde(default = "quarter")]
    pub flicker: f32,
    /// Outdoor lantern: the light fades in with darkness (cube of the night factor), so dusk has no hot ground pool.
    #[serde(default)]
    pub night_only: bool,
}

fn warm() -> [f32; 3] {
    [1.0, 0.62, 0.28]
}
fn twelve() -> f32 {
    12.0
}
fn quarter() -> f32 {
    0.25
}

/// On a placed prop that carries a flame: the effect and light children exist only while it is near.
#[derive(Component)]
pub(super) struct FlameSocket {
    def: Arc<FlameDef>,
    fx: Option<Entity>,
    light: Option<Entity>,
}

impl FlameSocket {
    /// `outdoor`: on the layout's own open-air map; only then may the light fade with daylight (night_only), never in crypts.
    pub(super) fn new(def: &FlameDef, outdoor: bool) -> Self {
        let mut d = def.clone();
        // shortcut: outdoor lanterns/braziers/lamps are all < 40k lm (lantern post and lamp 36k: they lit the ground by day too); replace with the layout flag once layout.json carries it.
        d.night_only = outdoor && (d.night_only || (d.intensity > 0.0 && d.intensity < 40_000.0));
        Self { def: Arc::new(d), fx: None, light: None }
    }
}

#[derive(Component)]
pub(super) struct FlameLight {
    base: f32,
    flicker: f32,
    phase: f32,
    night_only: bool,
    color: [f32; 3],
    range: f32,
}

/// Which sockets in `near` (distance, index) hold a light: the nearest [`MAX_LIGHTS`] that want one.
fn lit(near: &mut [(f32, usize, bool)]) -> Vec<usize> {
    near.sort_by(|a, b| a.0.total_cmp(&b.0));
    near.iter().filter(|n| n.2).take(MAX_LIGHTS).map(|n| n.1).collect()
}

pub(super) fn tend_flames(
    mut commands: Commands,
    time: Res<Time>,
    mut last: Local<f32>,
    camera: Query<&GlobalTransform, With<WorldCamera>>,
    mut sockets: Query<(Entity, &GlobalTransform, &mut FlameSocket)>,
    (vfx, world_assets, asset_server): (
        Option<ResMut<OwnVfx>>,
        Option<Res<wrathplus_assets::WorldAssets>>,
        Res<AssetServer>,
    ),
) {
    // Four times a second: a flame does not need to react to a frame.
    if time.elapsed_secs() - *last < 0.25 {
        return;
    }
    *last = time.elapsed_secs();
    let (Ok(cam), Some(mut vfx), Some(wa)) = (camera.single(), vfx, world_assets) else {
        return;
    };
    let eye = cam.translation();
    let mut near: Vec<(f32, usize, bool)> = Vec::new();
    let mut all: Vec<_> = sockets.iter_mut().collect();
    for (i, (_, gt, s)) in all.iter().enumerate() {
        let d = gt.translation().distance(eye);
        let reach = if s.fx.is_some() { FLAME_HOLD } else { FLAME_RANGE };
        if d < reach {
            near.push((d, i, s.def.intensity > 0.0));
        }
    }
    let lights = lit(&mut near);
    let near_set: std::collections::HashSet<usize> = near.iter().map(|n| n.1).collect();
    for (i, (prop, _, s)) in all.iter_mut().enumerate() {
        let at = Vec3::from(s.def.offset); // the parent's local frame
        if near_set.contains(&i) {
            if s.fx.is_none() {
                let path = format!("Spells\\Lab\\{}.vfx", s.def.vfx);
                vfx.ensure(
                    &path,
                    |p| {
                        use wrathplus_assets::LockRecover;
                        wa.chain.lock_recover().read_file(p)
                    },
                    &asset_server,
                );
                if let Some(fx) = vfx.get(&path).cloned() {
                    let root = commands
                        .spawn((Transform::from_translation(at), Visibility::default()))
                        .id();
                    spawn_own(&mut commands, root, &fx, true);
                    commands.entity(*prop).add_child(root);
                    s.fx = Some(root);
                }
            }
            let want = lights.contains(&i);
            match (want, s.light) {
                (true, None) => {
                    let c = s.def.color;
                    let light = commands
                        .spawn((
                            PointLight {
                                intensity: s.def.intensity,
                                color: Color::srgb(c[0], c[1], c[2]),
                                range: s.def.range,
                                shadows_enabled: false,
                                ..default()
                            },
                            // The same light for the M2 shader (characters, NPCs), which reads only `WorldPointLight`s.
                            WorldPointLight { color: m2_color(c), intensity: m2_intensity(), range: s.def.range },
                            Transform::from_translation(at + Vec3::Y * 0.15),
                            FlameLight {
                                base: s.def.intensity,
                                flicker: s.def.flicker,
                                phase: i as f32 * 1.7,
                                night_only: s.def.night_only,
                                color: c,
                                range: s.def.range,
                            },
                        ))
                        .id();
                    commands.entity(*prop).add_child(light);
                    s.light = Some(light);
                }
                (false, Some(l)) => {
                    commands.entity(l).despawn();
                    s.light = None;
                }
                _ => {}
            }
        } else {
            for e in [s.fx.take(), s.light.take()].into_iter().flatten() {
                commands.entity(e).despawn();
            }
        }
    }
}

/// The M2 term's strength, authored units (`colour × k`, falling off as `1/(0.7d + 0.03d²)`; a carried torch is ~1.4; 4.5 gives the
/// crypt hero a warm torch-side rim without washing it white, 2026-11-30).
/// `WOW_FLAME_M2_K` overrides it for tuning.
fn m2_intensity() -> f32 {
    static K: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    let k = *K.get_or_init(|| std::env::var("WOW_FLAME_M2_K").ok().and_then(|v| v.parse().ok()).unwrap_or(4.5));
    // `WorldPointLight` stores `4π × authored`, the `PointLight` convention its packer undoes.
    4.0 * std::f32::consts::PI * k
}

fn m2_color(c: [f32; 3]) -> [f32; 3] {
    let l = Color::srgb(c[0], c[1], c[2]).to_linear();
    [l.red, l.green, l.blue]
}

/// Two beating sines: a candle's waver, not a strobe. The `WorldTuning::flames` multipliers apply every frame.
pub(super) fn flicker(
    time: Res<Time>,
    lighting: Option<Res<wrathplus_world::lighting::WowLighting>>,
    mut lights: Query<(&FlameLight, &mut PointLight, Option<&mut WorldPointLight>)>,
    painted: Option<Res<wrathplus_world::sky::PaintedSky>>,
    tuning: Option<Res<crate::tuning::WorldTuning>>,
) {
    let ft = crate::tuning::WorldTuning::get(&tuning).flames;
    let t = time.elapsed_secs();
    let rd = super::glow::rain_dark(painted.as_deref());
    let dark = lighting.map_or(1.0, |l| super::glow::night_factor(l.celestial_dir.y).powi(3).max(rd));
    for (f, mut l, m2) in &mut lights {
        let ts = t * ft.flicker_speed;
        let w = 0.6 * (ts * 9.0 + f.phase).sin() + 0.4 * (ts * 23.0 + f.phase * 2.3).sin();
        let gain = (1.0 + f.flicker * ft.flicker * 0.5 * w) * if f.night_only { dark } else { 1.0 };
        let c = [f.color[0] * ft.tint[0], f.color[1] * ft.tint[1], f.color[2] * ft.tint[2]];
        l.intensity = f.base * ft.intensity * gain;
        l.range = f.range * ft.range;
        l.color = Color::srgb(c[0], c[1], c[2]);
        if let Some(mut m2) = m2 {
            m2.intensity = m2_intensity() * ft.intensity * gain;
            m2.range = f.range * ft.range;
            m2.color = m2_color(c);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_nearest_lit_sockets_get_lights() {
        let mut near: Vec<(f32, usize, bool)> = (0..40).map(|i| (40.0 - i as f32, i, i != 39)).collect();
        let l = lit(&mut near);
        assert_eq!(l.len(), MAX_LIGHTS);
        assert!(!l.contains(&39), "a flame-only socket takes no light slot");
        assert!(l.contains(&38) && !l.contains(&0));
    }

    #[test]
    fn a_flame_def_reads_and_ignores_unknown_keys() {
        let d: FlameDef = serde_json::from_str(r#"{"vfx": "prop_flame", "offset": [0, 1.2, 0]}"#).unwrap();
        assert_eq!((d.intensity, d.range), (0.0, 12.0));
        assert!(serde_json::from_str::<FlameDef>(r#"{"vfx": "a", "colour": [1,1,1]}"#).is_ok());
    }
}
