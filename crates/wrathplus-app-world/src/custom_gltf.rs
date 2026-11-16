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
        if display().is_none() && player_source().is_none() {
            app.add_systems(Update, spawn_once);
        } else {
            app.add_systems(Update, (dress_units, follow_units, drive_clips).chain());
        }
    }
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

/// On a unit: it has a glTF follower.
#[derive(Component)]
struct Dressed;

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
        (Entity, &crate::net::NetEntity),
        (With<crate::entities::VisualAttached>, Without<Dressed>),
    >,
) {
    let want = display();
    let players = player_source();
    for (unit, net) in &units {
        // A unit by its display; a player (whose display is its race model) only by PLAYER_ENV.
        let src = match net.kind {
            wrathplus_protocol::EntityKind::Unit if want.is_some() && net.display_id == want => {
                source_path()
            }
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
        commands.entity(unit).insert(Dressed);
    }
}

/// Track each unit's pose, hide its M2 parts (every frame: the visual can rebuild under us), and
/// drop followers whose unit left.
fn follow_units(
    mut commands: Commands,
    mut followers: Query<(Entity, &Follower, &mut Transform)>,
    units: Query<&GlobalTransform>,
    children: Query<&Children>,
    mut meshes: Query<&mut Visibility, With<Mesh3d>>,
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
        for part in children.iter_descendants(f.unit) {
            if let Ok(mut v) = meshes.get_mut(part) {
                v.set_if_neq(Visibility::Hidden);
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

/// The KayKit clip for the M2 animation the unit's driver is playing (AnimationData ids).
fn clip_for(anim: Option<u16>, dead: bool) -> &'static str {
    if dead {
        return "Death_A";
    }
    match anim {
        Some(1 | 6) => "Death_A",
        Some(4 | 13) => "Walking_A",
        Some(5) => "Running_A",
        Some(16..=19) => "1H_Melee_Attack_Chop",
        Some(8..=10) => "Hit_A",
        Some(25..=28) => "2H_Melee_Idle",
        _ => "Idle",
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
        let want = clip_for(overlay.or(base), dead);
        if f.clip == Some(want) {
            continue;
        }
        let (Ok(mut player), Some(&node)) = (players.get_mut(pe), nodes.get(want)) else {
            continue;
        };
        if f.clip.is_none() {
            commands.entity(pe).insert(AnimationGraphHandle(graph.clone()));
        }
        player.stop_all();
        let active = player.play(node);
        if want != "Death_A" {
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
        assert_eq!(clip_for(Some(0), false), "Idle");
        assert_eq!(clip_for(Some(5), false), "Running_A");
        assert_eq!(clip_for(Some(17), false), "1H_Melee_Attack_Chop");
        assert_eq!(clip_for(Some(0), true), "Death_A");
    }
}
