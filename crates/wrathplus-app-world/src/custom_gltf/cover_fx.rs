//! Ground cover that reacts to the world (`WOW_COVER_FX=0` restores the old static, single-density cover exactly).
//!
//! * Merged cover meshes (`scatter::merge_cover`) get their tufts' root and height in UV_1 and the [`CoverMaterial`]:
//!   the standard material plus `cover_fx.wesl`'s vertex stage, which sways tips with the wind and bends tufts away from
//!   units within [`PUSH_RADIUS`] yd, scaled by height so roots stay planted. A unit that moved on leaves "ghost" slots
//!   behind it that spring back with a short damped wobble.
//! * The push state is one 16-slot uniform shared by every cover material ([`update_push`]).
//! * `WOW_COVER_DENSITY` (default 2) multiplies tufts near the camera ([`density`], used by `tree_lod`).

use bevy::pbr::{ExtendedMaterial, MaterialExtension};
use bevy::prelude::*;
use bevy::render::render_resource::{AsBindGroup, ShaderType};
use bevy::shader::ShaderRef;
use crate::app_core::session::Embodied;
use crate::net::NetEntity;
use wrathplus_protocol::EntityKind;
use wrathplus_world::view::WorldCamera;

pub(super) const PUSH_RADIUS: f32 = 1.8;
const SLOTS: usize = 16;
const GHOST_SLOTS: usize = 11;
const GHOST_LIFE: f32 = 1.3;
const GHOST_STEP: f32 = 1.1;
const MAX_UNITS: usize = 5;
const RANGE: f32 = 45.0;

/// `WOW_COVER_FX`: unset = on, `0` or `old` = the old cover exactly.
pub(super) fn enabled() -> bool {
    static M: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *M.get_or_init(|| !matches!(std::env::var("WOW_COVER_FX").as_deref(), Ok("0") | Ok("old")))
}

/// `WOW_COVER_FX=static`: the cover material and density, but no unit push uniform updates (measurement).
pub(super) fn push_on() -> bool {
    static M: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *M.get_or_init(|| enabled() && std::env::var("WOW_COVER_FX").as_deref() != Ok("static"))
}

/// Tufts near the camera per original tuft (1 = as before), `WOW_COVER_DENSITY`, default 2.
pub(super) fn density() -> f32 {
    static M: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *M.get_or_init(|| {
        if !enabled() {
            return 1.0;
        }
        std::env::var("WOW_COVER_DENSITY").ok().and_then(|v| v.parse::<f32>().ok()).unwrap_or(2.0).clamp(1.0, 6.0)
    })
}

/// `WOW_COVER_SHADOW=1`: the scatter cells cast tuft shadows, as they do with `WOW_COVER_FX=0` (`tree_lod`'s `CoverFade`
/// cells never do). A casting cell keeps the stock material (no sway, no contact shade): a `CoverMaterial` entity cast
/// nothing into the sun's shadow map, cause not found. Default off: every cell keeps sway and contact shade, none casts.
pub(super) fn shadow() -> bool {
    static M: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *M.get_or_init(|| std::env::var("WOW_COVER_SHADOW").as_deref() == Ok("1"))
}

/// `WOW_COVER_OFF=1`: no cover at all (measurement only).
pub(super) fn off() -> bool {
    static M: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *M.get_or_init(|| std::env::var("WOW_COVER_OFF").as_deref() == Ok("1"))
}

/// Pack a tuft's root (x, z in the merged mesh's space) and a vertex's height above it into UV_1.
pub(super) fn pack(root_x: f32, root_z: f32, height: f32) -> [f32; 2] {
    let q = |v: f32| ((v + 48.0) * 42.0).round().clamp(0.0, 4095.0);
    [q(root_x) * 4096.0 + q(root_z), height.max(0.0)]
}

pub(crate) type CoverMaterial = ExtendedMaterial<StandardMaterial, CoverExt>;

#[derive(ShaderType, Clone, Copy, Debug)]
pub(crate) struct CoverPush {
    pub units: [Vec4; SLOTS],
    pub params: Vec4,
}

impl Default for CoverPush {
    fn default() -> Self {
        // `params.x`: 1 wind on; 2 wind on and the linear HDR frame (the fragment decodes the field grass's vertex colours).
        let x = if wrathplus_world::modern_lighting::linear_frame() { 2.0 } else { 1.0 };
        Self { units: [Vec4::ZERO; SLOTS], params: Vec4::new(x, 0.045, PUSH_RADIUS, 0.0) }
    }
}

#[derive(Asset, AsBindGroup, TypePath, Clone, Default)]
pub(crate) struct CoverExt {
    #[uniform(100)]
    pub push: CoverPush,
}

impl MaterialExtension for CoverExt {
    fn vertex_shader() -> ShaderRef {
        "embedded://wrathplus_app_world/cover_fx.wesl".into()
    }
    fn fragment_shader() -> ShaderRef {
        "embedded://wrathplus_app_world/cover_fx.wesl".into() // the stock fragment plus the tuft-base contact shade
    }
    fn enable_prepass() -> bool {
        false
    }
    fn enable_shadows() -> bool {
        true // see `shadow()`: casting cells do not use this material at all
    }
}

struct Ghost {
    pos: Vec3,
    age: f32,
}

#[derive(Default)]
pub(super) struct PushState {
    last: bevy::platform::collections::HashMap<Entity, Vec3>,
    ghosts: std::collections::VecDeque<Ghost>,
    wrote: bool,
    sent: Option<CoverPush>,
}

/// Gather the units near the camera, advance the ghosts, and write the slots into every cover material.
pub(super) fn update_push(
    time: Res<Time>,
    mut st: Local<PushState>,
    cam: Query<&GlobalTransform, With<WorldCamera>>,
    units: Query<(Entity, &GlobalTransform, Option<&NetEntity>, Has<Embodied>), (Or<(With<NetEntity>, With<Embodied>)>, Without<ChildOf>)>,
    mut mats: ResMut<Assets<CoverMaterial>>,
) {
    let Ok(cam) = cam.single() else { return };
    let eye = cam.translation();
    let dt = time.delta_secs();
    let mut near: Vec<(f32, Entity, Vec3)> = units
        .iter()
        .filter(|(_, _, n, e)| *e || n.is_some_and(|n| matches!(n.kind, EntityKind::Player | EntityKind::Unit)))
        .map(|(e, t, _, own)| {
            let p = t.translation();
            // the own body first
            (if own { -1.0 } else { p.distance(eye) }, e, p)
        })
        .filter(|(d, ..)| *d < RANGE)
        .collect();
    near.sort_by(|a, b| a.0.total_cmp(&b.0));
    near.truncate(MAX_UNITS);
    let mut keep = bevy::platform::collections::HashMap::new();
    for (_, e, p) in &near {
        if let Some(prev) = st.last.get(e) {
            if prev.distance(*p) >= GHOST_STEP && prev.distance(*p) < 8.0 {
                st.ghosts.push_back(Ghost { pos: *p, age: 0.0 });
                keep.insert(*e, *p);
                continue;
            }
            keep.insert(*e, *prev);
            continue;
        }
        keep.insert(*e, *p);
    }
    // a ghost where each unit last stood still counts as the step marker: emitted above only on steps
    st.last = keep;
    for g in &mut st.ghosts {
        g.age += dt;
    }
    while st.ghosts.front().is_some_and(|g| g.age > GHOST_LIFE) {
        st.ghosts.pop_front();
    }
    while st.ghosts.len() > GHOST_SLOTS {
        st.ghosts.pop_front();
    }
    let mut push = CoverPush::default();
    let mut n = 0;
    for (_, _, p) in &near {
        if n < SLOTS - GHOST_SLOTS {
            push.units[n] = p.extend(-1.0);
            n += 1;
        }
    }
    for g in &st.ghosts {
        if n < SLOTS {
            push.units[n] = g.pos.extend(g.age);
            n += 1;
        }
    }
    push.params.w = n as f32;
    let frame_moved = st.sent.map_or(push.params.x > 1.5, |o| o.params.x != push.params.x);
    if n == 0 && !st.wrote && !frame_moved {
        return;
    }
    st.wrote = n > 0;
    // unchanged slots (nobody moving): leave the materials untouched, so nothing re-uploads
    if st.sent.is_some_and(|o| o.params == push.params && o.units == push.units) {
        return;
    }
    st.sent = Some(push);
    for (_, m) in mats.iter_mut() {
        m.extension.push = push;
    }
}

/// Field grass (`wrathplus_world::grass_field`, `WOW_GRASS=1`): every new sub-cell mesh gets one shared cover material
/// (white, matte, two-sided: the colour is in the vertices) and casts no shadow.
pub(super) fn dress_grass_field(
    mut commands: Commands,
    new: Query<Entity, Added<wrathplus_world::grass_field::GrassFieldCell>>,
    mut mats: ResMut<Assets<CoverMaterial>>,
    mut shared: Local<Option<Handle<CoverMaterial>>>,
) {
    if new.is_empty() {
        return;
    }
    let h = shared
        .get_or_insert_with(|| {
            mats.add(CoverMaterial {
                base: StandardMaterial {
                    base_color: Color::WHITE,
                    perceptual_roughness: 1.0,
                    reflectance: 0.0,
                    double_sided: false, // both faces drawn (no cull) but lit alike: the normals point up
                    cull_mode: None,
                    ..default()
                },
                extension: default(),
            })
        })
        .clone();
    for e in &new {
        commands.entity(e).insert((MeshMaterial3d(h.clone()), bevy::light::NotShadowCaster));
    }
}
