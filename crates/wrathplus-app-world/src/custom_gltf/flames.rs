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
//! Dusk lights (`WOW_DUSK_LIGHTS=0` switches all of this off for A/B): outdoor lamps ramp in over dusk ([`lamp_k`]), and a lit
//! socket beyond real-light reach (or past the 24-light cap) gets a far lamp: a [`FarLamp`] `WorldPointLight` that only the
//! shared light table sees (terrain pools, water streaks) plus two additive billboard cards (flame point + soft halo).
//!
//! Cost: a socket spawns its effect only within [`FLAME_RANGE`] yd of the camera (hysteresis [`FLAME_HOLD`]), and only the
//! [`MAX_LIGHTS`] nearest lit sockets carry a point light.

use std::sync::Arc;

use bevy::prelude::*;

use wrathplus_world::lighting::{FarLamp, WorldPointLight};
use wrathplus_world::view::WorldCamera;

use crate::entities::spell_fx::own_vfx::{spawn_own, OwnVfx};

const FLAME_RANGE: f32 = 60.0;
const FLAME_HOLD: f32 = 66.0;
// A crypt room (the cloister) holds ~27 sconces; 12 left most of a room unlit.
const MAX_LIGHTS: usize = 24;
/// Far lamps (table light + sprites): the nearest this many lit sockets past real-light reach, within [`FAR_MAX`] yd.
const MAX_FAR: usize = 96;
const FAR_MAX: f32 = 560.0;
/// Window lamps: separate pool from street lamps; fully off inside WINDOW_NEAR yd (the interior light is drawn for real there), full by +WINDOW_FADE.
pub(super) const WINDOW_NEAR: f32 = 44.0;
const WINDOW_FADE: f32 = 16.0;
const MAX_FAR_WINDOWS: usize = 64;

/// `WOW_DUSK_LIGHTS=0` restores the old lamp behaviour exactly (night-cubed ramp, no far lamps).
pub(super) fn dusk_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("WOW_DUSK_LIGHTS").as_deref() != Ok("0"))
}

/// Outdoor lamp strength 0..1: ramps in over dusk (about 1 by sun 17 deg, so fully on before dark), 0 by day; off after dawn.
pub(super) fn lamp_k(sun_y: f32, rain_dark: f32) -> f32 {
    let nf = super::glow::night_factor(sun_y);
    if !dusk_on() {
        return nf.powi(3).max(rain_dark);
    }
    let t = ((nf - 0.3) / 0.4).clamp(0.0, 1.0);
    (t * t * (3.0 - 2.0 * t)).max(rain_dark)
}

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
    /// A window lamp (generator: tools/prop_flames.py, home houses only): never a flame or a real light; only a far lamp that fades IN beyond
    /// the interior-light range ([`WINDOW_NEAR`]..+[`WINDOW_FADE`] yd), so up close the real interior light through real glass is all there is.
    #[serde(default)]
    pub window: bool,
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
    /// The far lamp (top-level entity at the flame's world spot) while this socket is lit past real-light reach.
    far: Option<Entity>,
}

/// On a far lamp entity: its socket (the lamp goes when the prop does) and its flicker phase.
#[derive(Component)]
pub(super) struct FarOf {
    socket: Entity,
    phase: f32,
    base: f32,
    flicker: f32,
    color: [f32; 3],
    /// The socket holds a real PointLight right now: the table light stays off (no double light), the cards stay.
    real: bool,
    window: bool,
}

/// The two billboard cards under a far lamp: 0 = flame point, 1 = soft halo.
#[derive(Component)]
pub(super) struct FarCard(u8);

#[derive(Resource)]
pub(super) struct FarAssets {
    quad: Handle<Mesh>,
    core: Handle<StandardMaterial>,
    halo: Handle<StandardMaterial>,
}

pub(super) fn init_far(
    mut commands: Commands,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut meshes: ResMut<Assets<Mesh>>,
) {
    use bevy::asset::RenderAssetUsages;
    use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
    const N: u32 = 64;
    let mut tex = |f: &dyn Fn(f32) -> f32| {
        let mut px = Vec::with_capacity((N * N * 4) as usize);
        for y in 0..N {
            for x in 0..N {
                let (dx, dy) = ((x as f32 + 0.5) / N as f32 * 2.0 - 1.0, (y as f32 + 0.5) / N as f32 * 2.0 - 1.0);
                let a = f((dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
                px.extend_from_slice(&[255, 255, 255, (a * 255.0) as u8]);
            }
        }
        images.add(Image::new(
            Extent3d { width: N, height: N, depth_or_array_layers: 1 },
            TextureDimension::D2,
            px,
            TextureFormat::Rgba8Unorm,
            RenderAssetUsages::default(),
        ))
    };
    let core_t = tex(&|r| (-r * r * 9.0).exp() * (1.0 - r).max(0.0).min(1.0).sqrt());
    let halo_t = tex(&|r| (1.0 - r).max(0.0).powf(2.6));
    let mut mat = |t: Handle<Image>| {
        materials.add(StandardMaterial {
            base_color: Color::linear_rgba(1.0, 0.5, 0.15, 0.0),
            base_color_texture: Some(t),
            unlit: true,
            alpha_mode: AlphaMode::Add,
            cull_mode: None,
            fog_enabled: false,
            ..default()
        })
    };
    let (core, halo) = (mat(core_t), mat(halo_t));
    commands.insert_resource(FarAssets { quad: meshes.add(Rectangle::new(1.0, 1.0)), core, halo });
}

impl FlameSocket {
    /// `outdoor`: on the layout's own open-air map; only then may the light fade with daylight (night_only), never in crypts.
    pub(super) fn new(def: &FlameDef, outdoor: bool) -> Self {
        let mut d = def.clone();
        // `LAB_CRYPT_WARM` (default on, `=0` off): one scheme for the crypt, warm torches as the key and the cold blue-white braziers a faint accent
        // (PS21: 160-320k lm of blue beside 32k lm of torch took the whole room cold). The blue flame itself stays; only its light is cut.
        static WARM_KEY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if d.vfx == "prop_flame_cold" && *WARM_KEY.get_or_init(|| std::env::var("LAB_CRYPT_WARM").as_deref() != Ok("0")) {
            d.intensity *= 0.18;
            d.range *= 0.8;
        }
        // shortcut: outdoor lanterns/braziers/lamps are all < 40k lm (lantern post and lamp 36k: they lit the ground by day too); replace with the layout flag once layout.json carries it.
        // Dusk lights: every lit outdoor socket is a lamp (the 90k lantern post was always lit by day under the 40k test).
        d.night_only = outdoor && (d.night_only || (d.intensity > 0.0 && (dusk_on() || d.intensity < 40_000.0)));  // a def can ask for night_only itself (intensity 0: a candle)
        Self { def: Arc::new(d), fx: None, light: None, far: None }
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
    (lighting, painted, far_assets, mut far_lamps, alive): (
        Option<Res<wrathplus_world::lighting::WowLighting>>,
        Option<Res<wrathplus_world::sky::PaintedSky>>,
        Option<Res<FarAssets>>,
        Query<(Entity, &mut FarOf)>,
        Query<Entity, With<FlameSocket>>,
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
        if d < reach && !s.def.window {
            near.push((d, i, s.def.intensity > 0.0));
        }
    }
    let lights = lit(&mut near);
    // Far lamps: lit sockets that hold no real light, nearest first, while the lamps are (becoming) on.
    let lamp = lighting.as_ref().map_or(0.0, |l| lamp_k(l.celestial_dir.y, super::glow::rain_dark_lamps(painted.as_deref())));
    // Window glow follows the sun only: a rain deck lights street lanterns, never windows.
    let lamp_windows = lighting.as_ref().map_or(0.0, |l| lamp_k(l.celestial_dir.y, super::glow::rain_dark(painted.as_deref())));
    let mut far_set = std::collections::HashSet::new();
    if dusk_on() && lamp > 0.01 && far_assets.is_some() {
        let mut cand: Vec<(f32, usize)> = all
            .iter()
            .enumerate()
            .filter(|(_, (_, _, s))| s.def.night_only && s.def.intensity > 0.0 && !s.def.window)
            .map(|(i, (_, gt, _))| (gt.translation().distance(eye), i))
            .filter(|(d, _)| *d < FAR_MAX)
            .collect();
        cand.sort_by(|a, b| a.0.total_cmp(&b.0));
        far_set.extend(cand.into_iter().take(MAX_FAR).map(|c| c.1));
        let mut wc: Vec<(f32, usize)> = all
            .iter()
            .enumerate()
            .filter(|(_, (_, _, s))| s.def.window && s.def.night_only && lamp_windows > 0.01)
            .map(|(i, (_, gt, _))| (gt.translation().distance(eye), i))
            .filter(|(d, _)| *d > WINDOW_NEAR - 4.0 && *d < FAR_MAX)
            .collect();
        wc.sort_by(|a, b| a.0.total_cmp(&b.0));
        far_set.extend(wc.into_iter().take(MAX_FAR_WINDOWS).map(|c| c.1));
    }
    if std::env::var_os("WOW_DUSK_DEBUG").is_some() {
        let el = lighting.as_ref().map_or(f32::NAN, |l| l.celestial_dir.y.asin().to_degrees());
        let nn = all.iter().filter(|(_, _, s)| s.def.night_only).count();
        let dmin = all.iter().map(|(_, g, _)| g.translation().distance(eye)).fold(f32::MAX, f32::min);
        info!("dusk-lights: assets {} night_only {nn} dmin {dmin:.0} eye {eye:?} sun el {el:.1} lamp {lamp:.2} sockets {} lit-near {} far {} existing {}", far_assets.is_some(), all.len(), lights.len(), far_set.len(), far_lamps.iter().count());
    }
    for (e, f) in far_lamps.iter() {
        if alive.get(f.socket).is_err() {
            commands.entity(e).despawn();
        }
    }
    let near_set: std::collections::HashSet<usize> = near.iter().map(|n| n.1).collect();
    for (i, (prop, gt, s)) in all.iter_mut().enumerate() {
        let at = Vec3::from(s.def.offset); // the parent's local frame
        match (far_set.contains(&i), s.far) {
            (true, None) => {
                if let Some(fa) = far_assets.as_ref() {
                    let world = gt.affine().transform_point3(at + Vec3::Y * 0.15);
                    let c = s.def.color;
                    let card = |k: u8| {
                        (
                            FarCard(k),
                            Mesh3d(fa.quad.clone()),
                            MeshMaterial3d(if k == 0 { fa.core.clone() } else { fa.halo.clone() }),
                            Transform::default(),
                            bevy::light::NotShadowCaster,
                        )
                    };
                    let id = commands
                        .spawn((
                            Transform::from_translation(world),
                            Visibility::default(),
                            FarLamp,
                            WorldPointLight { color: m2_color(c), intensity: 0.0, range: s.def.range },
                            FarOf { socket: *prop, phase: i as f32 * 1.7, base: s.def.intensity, flicker: s.def.flicker, color: c, real: false, window: s.def.window },
                        ))
                        .with_children(|p| {
                            p.spawn(card(0));
                            p.spawn(card(1));
                        })
                        .id();
                    s.far = Some(id);
                }
            }
            (false, Some(e)) => {
                commands.entity(e).despawn();
                s.far = None;
            }
            _ => {}
        }
        if let Some(fe) = s.far {
            if let Ok((_, mut f)) = far_lamps.get_mut(fe) {
                f.real = lights.contains(&i) && near_set.contains(&i);
            }
        }
        // A candle with no light of its own (intensity 0, night_only: a building's candle, lit by interior.rs) burns at dusk and night only.
        let candle_out = s.def.night_only && s.def.intensity <= 0.0 && lamp < 0.01;
        if candle_out {
            if let Some(fx) = s.fx.take() {
                commands.entity(fx).despawn();
            }
        }
        if near_set.contains(&i) {
            if s.fx.is_none() && !candle_out {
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
                                shadow_maps_enabled: false,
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

pub(super) fn lamp_shadow_count() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("WOW_LAMP_SHADOWS").ok().and_then(|v| v.parse().ok()).unwrap_or(2))
}

/// A lamp that is lit right now (a night-only lamp by day casts nothing, so it should not spend a shadow slot).
fn gain_lit(f: &FlameLight, dark: f32) -> bool {
    !f.night_only || dark > 0.05
}

/// Two beating sines: a candle's waver, not a strobe. The `WorldTuning::flames` multipliers apply every frame.
pub(super) fn flicker(
    time: Res<Time>,
    lighting: Option<Res<wrathplus_world::lighting::WowLighting>>,
    mut lights: Query<(&FlameLight, &GlobalTransform, &mut PointLight, Option<&mut WorldPointLight>)>,
    camera: Query<&GlobalTransform, With<WorldCamera>>,
    painted: Option<Res<wrathplus_world::sky::PaintedSky>>,
    tuning: Option<Res<crate::tuning::WorldTuning>>,
) {
    let ft = crate::tuning::WorldTuning::get(&tuning).flames;
    let t = time.elapsed_secs();
    let rd = super::glow::rain_dark_lamps(painted.as_deref());
    let dark = lighting.map_or(1.0, |l| lamp_k(l.celestial_dir.y, rd));
    // Real shadows and PCSS softness for the few lamps nearest the camera (a cube map each, six passes): the rest stay
    // shadowless. `WOW_LAMP_SHADOWS=<n>` sets how many (default 2, 0 none); `WOW_SOFT_SHADOWS=0` makes them hard.
    let eye = camera.single().map(|c| c.translation()).ok();
    let mut dists: Vec<f32> = match eye {
        Some(e) if lamp_shadow_count() > 0 => lights.iter().map(|l| l.1.translation().distance(e)).collect(),
        _ => Vec::new(),
    };
    dists.sort_by(|a, b| a.total_cmp(b));
    let shadow_within = dists.get(lamp_shadow_count().saturating_sub(1)).copied().unwrap_or(-1.0);
    let soft = wrathplus_world::modern_shadows::soft_sun_size().is_some();
    for (f, gt, mut l, m2) in &mut lights {
        let casts = eye.is_some_and(|e| gt.translation().distance(e) <= shadow_within) && gain_lit(f, dark);
        if l.shadow_maps_enabled != casts {
            l.shadow_maps_enabled = casts;
        }
        if l.soft_shadows_enabled != soft {
            l.soft_shadows_enabled = soft;
            l.radius = 0.12;
        }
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

/// Every frame: far lamps flicker, face their cards to the camera and size them so a lamp reads as a point (core, a few px)
/// with a soft halo (a warm bloom on what stands near it) at 150-500 yd. Cards fade out inside 70 yd where the real flame
/// effect takes over.
pub(super) fn animate_far(
    time: Res<Time>,
    lighting: Option<Res<wrathplus_world::lighting::WowLighting>>,
    painted: Option<Res<wrathplus_world::sky::PaintedSky>>,
    tuning: Option<Res<crate::tuning::WorldTuning>>,
    assets: Option<Res<FarAssets>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    camera: Query<&GlobalTransform, With<WorldCamera>>,
    mut lamps: Query<(&GlobalTransform, &FarOf, &mut WorldPointLight)>,
    mut cards: Query<(&FarCard, &ChildOf, &mut Transform, &mut Visibility)>,
) {
    let (Some(l), Some(fa), Ok(cam)) = (lighting, assets, camera.single()) else { return };
    let ft = crate::tuning::WorldTuning::get(&tuning).flames;
    let lamp = lamp_k(l.celestial_dir.y, super::glow::rain_dark_lamps(painted.as_deref()));
    let lamp_win = lamp_k(l.celestial_dir.y, super::glow::rain_dark(painted.as_deref()));
    if let Some(mut m) = materials.get_mut(&fa.core) {
        m.base_color = Color::linear_rgba(2.6, 1.5, 0.6, lamp.min(1.0));
    }
    if let Some(mut m) = materials.get_mut(&fa.halo) {
        m.base_color = Color::linear_rgba(1.0, 0.45, 0.12, 0.55 * lamp.min(1.0));
    }
    let (eye, t) = (cam.translation(), time.elapsed_secs() * ft.flicker_speed);
    for (gt, f, mut wl) in &mut lamps {
        let w = 0.6 * (t * 9.0 + f.phase).sin() + 0.4 * (t * 23.0 + f.phase * 2.3).sin();
        let gain = (1.0 + f.flicker * ft.flicker * 0.5 * w) * if f.window { lamp_win } else { lamp };
        let win = if f.window { ((eye.distance(gt.translation()) - WINDOW_NEAR) / WINDOW_FADE).clamp(0.0, 1.0) } else { 1.0 };
        wl.intensity = if f.real { 0.0 } else { m2_intensity() * ft.intensity * gain * win * if f.window { 0.7 } else { 1.0 } };
        wl.color = m2_color([f.color[0] * ft.tint[0], f.color[1] * ft.tint[1], f.color[2] * ft.tint[2]]);
        let _ = (gt, f.base);
    }
    for (card, parent, mut tf, mut vis) in &mut cards {
        let Ok((gt, f, _)) = lamps.get(parent.parent()) else { continue };
        let p = gt.translation();
        let d = eye.distance(p).max(1.0);
        let near = ((d - 45.0) / 25.0).clamp(0.0, 1.0);
        let w = 0.6 * (t * 9.0 + f.phase).sin() + 0.4 * (t * 23.0 + f.phase * 2.3).sin();
        let win = if f.window { ((d - WINDOW_NEAR) / WINDOW_FADE).clamp(0.0, 1.0) } else { 1.0 };
        // A window lamp is sized to a window (1.2 x 1.7 yd): a small warm point and a modest bloom, nothing at all inside WINDOW_NEAR.
        let size = if f.window {
            if card.0 == 0 { (d * 0.0055).clamp(0.5, 2.0) } else { (d * 0.016).clamp(1.6, 6.0) }
        } else if card.0 == 0 {
            (d * 0.0045).max(0.3)
        } else {
            (d * 0.02).clamp(0.9, 9.0)
        };
        // The flame point hands over to the real flame effect inside 45-70 yd; the soft halo never goes (a lantern stays lit at 3 yd).
        let fade = if f.window { win } else if card.0 == 0 { near } else { 0.45 + 0.55 * near };
        let wk = if f.window { (lamp_win / lamp.max(1e-3)).min(1.0) } else { 1.0 }; // a rain deck lights lanterns, not windows
        let s = size * fade * wk * (1.0 + 0.06 * f.flicker * w);
        // A collapsed quad still runs the vertex shader with a singular normal matrix.
        if s <= 0.0 {
            vis.set_if_neq(Visibility::Hidden);
            continue;
        }
        vis.set_if_neq(Visibility::Inherited);
        *tf = Transform::from_translation(Vec3::ZERO)
            .looking_at(eye - p, Vec3::Y)
            .with_scale(Vec3::splat(s));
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
