//! `WOW_CAPTURE=studio`: the lab's model studio and location camera, server-less and headless.
//!
//! `WOW_STUDIO=<spec.json>` names a spec written by `scripts/studio.py` in the lab repo: one subject (a creature by display
//! id, a placed prop or model file, a player body, a rider on a mount) or none (a location), and a list of shots. The
//! subject is spawned through the game's own paths (the unit pipeline `net::apply` feeds, [`SpawnProp`]), so it is dressed,
//! lit and animated by the same code as in the game. One process renders every shot of a sheet.
//!
//! Stage mode (a subject): a grey lit ground disc, a 2 yd height pole, and a backdrop sphere (`bg: grey`; `bg: sky` leaves
//! the map's sky); the stage sits where the map has no terrain. A shot's camera is framed from the subject's measured
//! world bounds ([`measure`]): `az`/`el` degrees around it (0 = in front), `zoom` 1 = it fills the frame. A shot's `clip`
//! and `frac` hold every glTF follower on that clip at that fraction of its length ([`StudioPose`]).
//!
//! World mode (`world: true`, `scripts/studio.sh place`): no stage; a shot gives `eye` and `look` in raw WoW coordinates.
//!
//! Output: `<file>` per shot, then `<first file's dir>/studio.json` with the measured bounds and the clips the follower has.

use std::path::Path;

use bevy::camera::primitives::Aabb;
use bevy::light::NotShadowCaster;
use bevy::mesh::skinning::SkinnedMesh;
use bevy::prelude::*;
use bevy::render::view::screenshot::{save_to_disk, Capturing};
use serde::Deserialize;
use wrathplus_assets::coords::wow_to_bevy;
use wrathplus_protocol::types::Field;
use wrathplus_world::view::WorldCamera;

use super::scenarios::Scenario;
use wrathplus_app_world::custom_gltf::{SpawnProp, StudioPose};

fn d_scale() -> f32 {
    1.0
}
fn d_minute() -> u32 {
    720
}
fn d_settle() -> u32 {
    8
}
fn d_eye_h() -> f32 {
    1.8
}
fn d_radius() -> f32 {
    40.0
}
fn d_light() -> String {
    "neutral".into()
}
fn d_bg() -> String {
    "grey".into()
}
fn d_stage() -> [f32; 3] {
    // Raw WoW coordinates in the map's far south-west corner, where no tile streams: the stage is the only ground.
    [-15000.0, -15000.0, 300.0]
}

#[derive(Deserialize, Clone)]
pub(crate) struct Spec {
    pub map: u32,
    #[serde(default = "d_stage")]
    pub stage: [f32; 3],
    #[serde(default = "d_minute")]
    pub minute: u32,
    #[serde(default = "d_bg")]
    pub bg: String,
    /// `neutral` (flat white-ish sun and ambient, the stage default) or `clock` (the map's own light at `minute`).
    #[serde(default = "d_light")]
    pub light: String,
    #[serde(default)]
    pub lantern: bool,
    /// Item templates the unit path would ask the server for: [entry, display, inventory type, class, subclass, sheath, material].
    #[serde(default)]
    pub templates: Vec<[u32; 7]>,
    #[serde(default)]
    pub world: bool,
    /// World mode: the point (raw WoW x, y) the camera stands on at ground + `eye_h`; shots turn on the spot by `compass`.
    #[serde(default)]
    pub at: Option<[f32; 2]>,
    #[serde(default = "d_eye_h")]
    pub eye_h: f32,
    /// How far ahead (yd) a compass shot looks.
    #[serde(default = "d_radius")]
    pub radius: f32,
    /// Ground height override (raw z) when the ray down from above would land on a roof.
    #[serde(default)]
    pub ground_z: Option<f32>,
    #[serde(default = "d_settle")]
    pub settle: u32,
    #[serde(default)]
    pub subject: Option<Subject>,
    pub shots: Vec<Shot>,
}

#[derive(Deserialize, Clone)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub(crate) enum Subject {
    /// A creature by `CreatureDisplayInfo` id.
    Creature {
        display: u32,
        #[serde(default = "d_scale")]
        scale: f32,
        /// Held item entries: main hand, off hand, ranged (0 = empty).
        #[serde(default)]
        held: [u32; 3],
        #[serde(default)]
        drawn: bool,
        #[serde(default)]
        mount: u32,
    },
    /// A player body (the unit path `net::apply` feeds for another player): race, sex, class, look bytes, worn items by
    /// equipment slot, an optional mount display, weapons drawn or not. `display` is the race's native display.
    Player {
        display: u32,
        race: u32,
        sex: u32,
        #[serde(default)]
        class: u32,
        /// skin, face, hair style, hair colour, facial hair.
        #[serde(default)]
        look: [u32; 5],
        /// (equipment slot 0..18, item entry).
        #[serde(default)]
        items: Vec<(u32, u32)>,
        /// (equipment slot, permanent `SpellItemEnchantment` id): the visible-item enchant field, as another player's weapon glow.
        #[serde(default)]
        enchants: Vec<(u32, u32)>,
        #[serde(default)]
        mount: u32,
        #[serde(default)]
        drawn: bool,
        /// `UNIT_NPC_EMOTESTATE` (a looping state emote), for a held arm pose in a fit sheet; 0 = none.
        #[serde(default)]
        emote: u32,
        /// Weapons held by a creature display (main hand, off hand, ranged item entries); a creature may hold gear too.
        #[serde(default = "d_scale")]
        scale: f32,
    },
    /// A glTF under the models root (`gen/props/barrel.glb`) placed as a layout prop.
    Prop {
        model: String,
        #[serde(default = "d_scale")]
        scale: f32,
        #[serde(default)]
        prop_kind: String,
        #[serde(default)]
        radius: f32,
    },
}

#[derive(Deserialize, Clone, Default)]
pub(crate) struct Shot {
    pub file: String,
    #[serde(default)]
    pub eye: Option<[f32; 3]>,
    #[serde(default)]
    pub look: Option<[f32; 3]>,
    #[serde(default)]
    pub az: f32,
    #[serde(default)]
    pub el: f32,
    #[serde(default = "d_scale")]
    pub zoom: f32,
    /// Compass degrees for a world shot: 0 north (+x), 90 east (-y).
    #[serde(default)]
    pub compass: Option<f32>,
    /// Pitch (degrees up) of a compass shot.
    #[serde(default)]
    pub pitch: f32,
    /// Candidate clip names, first the file has wins.
    #[serde(default)]
    pub clip: Vec<String>,
    #[serde(default)]
    pub frac: f32,
    /// Aim the camera at this fraction (0 feet, 1 head top) of the subject's bounds height instead of its centre
    /// (a head or shoulder close-up: raise `zoom` to fill the frame with the part).
    #[serde(default)]
    pub aim_y: Option<f32>,
    /// Aim sideways (bounds half-widths, along the camera's right) for a one-shoulder close-up.
    #[serde(default)]
    pub aim_x: f32,
    /// A reference height (half the bounds height) and bounding radius to frame by instead of the live bounds, so a
    /// raised-arm pose is framed like the Stand pose (tools/fit_sheets.py measures them from a Stand run).
    #[serde(default)]
    pub ref_half_y: Option<f32>,
    #[serde(default)]
    pub ref_radius: Option<f32>,
    /// Frames to wait before the shot (default: the spec's `settle`).
    #[serde(default)]
    pub wait: Option<u32>,
}

#[derive(Resource)]
pub(crate) struct StudioSpec(pub Spec);

/// Everything the studio spawned that is not the subject.
#[derive(Component)]
struct StudioStage;

#[derive(Component)]
struct StudioPole;

#[derive(Clone, Copy)]
enum Phase {
    Spawn,
    /// Waiting for the subject to load and its bounds to hold still.
    Load { frames: u32, still: u32 },
    /// Frames left before shot `i` is taken.
    Settle { i: usize, left: u32 },
    Saving { i: usize, frames: u32 },
    Done(u32),
}

#[derive(Resource)]
pub(crate) struct StudioRun {
    phase: Phase,
    center: Vec3,
    radius: f32,
    half: Vec3,
    last: (Vec3, f32),
    t0: std::time::Instant,
    failed: u32,
    spawn_wait: u32,
    /// Every entity that existed before the subject spawned (see `measure`).
    pre: std::collections::HashSet<Entity>,
    ground: Option<f32>,
    /// (file, clip held) per shot taken.
    log: Vec<(String, Option<String>)>,
}

pub(crate) fn scenario(app: &mut App) -> Scenario {
    let path = std::env::var("WOW_STUDIO").unwrap_or_else(|_| {
        eprintln!("WOW_CAPTURE=studio needs WOW_STUDIO=<spec.json> (scripts/studio.sh writes it)");
        std::process::exit(2);
    });
    let spec: Spec = std::fs::read_to_string(&path)
        .map_err(|e| e.to_string())
        .and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string()))
        .unwrap_or_else(|e| {
            eprintln!("WOW_STUDIO {path}: {e}");
            std::process::exit(2);
        });
    if spec.shots.is_empty() {
        eprintln!("WOW_STUDIO {path}: no shots");
        std::process::exit(2);
    }
    let stage = spec.stage;
    let neutral = spec.light == "neutral" && !spec.world;
    let s = Scenario {
        name: "studio",
        map: Some(spec.map),
        eye: [stage[0] + 5.0, stage[1], stage[2] + 2.0],
        look: stage,
        minute: spec.minute,
        ui: None,
    };
    app.insert_resource(StudioSpec(spec)).insert_resource(StudioRun {
        phase: Phase::Spawn,
        center: Vec3::ZERO,
        radius: 1.0,
        half: Vec3::ONE,
        last: (Vec3::ZERO, 0.0),
        t0: std::time::Instant::now(),
        failed: 0,
        spawn_wait: 0,
        pre: Default::default(),
        ground: None,
        log: Vec::new(),
    });
    app.add_systems(Update, drive.in_set(wrathplus_world::schedule::WorldStage::Present));
    app.add_systems(Update, seed_templates);
    app.add_systems(Update, fit_probe);
    if neutral {
        std::env::set_var("WOW_STUDIO_NEUTRAL", "1");
        app.add_systems(
            Update,
            neutral_light
                .after(wrathplus_world::lighting::LightingResolveSet)
                .before(wrathplus_world::lighting::LightingConsumeSet),
        );
    }
    s
}

/// The neutral stage light: a plain white sun from above-left of the camera's front view and a mid-grey ambient, over the map's
/// own light of the stage's empty corner.
fn neutral_light(mut l: ResMut<wrathplus_world::lighting::WowLighting>) {
    l.ambient = [0.55, 0.55, 0.55];
    l.diffuse = [0.95, 0.95, 0.92];
    l.sun_dir = Vec3::new(-0.35, -0.8, 0.5).normalize();
    l.fog_start = 5000.0;
    l.fog_end = 6000.0;
}

/// A skinned mesh's pose bounds come from its joints (the mesh entity's own transform means nothing to a skin), padded
/// for the flesh around them; a rigid mesh's from its box corners.
const JOINT_PAD: f32 = 0.14;

/// World bounds of every mesh near the stage that is not stage furniture: (centre, half extents, mesh count).
fn measure(
    at: Vec3,
    boxes: &Query<(Entity, &Aabb, &GlobalTransform, &InheritedVisibility), (Without<StudioStage>, Without<SkinnedMesh>)>,
    skins: &Query<(Entity, &SkinnedMesh, &InheritedVisibility)>,
    globals: &Query<&GlobalTransform>,
    pre: &std::collections::HashSet<Entity>,
) -> Option<(Vec3, Vec3, usize)> {
    let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
    let mut n = 0;
    let mut add = |p: Vec3, pad: f32| {
        lo = lo.min(p - Vec3::splat(pad));
        hi = hi.max(p + Vec3::splat(pad));
    };
    for (ent, aabb, gt, vis) in boxes {
        if pre.contains(&ent) {
            continue; // the sky, sun and moon quads, clouds and the stage existed before the subject did
        }
        if std::env::var_os("WOW_STUDIO_DEBUG").is_some() && gt.translation().distance(at) <= 40.0 {
            info!("studio: box {:?} at {:?} half {:?} scale {:?} visible {}", ent, gt.translation(), aabb.half_extents, gt.to_scale_rotation_translation().0, vis.get());
        }
        let p = gt.translation();
        // Only what stands on the stage: not the sky dome, sun and moon quads and cloud cards that ride the camera.
        let d = p - at;
        if !vis.get() || d.x.abs() > 14.0 || d.z.abs() > 14.0 || d.y < -1.5 || d.y > 10.0 {
            continue;
        }
        let (c, h) = (Vec3::from(aabb.center), Vec3::from(aabb.half_extents));
        // The sky dome, clouds and ground haze follow the camera and are huge: not the subject.
        if (h * gt.to_scale_rotation_translation().0).max_element() > 60.0 {
            continue;
        }
        for i in 0..8u32 {
            let s = Vec3::new(
                if i & 1 == 0 { -1.0 } else { 1.0 },
                if i & 2 == 0 { -1.0 } else { 1.0 },
                if i & 4 == 0 { -1.0 } else { 1.0 },
            );
            add(gt.transform_point(c + h * s), 0.0);
        }
        n += 1;
    }
    for (ent, skin, vis) in skins {
        if !vis.get() || pre.contains(&ent) {
            continue;
        }
        let mut any = false;
        for j in &skin.joints {
            if let Ok(g) = globals.get(*j) {
                let d = g.translation() - at;
                if d.x.abs() <= 14.0 && d.z.abs() <= 14.0 && d.y > -1.5 && d.y < 10.0 {
                    add(g.translation(), JOINT_PAD);
                    any = true;
                }
            }
        }
        n += usize::from(any);
    }
    (n > 0).then(|| ((lo + hi) * 0.5, (hi - lo) * 0.5, n))
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn drive(
    mut commands: Commands,
    spec: Res<StudioSpec>,
    mut run: ResMut<StudioRun>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut mats: ResMut<Assets<StandardMaterial>>,
    mut pose: ResMut<StudioPose>,
    mut clock: ResMut<Time<Virtual>>,
    mut exit: MessageWriter<AppExit>,
    capturing: Query<(), With<Capturing>>,
    mut cam: Query<(&mut Transform, &Projection), With<WorldCamera>>,
    boxes: Query<(Entity, &Aabb, &GlobalTransform, &InheritedVisibility), (Without<StudioStage>, Without<SkinnedMesh>)>,
    skins: Query<(Entity, &SkinnedMesh, &InheritedVisibility)>,
    globals: Query<&GlobalTransform>,
    all: Query<Entity>,
    spatial: avian3d::prelude::SpatialQuery,
    mut pole: Query<&mut Transform, (With<StudioPole>, Without<WorldCamera>)>,
) {
    let spec = &spec.0;
    let at = wow_to_bevy(spec.stage);
    // Studio has no clock of its own to hold: it runs on the frozen per-frame step, unpaused from the first frame.
    if clock.is_paused() {
        clock.unpause();
    }
    match run.phase {
        Phase::Spawn => {
            // The layout resource the prop spawner needs is read in the first frames.
            if run.spawn_wait < 30 {
                run.spawn_wait += 1;
                return;
            }
            run.pre = all.iter().collect();
            if spec.world {
                run.phase = Phase::Load { frames: 0, still: 0 };
                return;
            }
            // Ground disc: lit, receives the sun's shadow.
            let ground = meshes.add(Cylinder::new(9.0, 0.2));
            let grey = mats.add(StandardMaterial {
                base_color: Color::srgb(0.42, 0.42, 0.44),
                perceptual_roughness: 0.95,
                ..default()
            });
            commands.spawn((
                StudioStage,
                Mesh3d(ground),
                MeshMaterial3d(grey),
                Transform::from_translation(at - Vec3::Y * 0.1),
            ));
            if spec.bg == "grey" {
                let dome = meshes.add(Sphere::new(120.0));
                let m = mats.add(StandardMaterial {
                    base_color: Color::srgb(0.62, 0.63, 0.65),
                    unlit: true,
                    cull_mode: Some(bevy::render::render_resource::Face::Front),
                    fog_enabled: false,
                    ..default()
                });
                commands.spawn((
                    StudioStage,
                    NotShadowCaster,
                    Mesh3d(dome),
                    MeshMaterial3d(m),
                    Transform::from_translation(at),
                ));
            }
            // The 2 yd pole: four 0.5 yd bands, alternating red and white, unlit so it reads in any light.
            let band = meshes.add(Cuboid::new(0.07, 0.5, 0.07));
            let red = mats.add(StandardMaterial {
                base_color: Color::srgb(0.9, 0.1, 0.1),
                unlit: true,
                fog_enabled: false,
                ..default()
            });
            let white = mats.add(StandardMaterial {
                base_color: Color::srgb(0.95, 0.95, 0.95),
                unlit: true,
                fog_enabled: false,
                ..default()
            });
            commands
                .spawn((StudioStage, StudioPole, Transform::from_translation(at + Vec3::new(1.5, 0.0, 0.0)), Visibility::default()))
                .with_children(|p| {
                    for i in 0..4 {
                        p.spawn((
                            StudioStage,
                            NotShadowCaster,
                            Mesh3d(band.clone()),
                            MeshMaterial3d(if i % 2 == 0 { red.clone() } else { white.clone() }),
                            Transform::from_translation(Vec3::new(0.0, 0.25 + 0.5 * i as f32, 0.0)),
                        ));
                    }
                });
            if spec.lantern {
                commands.spawn((
                    StudioStage,
                    PointLight {
                        color: Color::srgb(1.0, 0.72, 0.4),
                        intensity: 400_000.0,
                        range: 14.0,
                        shadow_maps_enabled: true,
                        ..default()
                    },
                    Transform::from_translation(at + Vec3::new(1.6, 1.6, 1.4)),
                ));
            }
            match &spec.subject {
                Some(Subject::Creature { display, scale, held, drawn, mount }) => {
                    use wrathplus_protocol::types::ObjectFields;
                    let mut slots = vec![
                        (Field::UnitHealth, 0, 100),
                        (Field::UnitMaxHealth, 0, 100),
                        (Field::UnitLevel, 0, 60),
                        (Field::UnitFactionTemplate, 0, 35),
                        (Field::UnitBytes2, 0, u32::from(*drawn)),
                    ];
                    for (i, h) in held.iter().enumerate() {
                        if *h != 0 {
                            slots.push((Field::UnitVirtualItemSlotId, i as u16, *h));
                        }
                    }
                    if *mount != 0 {
                        slots.push((Field::UnitMountDisplayId, 0, *mount));
                    }
                    commands.spawn((
                        crate::net::Guid((0xF130u64 << 48) | 0xFC0FEE),
                        crate::net::NetEntity {
                            kind: wrathplus_protocol::EntityKind::Unit,
                            display_id: Some(*display),
                            scale: *scale,
                        },
                        crate::app_core::session::ObjectStore(ObjectFields::from_field_slots(&slots)),
                        Transform::from_translation(at),
                        Visibility::default(),
                    ));
                }
                Some(Subject::Player { display, race, sex, class, look, items, enchants, mount, drawn, emote, scale }) => {
                    use wrathplus_protocol::types::ObjectFields;
                    let mut slots = vec![
                        (Field::UnitHealth, 0, 100),
                        (Field::UnitMaxHealth, 0, 100),
                        (Field::UnitLevel, 0, 60),
                        (Field::UnitFactionTemplate, 0, 1),
                        (Field::UnitBytes0, 0, race | (class << 8) | (sex << 16)),
                        (Field::UnitDisplayId, 0, *display),
                        (Field::UnitNativeDisplayId, 0, *display),
                        (Field::PlayerBytes, 0, look[0] | (look[1] << 8) | (look[2] << 16) | (look[3] << 24)),
                        (Field::PlayerBytes2, 0, look[4]),
                        (Field::UnitBytes2, 0, u32::from(*drawn)),
                    ];
                    for (slot, entry) in items {
                        slots.push((Field::PlayerVisibleItems, 2 * *slot as u16, *entry));
                    }
                    for (slot, ench) in enchants {
                        slots.push((Field::PlayerVisibleItems, 2 * *slot as u16 + 1, *ench));
                    }
                    if *mount != 0 {
                        slots.push((Field::UnitMountDisplayId, 0, *mount));
                    }
                    if *emote != 0 {
                        slots.push((Field::UnitNpcEmotestate, 0, *emote));
                    }
                    commands.spawn((
                        crate::net::Guid(0x4D_0001),
                        crate::net::NetEntity {
                            kind: wrathplus_protocol::EntityKind::Player,
                            display_id: Some(*display),
                            scale: *scale,
                        },
                        crate::app_core::session::ObjectStore(ObjectFields::from_field_slots(&slots)),
                        Transform::from_translation(at),
                        Visibility::default(),
                    ));
                }
                Some(Subject::Prop { model, scale, prop_kind, radius }) => {
                    commands.queue(SpawnProp(serde_json::json!({
                        "model": model,
                        "pos": spec.stage,
                        "yaw": 0.0,
                        "scale": scale,
                        "kind": prop_kind,
                        "radius": radius,
                        "map": spec.map,
                    })));
                }
                None => {}
            }
            run.phase = Phase::Load { frames: 0, still: 0 };
        }
        Phase::Load { frames, still } => {
            if spec.world {
                // A location: terrain, props and sky stream in around the camera. Hold it high over the point until the
                // ground answers a ray, then settle there.
                let Some(p) = spec.at else {
                    error!("studio: a world run needs `at`");
                    exit.write(AppExit::error());
                    return;
                };
                let top = spec.ground_z.unwrap_or(400.0) + 40.0;
                for (mut t, _) in &mut cam {
                    *t = Transform::from_translation(wow_to_bevy([p[0], p[1], top])).looking_at(wow_to_bevy([p[0] + 30.0, p[1], top - 40.0]), Vec3::Y);
                }
                let need = std::env::var("WOW_STUDIO_WORLD_FRAMES").ok().and_then(|v| v.parse().ok()).unwrap_or(300);
                if frames >= need {
                    let gz = spec.ground_z.or_else(|| {
                        spatial
                            .cast_ray(
                                wow_to_bevy([p[0], p[1], 3000.0]),
                                Dir3::NEG_Y,
                                6000.0,
                                true,
                                &wrathplus_world::collision::WorldCollision::body_filter(),
                            )
                            .map(|h| 3000.0 - h.distance)
                    });
                    match gz {
                        Some(z) => {
                            info!("studio: ground at ({}, {}) is z {z:.2}", p[0], p[1]);
                            run.ground = Some(z);
                        }
                        None if frames < need * 4 => {
                            run.phase = Phase::Load { frames: frames + 1, still: 0 };
                            return;
                        }
                        None => {
                            error!("studio: no ground answered at ({}, {}) after {frames} frames", p[0], p[1]);
                            run.failed += 1;
                            run.ground = Some(spec.ground_z.unwrap_or(0.0));
                        }
                    }
                    run.phase = Phase::Settle { i: 0, left: wait_of(spec, 0) };
                } else {
                    run.phase = Phase::Load { frames: frames + 1, still: 0 };
                }
                return;
            }
            // The camera stands by the subject while it loads: props cull by distance from it.
            for (mut t, _) in &mut cam {
                *t = Transform::from_translation(at + Vec3::new(4.0, 2.0, -4.0)).looking_at(at + Vec3::Y, Vec3::Y);
            }
            let m = measure(at, &boxes, &skins, &globals, &run.pre);
            let (c, h) = m.map_or((Vec3::ZERO, Vec3::ZERO), |m| (m.0, m.1));
            let moved = (c - run.last.0).length() + (h.length() - run.last.1).abs();
            let still = if m.is_some() && moved < (0.02 * h.length()).max(1e-3) { still + 1 } else { 0 };
            run.last = (c, h.length());
            // 150 frames: past the spawn fade (2 s at the frozen 1/60 step); then 20 still frames; 2400 is the cap.
            if (frames >= 150 && still >= 12) || frames >= 2400 {
                if m.is_none() {
                    error!("studio: nothing drew for the subject in {frames} frames");
                    run.failed += 1;
                } else {
                    info!(
                        "studio: subject ready after {frames} frames, {:.1}s since start, centre {c:?} half {h:?}",
                        run.t0.elapsed().as_secs_f32()
                    );
                }
                run.center = c;
                run.half = h;
                run.radius = h.length().max(0.2);
                // The pole stands beside the subject, on the ground.
                for mut t in &mut pole {
                    let r = h.x.max(h.z) + 0.4;
                    t.translation = Vec3::new(c.x + r * 0.9, at.y, c.z + r * 0.9);
                }
                run.phase = Phase::Settle { i: 0, left: wait_of(spec, 0) };
            } else {
                run.phase = Phase::Load { frames: frames + 1, still };
            }
        }
        Phase::Settle { i, left } => {
            let shot = &spec.shots[i];
            // Hold the pose and aim the camera every frame of the settle, so a clip seeks and the sun's shadow follows.
            pose.pose = (!shot.clip.is_empty()).then(|| (shot.clip.clone(), shot.frac));
            for (mut t, proj) in &mut cam {
                let fov = match proj {
                    Projection::Perspective(p) => p.fov,
                    _ => 0.8,
                };
                *t = match (shot.eye, shot.look) {
                    _ if shot.compass.is_some() && run.ground.is_some() && spec.at.is_some() => {
                        let (p, c) = (spec.at.unwrap(), shot.compass.unwrap().to_radians());
                        let eye_z = run.ground.unwrap() + spec.eye_h;
                        let (pit, d) = (shot.pitch.to_radians(), spec.radius);
                        let look = [p[0] + d * c.cos() * pit.cos(), p[1] - d * c.sin() * pit.cos(), eye_z + d * pit.sin()];
                        Transform::from_translation(wow_to_bevy([p[0], p[1], eye_z])).looking_at(wow_to_bevy(look), Vec3::Y)
                    }
                    (Some(e), Some(l)) => Transform::from_translation(wow_to_bevy(e)).looking_at(wow_to_bevy(l), Vec3::Y),
                    _ => {
                        let (az, el) = (shot.az.to_radians(), shot.el.clamp(-89.0, 89.0).to_radians());
                        let dir = Vec3::new(az.sin() * el.cos(), el.sin(), -az.cos() * el.cos());
                        // Fit the bounding sphere in the narrower of the two fields of view.
                        let dist = shot.ref_radius.unwrap_or(run.radius) * 1.08 / (fov * 0.5).sin() / shot.zoom.max(0.05);
                        let mut aim = run.center;
                        if let Some(f) = shot.aim_y {
                            aim.y = run.center.y - run.half.y + 2.0 * shot.ref_half_y.unwrap_or(run.half.y) * f;
                        }
                        let right = Vec3::new(-az.cos(), 0.0, -az.sin());
                        aim += right * (shot.aim_x * run.half.x);
                        Transform::from_translation(aim + dir * dist).looking_at(aim, Vec3::Y)
                    }
                };
            }
            if left > 0 {
                run.phase = Phase::Settle { i, left: left - 1 };
            } else {
                if let Some(parent) = Path::new(&shot.file).parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                commands.spawn(super::shot()).observe(save_to_disk(shot.file.clone()));
                run.phase = Phase::Saving { i, frames: 0 };
            }
        }
        Phase::Saving { i, frames } => {
            let shot = &spec.shots[i];
            let busy = !capturing.is_empty();
            if Path::new(&shot.file).is_file() && !busy {
                if frames < 1000 {
                    run.log.push((shot.file.clone(), pose.matched.clone()));
                }
                if i + 1 < spec.shots.len() {
                    // A moved eye in a world run needs its own streaming time: the shot's `wait`.
                    run.phase = Phase::Settle { i: i + 1, left: wait_of(spec, i + 1) };
                } else {
                    write_meta(spec, &run, &pose);
                    run.phase = Phase::Done(0);
                }
            } else if frames > 240 {
                error!("studio: no file {} after 240 frames", shot.file);
                run.failed += 1;
                if i + 1 < spec.shots.len() {
                    run.phase = Phase::Settle { i: i + 1, left: wait_of(spec, i + 1) };
                } else {
                    write_meta(spec, &run, &pose);
                    run.phase = Phase::Done(0);
                }
            } else {
                run.phase = Phase::Saving { i, frames: frames + 1 };
            }
        }
        Phase::Done(n) => {
            if n >= 3 {
                info!("studio: done in {:.1}s, {} failures", run.t0.elapsed().as_secs_f32(), run.failed);
                exit.write(if run.failed == 0 { AppExit::Success } else { AppExit::error() });
            } else {
                run.phase = Phase::Done(n + 1);
            }
        }
    }
}

fn wait_of(spec: &Spec, i: usize) -> u32 {
    spec.shots[i].wait.unwrap_or(spec.settle)
}

fn write_meta(spec: &Spec, run: &StudioRun, clips: &StudioPose) {
    let Some(dir) = spec.shots.first().and_then(|s| Path::new(&s.file).parent()) else {
        return;
    };
    let meta = serde_json::json!({
        "centre": [run.center.x, run.center.y, run.center.z],
        "half": [run.half.x, run.half.y, run.half.z],
        "radius": run.radius,
        "clips": clips.clips.iter().map(|(n, d)| serde_json::json!([n, d])).collect::<Vec<_>>(),
        "seconds": run.t0.elapsed().as_secs_f32(),
        "failed": run.failed,
        "ground": run.ground,
        "shots": run.log.iter().map(|(f, c)| serde_json::json!({"file": f, "clip": c})).collect::<Vec<_>>(),
    });
    let _ = std::fs::write(dir.join("studio.json"), serde_json::to_string_pretty(&meta).unwrap_or_default());
}

/// Worn items resolve through the server's item query; with no server the studio answers it from the spec, once.
fn seed_templates(spec: Res<StudioSpec>, items: Option<ResMut<crate::items::Items>>, mut done: Local<bool>) {
    let (false, Some(mut items)) = (*done, items) else {
        return;
    };
    for t in &spec.0.templates {
        items.insert_template(
            t[0],
            Some(wrathplus_protocol::types::ItemInfo {
                display_info_id: t[1],
                inventory_type: t[2],
                class: t[3],
                subclass: t[4],
                sheath: t[5],
                material: t[6],
                ..Default::default()
            }),
        );
    }
    *done = true;
}

/// Fit probe: with the first shot of a player run saved, write `fit_probe.json` beside it. For tools/fit_probe.py:
/// the item roots (helm, left and right shoulder) and the body's joints as world points, each root with its parent
/// anchor's world rotation and scale, so a world offset can be turned into the attachment's own frame.
#[allow(clippy::type_complexity)]
fn fit_probe(
    spec: Res<StudioSpec>,
    run: Res<StudioRun>,
    held: Query<&wrathplus_app_world::entities::HeldAttached>,
    globals: Query<&GlobalTransform>,
    parents: Query<&ChildOf>,
    names: Query<(&Name, &GlobalTransform)>,
    rigs: Query<(&wrathplus_world::rig_anim::RigPose, &GlobalTransform)>,
    mut done: Local<bool>,
) {
    let Phase::Saving { i: 0, .. } = run.phase else { return };
    if *done || !matches!(spec.0.subject, Some(Subject::Player { .. })) {
        return;
    }
    *done = true;
    let v = |t: Vec3| serde_json::json!([t.x, t.y, t.z]);
    let mut roots = serde_json::Map::new();
    for h in &held {
        for (name, slot) in wrathplus_app_world::entities::ATTACH_SLOT_NAMES.iter().zip(h.spawned_slots()) {
            let Some(e) = slot else { continue };
            let (Ok(g), Ok(par)) = (globals.get(*e), parents.get(*e).and_then(|p| globals.get(p.parent()))) else { continue };
            let (ps, pr, pt) = par.to_scale_rotation_translation();
            let (_, rr, _) = g.to_scale_rotation_translation();
            roots.insert(
                (*name).into(),
                serde_json::json!({"pos": v(g.translation()), "rot": [rr.x, rr.y, rr.z, rr.w],
                    "parent": {"pos": v(pt), "rot": [pr.x, pr.y, pr.z, pr.w], "scale": v(ps)}}),
            );
        }
    }
    let mut joints = serde_json::Map::new();
    for (n, g) in &names {
        if n.as_str().starts_with("mixamorig:") {
            joints.insert(n.as_str().into(), v(g.translation()));
        }
    }
    // The posed body: the wearer's world matrix and every bone's model matrix (12 floats each, column-major 3x3 then translation).
    let mut rig = serde_json::Value::Null;
    if let Some((pose, g)) = rigs.iter().next().and_then(|(p, _)| Some((p, globals.get(p.joints_root).ok()?))) {
        let flat = |a: &bevy::math::Affine3A| {
            let m = a.matrix3;
            vec![m.x_axis.x, m.x_axis.y, m.x_axis.z, m.y_axis.x, m.y_axis.y, m.y_axis.z, m.z_axis.x, m.z_axis.y, m.z_axis.z, a.translation.x, a.translation.y, a.translation.z]
        };
        rig = serde_json::json!({"world": flat(&g.affine()), "bones": pose.model_affines().iter().map(flat).collect::<Vec<_>>()});
    }
    let Some(shot) = spec.0.shots.first() else { return };
    let path = Path::new(&shot.file).with_file_name("fit_probe.json");
    let _ = std::fs::write(path, serde_json::json!({"roots": roots, "joints": joints, "rig": rig}).to_string());
}
