//! Spike: our own glTF art in the world, beside the MPQ chain. `WRATHPLUS_CUSTOM_GLTF=<file.glb>`
//! spawns that file's first scene a few yards in front of the player once in the world. Nothing
//! else changes; with the variable unset the plugin does nothing.
//!
//! With `WRATHPLUS_CUSTOM_GLTF_DISPLAY=<display id>` too, the scene instead dresses every creature
//! of that display: it follows the unit, the unit's M2 is hidden (still the pick geometry), and the
//! glTF clips follow the M2 animation driver (idle, walk, run, attack, wound, death).
//!
//! `WRATHPLUS_CUSTOM_GLTF_PLAYER=<file.glb>` (a file beside the first one) dresses players the same
//! way, so our own avatar wears our art too.
//!
//! `WRATHPLUS_CUSTOM_GLTF_DISPLAYS=<id>=<file>,<id>=<file>` dresses more displays, each in its own
//! file (paths relative to the first file's folder).
//!
//! `WRATHPLUS_CUSTOM_PROPS=<layout.json>` places static glTF props while the player is on the
//! layout's map: `{"map": 451, "props": [{"model", "pos": [wow x, y, z], "yaw", "scale",
//! "radius"}]}`, models relative to the first file's folder; `radius > 0` adds a solid cylinder.

use std::path::Path;

use bevy::asset::io::AssetSourceBuilder;
use bevy::gltf::GltfAssetLabel;
use bevy::animation::graph::AnimationNodeIndex;
use bevy::prelude::*;
use bevy::scene::SceneInstanceReady;

use wrathplus_world::view::WorldCamera;

use crate::app_core::player::Player;

const ENV: &str = "WRATHPLUS_CUSTOM_GLTF";
const DISPLAY_ENV: &str = "WRATHPLUS_CUSTOM_GLTF_DISPLAY";
const PLAYER_ENV: &str = "WRATHPLUS_CUSTOM_GLTF_PLAYER";
const DISPLAYS_ENV: &str = "WRATHPLUS_CUSTOM_GLTF_DISPLAYS";
const PROPS_ENV: &str = "WRATHPLUS_CUSTOM_PROPS";
/// Render scale on a unit, over the unit's own scale (KayKit rigs are ~2.6 units tall).
const UNIT_SCALE: f32 = 0.75;
/// Spare weapons and shields the KayKit file carries all at once; one sword and shield stay.
const SPARE_MESHES: &[&str] = &[
    "1H_Sword_Offhand",
    "Badge_Shield",
    "Rectangle_Shield",
    "Spike_Shield",
    "2H_Sword",
];
/// How far in front of the player (yd) the model stands.
const AHEAD: f32 = 4.0;

/// Registers `custom://` on the file's folder. Must run before `AssetPlugin` builds.
pub fn register_source(app: &mut App) {
    let Some(dir) = file().and_then(|f| f.parent().map(|d| d.to_string_lossy().into_owned())) else {
        return;
    };
    app.register_asset_source("custom", AssetSourceBuilder::platform_default(&dir, None));
}

fn file() -> Option<std::path::PathBuf> {
    std::env::var_os(ENV).map(Into::into)
}

fn display() -> Option<u32> {
    std::env::var(DISPLAY_ENV).ok()?.parse().ok()
}

/// The players' glTF as a `custom://` path (its file name; it shares the first file's folder).
fn player_source() -> Option<String> {
    let name = std::env::var_os(PLAYER_ENV)?;
    let name = Path::new(&name).file_name()?.to_string_lossy().into_owned();
    Some(format!("custom://{name}"))
}

/// The `custom://` glTF for a unit display: `DISPLAYS_ENV` entries, then the single `DISPLAY_ENV`.
fn display_source(display: Option<u32>) -> Option<String> {
    let display = display?;
    if let Ok(list) = std::env::var(DISPLAYS_ENV) {
        for entry in list.split(',') {
            if let Some((id, file)) = entry.split_once('=') {
                if id.trim().parse() == Ok(display) {
                    return Some(format!("custom://{}", file.trim()));
                }
            }
        }
    }
    (self::display() == Some(display)).then(source_path)
}

fn source_path() -> String {
    let path = file().unwrap();
    let name = Path::new(&path).file_name().unwrap().to_string_lossy().into_owned();
    format!("custom://{name}")
}

#[derive(Component)]
struct CustomModel;

pub struct CustomGltfPlugin;

impl Plugin for CustomGltfPlugin {
    fn build(&self, app: &mut App) {
        if file().is_none() {
            return;
        }
        let dressing = display().is_some()
            || player_source().is_some()
            || std::env::var_os(DISPLAYS_ENV).is_some();
        if std::env::var_os(PROPS_ENV).is_some() {
            app.add_systems(Update, place_props);
        }
        if dressing {
            app.add_systems(Update, (dress_units, follow_units, drive_clips).chain());
            app.add_systems(
                PostUpdate,
                hide_dressed_m2.before(bevy::camera::visibility::VisibilitySystems::VisibilityPropagate),
            );
        } else if std::env::var_os(PROPS_ENV).is_none() {
            app.add_systems(Update, spawn_once);
        }
    }
}

#[derive(serde::Deserialize)]
struct Layout {
    map: u32,
    props: Vec<Prop>,
}

#[derive(serde::Deserialize)]
struct Prop {
    model: String,
    pos: [f32; 3],
    yaw: f32,
    scale: f32,
    radius: f32,
}

#[derive(Component)]
struct PlacedProp;

fn read_layout() -> Option<Layout> {
    let path = std::env::var_os(PROPS_ENV)?;
    let parsed = std::fs::read(&path)
        .map_err(|e| e.to_string())
        .and_then(|b| serde_json::from_slice::<Layout>(&b).map_err(|e| e.to_string()));
    match parsed {
        Ok(l) => Some(l),
        Err(e) => {
            warn!("custom_gltf: props layout {path:?} unreadable: {e}");
            None
        }
    }
}

/// Spawn the layout's props on entering its map, despawn them on leaving.
fn place_props(
    mut commands: Commands,
    mut layout: Local<Option<Option<Layout>>>,
    map: Option<Res<wrathplus_world::world_map::CurrentMap>>,
    placed: Query<Entity, With<PlacedProp>>,
    assets: Res<AssetServer>,
) {
    let (Some(layout), Some(map)) = (layout.get_or_insert_with(read_layout).as_ref(), map) else {
        return;
    };
    let here = map.0 == layout.map;
    if here != placed.is_empty() {
        return;
    }
    if !here {
        for e in &placed {
            commands.entity(e).despawn();
        }
        info!("custom_gltf: left map {}, props removed", layout.map);
        return;
    }
    for p in &layout.props {
        let at = wrathplus_assets::coords::wow_to_bevy(p.pos);
        let tf = Transform::from_translation(at)
            .with_rotation(Quat::from_rotation_y(p.yaw))
            .with_scale(Vec3::splat(p.scale));
        let mut e = commands.spawn((
            PlacedProp,
            CustomModel,
            SceneRoot(assets.load(GltfAssetLabel::Scene(0).from_asset(format!("custom://{}", p.model)))),
            tf,
        ));
        e.observe(make_unlit);
        if p.radius > 0.0 {
            // A solid trunk or wall the body walks into; terrain still carries the ground.
            let h = 6.0;
            e.with_children(|c| {
                c.spawn((
                    avian3d::prelude::RigidBody::Static,
                    avian3d::prelude::Collider::cylinder(p.radius / p.scale, h / p.scale),
                    Transform::from_translation(Vec3::Y * (h / 2.0 / p.scale)),
                ));
            });
        }
    }
    info!("custom_gltf: placed {} props on map {}", layout.props.len(), layout.map);
}

fn spawn_once(
    mut commands: Commands,
    mut done: Local<bool>,
    player: Option<Res<Player>>,
    camera: Query<&GlobalTransform, With<WorldCamera>>,
    assets: Res<AssetServer>,
) {
    let (false, Some(player), Ok(cam)) = (*done, player, camera.single()) else {
        return;
    };
    if !player.active {
        return;
    }
    *done = true;
    let path = file().unwrap();
    let name = Path::new(&path).file_name().unwrap().to_string_lossy().into_owned();
    let forward = (cam.forward().as_vec3() * Vec3::new(1.0, 0.0, 1.0)).normalize_or(Vec3::X);
    let at = player.pos + forward * AHEAD;
    info!("custom_gltf: spawning custom://{name} at {at:?}");
    commands
        .spawn((
            CustomModel,
            SceneRoot(assets.load(GltfAssetLabel::Scene(0).from_asset(format!("custom://{name}")))),
            // Face back toward the player (glTF models face +Z).
            Transform::from_translation(at).looking_to(forward, Vec3::Y),
        ))
        .observe(make_unlit);
}

/// The world lights through its own shaders, and the shadow sun has zero illuminance, so a lit
/// `StandardMaterial` would render black. shortcut: unlit base colour only; light it properly when
/// custom models become real content.
fn make_unlit(
    ready: On<SceneInstanceReady>,
    children: Query<&Children>,
    handles: Query<&MeshMaterial3d<StandardMaterial>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    let mut n = 0;
    for e in children.iter_descendants(ready.entity) {
        if let Ok(h) = handles.get(e) {
            if let Some(m) = materials.get_mut(&h.0) {
                m.unlit = true;
                n += 1;
            }
        }
    }
    info!("custom_gltf: scene ready, {n} materials set unlit");
}

/// On a unit: it has a glTF follower, chosen for this display (a GM `.npc set model` changes it).
#[derive(Component)]
struct Dressed(Option<u32>);

/// On a follower: the unit it follows, its `AnimationPlayer` once the scene is ready, and the clip
/// playing.
#[derive(Component)]
struct Follower {
    unit: Entity,
    /// The `custom://` glTF it wears.
    src: String,
    player: Option<Entity>,
    clip: Option<&'static str>,
}

/// Per glTF file: its handle and, once it loads, its clips as one graph.
type ClipGraph = (Handle<AnimationGraph>, std::collections::HashMap<String, AnimationNodeIndex>);

#[derive(Default)]
struct Clips(std::collections::HashMap<String, (Handle<bevy::gltf::Gltf>, Option<ClipGraph>)>);

#[allow(clippy::type_complexity)]
fn dress_units(
    mut commands: Commands,
    assets: Res<AssetServer>,
    units: Query<
        (Entity, &crate::net::NetEntity, Option<&Dressed>),
        With<crate::entities::VisualAttached>,
    >,
    followers: Query<(Entity, &Follower)>,
) {
    let players = player_source();
    for (unit, net, dressed) in &units {
        match dressed {
            Some(d) if d.0 == net.display_id => continue,
            // Its display changed: drop the old follower and dress it again for the new one.
            Some(_) => {
                for (e, f) in &followers {
                    if f.unit == unit {
                        commands.entity(e).despawn();
                    }
                }
                commands.entity(unit).remove::<Dressed>();
            }
            None => {}
        }
        // A unit by its display; a player (whose display is its race model) only by PLAYER_ENV.
        let src = match net.kind {
            wrathplus_protocol::EntityKind::Unit => match display_source(net.display_id) {
                Some(s) => s,
                None => continue,
            },
            wrathplus_protocol::EntityKind::Player => match &players {
                Some(p) => p.clone(),
                None => continue,
            },
            _ => continue,
        };
        info!("custom_gltf: dressing {:?} {unit:?} (display {:?}) in {src}", net.kind, net.display_id);
        commands
            .spawn((
                CustomModel,
                Follower {
                    unit,
                    src: src.clone(),
                    player: None,
                    clip: None,
                },
                SceneRoot(assets.load(GltfAssetLabel::Scene(0).from_asset(src))),
                Transform::default(),
            ))
            .observe(make_unlit)
            .observe(hide_spares_and_find_player);
        commands.entity(unit).insert(Dressed(net.display_id));
    }
}

/// Track each unit's pose and drop followers whose unit left.
fn follow_units(
    mut commands: Commands,
    mut followers: Query<(Entity, &Follower, &mut Transform)>,
    units: Query<&GlobalTransform>,
) {
    for (e, f, mut tf) in &mut followers {
        let Ok(gt) = units.get(f.unit) else {
            commands.entity(e).despawn();
            continue;
        };
        let (scale, rot, at) = gt.to_scale_rotation_translation();
        // M2s face Bevy -Z after `wow_to_bevy`; glTF models face +Z.
        *tf = Transform::from_translation(at)
            .with_rotation(rot * Quat::from_rotation_y(std::f32::consts::PI))
            .with_scale(Vec3::splat(scale.x * UNIT_SCALE));
    }
}

/// Hide a dressed unit's M2 parts every frame. In `PostUpdate`, after every `Update` writer: the
/// model-visibility authority and the self-model fade both set parts back to `Inherited` each frame,
/// which showed the player's WoW head and arms through the glTF.
fn hide_dressed_m2(
    followers: Query<&Follower>,
    units: Query<Option<&crate::entities::HeldAttached>>,
    children: Query<&Children>,
    mut meshes: Query<&mut Visibility, With<Mesh3d>>,
) {
    for f in &followers {
        let Ok(held) = units.get(f.unit) else { continue };
        // The M2 body, and the held weapons and shields (their own roots, not the unit's children).
        let items = held.into_iter().flat_map(|h| h.spawned_slots().iter().flatten().copied());
        for root in std::iter::once(f.unit).chain(items) {
            for part in std::iter::once(root).chain(children.iter_descendants(root)) {
                if let Ok(mut v) = meshes.get_mut(part) {
                    v.set_if_neq(Visibility::Hidden);
                }
            }
        }
    }
}

fn hide_spares_and_find_player(
    ready: On<SceneInstanceReady>,
    children: Query<&Children>,
    mut names: Query<(&Name, &mut Visibility)>,
    players: Query<(), With<AnimationPlayer>>,
    mut followers: Query<&mut Follower>,
) {
    for e in children.iter_descendants(ready.entity) {
        if let Ok((name, mut v)) = names.get_mut(e) {
            if SPARE_MESHES.contains(&name.as_str()) {
                *v = Visibility::Hidden;
            }
        }
        if players.contains(e) {
            if let Ok(mut f) = followers.get_mut(ready.entity) {
                f.player = Some(e);
            }
        }
    }
}

/// The clip for the M2 animation the unit's driver is playing (AnimationData ids): the canonical
/// name our converted models use (`tools/convert.py`: Idle Walk Run Attack1 Hit Death ...), then
/// the KayKit name for the unconverted ones. An empty canonical name means KayKit only.
fn clip_for(anim: Option<u16>, dead: bool) -> (&'static str, &'static str) {
    if dead {
        return ("Death", "Death_A");
    }
    match anim {
        Some(1 | 6) => ("Death", "Death_A"),
        Some(4 | 13) => ("Walk", "Walking_A"),
        Some(5) => ("Run", "Running_A"),
        Some(16..=19) => ("Attack1", "1H_Melee_Attack_Chop"),
        Some(8..=10) => ("Hit", "Hit_A"),
        Some(25..=28) => ("", "2H_Melee_Idle"),
        _ => ("Idle", "Idle"),
    }
}

fn drive_clips(
    mut commands: Commands,
    mut clips: Local<Clips>,
    assets: Res<AssetServer>,
    gltfs: Res<Assets<bevy::gltf::Gltf>>,
    mut graphs: ResMut<Assets<AnimationGraph>>,
    mut followers: Query<&mut Follower>,
    units: Query<(
        Option<&crate::creature_anim::AnimDriver>,
        Option<&crate::app_core::session::ObjectStore>,
    )>,
    mut players: Query<&mut AnimationPlayer>,
) {
    for mut f in &mut followers {
        let (gltf, graph) = clips
            .0
            .entry(f.src.clone())
            .or_insert_with(|| (assets.load(f.src.clone()), None));
        if graph.is_none() {
            let Some(g) = gltfs.get(&*gltf) else { continue };
            let (names, handles): (Vec<String>, Vec<_>) = g
                .named_animations
                .iter()
                .map(|(n, h)| (n.to_string(), h.clone()))
                .unzip();
            let (anim, nodes) = AnimationGraph::from_clips(handles);
            info!("custom_gltf: {} clips loaded from {}", names.len(), f.src);
            *graph = Some((graphs.add(anim), names.into_iter().zip(nodes).collect()));
        }
        let Some((graph, nodes)) = graph.as_ref() else {
            continue;
        };
        let (Some(pe), Ok((drv, store))) = (f.player, units.get(f.unit)) else {
            continue;
        };
        let (base, overlay) = drv.map_or((None, None), |d| d.playing());
        let dead = store.is_some_and(|s| s.0.unit_is_dead());
        let (canon, legacy) = clip_for(overlay.or(base), dead);
        let Some((want, &node)) = [canon, legacy]
            .into_iter()
            .find_map(|n| nodes.get(n).map(|node| (n, node)))
        else {
            continue;
        };
        if f.clip == Some(want) {
            continue;
        }
        let Ok(mut player) = players.get_mut(pe) else {
            continue;
        };
        if f.clip.is_none() {
            commands.entity(pe).insert(AnimationGraphHandle(graph.clone()));
            info!("custom_gltf: {:?} in {} starts {want}", f.unit, f.src);
        }
        player.stop_all();
        let active = player.play(node);
        if !matches!(want, "Death" | "Death_A") {
            active.repeat();
        }
        f.clip = Some(want);
    }
}

#[cfg(test)]
mod tests {
    use super::clip_for;

    #[test]
    fn clips_follow_the_m2_animation() {
        assert_eq!(clip_for(Some(0), false), ("Idle", "Idle"));
        assert_eq!(clip_for(Some(5), false), ("Run", "Running_A"));
        assert_eq!(clip_for(Some(17), false), ("Attack1", "1H_Melee_Attack_Chop"));
        assert_eq!(clip_for(Some(0), true), ("Death", "Death_A"));
        assert_eq!(clip_for(Some(26), false).0, "");
    }
}
