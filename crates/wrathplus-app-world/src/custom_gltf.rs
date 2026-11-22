//! Spike: our own glTF art in the world, beside the MPQ chain. `WRATHPLUS_CUSTOM_GLTF=<file.glb>`
//! spawns that file's first scene a few yards in front of the player once in the world. Nothing
//! else changes; with the variable unset the plugin does nothing.
//!
//! With `WRATHPLUS_CUSTOM_GLTF_DISPLAY=<display id>` too, the scene instead dresses every creature
//! of that display: it follows the unit, the unit's M2 is hidden (still the pick geometry), and the
//! glTF clips follow the M2 animation driver (idle, walk, run, attack, wound, death).
//!
//! `WRATHPLUS_CUSTOM_GLTF_PLAYER=<file.glb>` (a path relative to the first file's folder) dresses players the same
//! way, so our own avatar wears our art too.
//!
//! `WRATHPLUS_CUSTOM_GLTF_DISPLAYS=<id>=<file>,<id>=<file>` dresses more displays, each in its own
//! file (paths relative to the first file's folder). `<id>=<file>@<k>` overrides the render scale:
//! the follower is `unit scale x k` (default [`UNIT_SCALE`], tuned for the 2.6 yd KayKit rigs; use
//! `@1` for a file modelled at real size, such as a wolf: the unit's scale already carries the
//! display's `creatureModelScale`, wolf 903 is 0.7). Units are dressed as soon as their display is
//! known, not when their M2 has loaded, so an M2 that fails to load still gets its glTF.
//!
//! Props and followers are fogged like the terrain: [`sync_fog`] copies `WowLighting`'s fog colour
//! and span onto the world camera's `DistanceFog` (they are unlit `StandardMaterial`s, which the
//! WoW shaders' in-shader fog never touches), and [`cull_far_props`] hides props past the fog end.
//!
//! `WRATHPLUS_CUSTOM_GEAR=<gear.json>` dresses a dressed player's glTF in gear: for each visible
//! equipment slot holding a listed entry, rigid parts spawn under the joint named by `bone`
//! (identity transform: authored in that joint's frame), a skinned part reuses the body's
//! `SkinnedMesh` on a sibling of the body mesh. Parts go when the slot changes or empties.
//! Part files are relative to the first file's folder.
//!
//! `WRATHPLUS_CUSTOM_PROPS=<layout.json>` places static glTF props while the player is on the
//! layout's map: `{"map": 451, "props": [{"model", "pos": [wow x, y, z], "yaw", "scale",
//! "radius"}]}`, models relative to the first file's folder; `radius > 0` adds a solid cylinder.

use std::path::Path;

use bevy::asset::io::AssetSourceBuilder;
use bevy::gltf::GltfAssetLabel;
use bevy::animation::graph::AnimationNodeIndex;
use bevy::prelude::*;
use bevy::pbr::{DistanceFog, FogFalloff};
use bevy::render::render_resource::TextureFormat;
use bevy::scene::SceneInstanceReady;

use wrathplus_world::view::WorldCamera;

use crate::app_core::player::Player;

const ENV: &str = "WRATHPLUS_CUSTOM_GLTF";
const DISPLAY_ENV: &str = "WRATHPLUS_CUSTOM_GLTF_DISPLAY";
const PLAYER_ENV: &str = "WRATHPLUS_CUSTOM_GLTF_PLAYER";
const DISPLAYS_ENV: &str = "WRATHPLUS_CUSTOM_GLTF_DISPLAYS";
const PROPS_ENV: &str = "WRATHPLUS_CUSTOM_PROPS";
const GEAR_ENV: &str = "WRATHPLUS_CUSTOM_GEAR";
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
    let name = std::env::var(PLAYER_ENV).ok()?;
    Some(format!("custom://{name}")) // relative to the first file's folder, subfolders allowed
}

/// A `DISPLAYS_ENV` entry `<id>=<file>[@<scale>]` as (display, file, scale override).
fn parse_entry(entry: &str) -> Option<(u32, &str, Option<f32>)> {
    let (id, rest) = entry.split_once('=')?;
    let (file, k) = match rest.split_once('@') {
        Some((f, k)) => (f, Some(k.trim().parse().ok()?)),
        None => (rest, None),
    };
    Some((id.trim().parse().ok()?, file.trim(), k))
}

/// The `custom://` glTF and render-scale factor for a unit display: `DISPLAYS_ENV` entries, then
/// the single `DISPLAY_ENV`.
fn display_source(display: Option<u32>) -> Option<(String, f32)> {
    let display = display?;
    if let Ok(list) = std::env::var(DISPLAYS_ENV) {
        for (id, file, k) in list.split(',').filter_map(parse_entry) {
            if id == display {
                return Some((format!("custom://{file}"), k.unwrap_or(UNIT_SCALE)));
            }
        }
    }
    (self::display() == Some(display)).then(|| (source_path(), UNIT_SCALE))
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
        app.init_resource::<Brightened>();
        app.add_systems(Update, sync_fog);
        if std::env::var_os(PROPS_ENV).is_some() {
            app.add_systems(Update, (place_props, cull_far_props).chain());
        }
        if dressing {
            app.add_systems(Update, (dress_units, follow_units, drive_clips).chain());
            if std::env::var_os(GEAR_ENV).is_some() {
                app.add_systems(Update, sync_gear.after(drive_clips));
            }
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
    /// Model path -> brightness multiplier on its (unlit) base colour; dark Tripo textures read
    /// near black in daylight. Absent models are 1.
    #[serde(default)]
    gain: std::collections::HashMap<String, f32>,
}

/// Materials already brightened: instances share handles, so brighten each once, not per instance.
#[derive(Resource, Default)]
struct Brightened(std::collections::HashSet<AssetId<StandardMaterial>>);

/// On a placed prop: its model's brightness gain, read once by [`make_unlit`].
#[derive(Component)]
struct PropGain(f32);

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
        if let Some(g) = layout.gain.get(&p.model) {
            e.insert(PropGain(*g));
        }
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

/// The terrain's fog on the camera: WoW fogs `colour -> sky` linearly between `fog_start` and
/// `fog_end` in the shaders, which our unlit `StandardMaterial`s bypass, so trees on the far hills
/// stood crisp above the fogged horizon. Bevy's linear `DistanceFog` is radial and blends in linear
/// light where WoW blends in gamma: the ends match exactly (clean at `fog_end`, fully the fog
/// colour there), mid-fog is a touch brighter. shortcut: no height fog, no WMO interior fog.
fn sync_fog(
    mut commands: Commands,
    lighting: Option<Res<wrathplus_world::lighting::WowLighting>>,
    cameras: Query<(Entity, Has<DistanceFog>), With<WorldCamera>>,
) {
    let Some(l) = lighting else { return };
    for (cam, has) in &cameras {
        if has && !l.is_changed() {
            continue;
        }
        // Before the first light resolve the resource is all zeros: no fog yet.
        if l.fog_end <= 1.0 {
            continue;
        }
        let [r, g, b] = l.fog_color;
        commands.entity(cam).insert(DistanceFog {
            // Gamma-space bytes, like the props' texels (see `make_unlit`): pass them through raw.
            color: Color::linear_rgb(r, g, b),
            directional_light_color: Color::NONE,
            directional_light_exponent: 8.0,
            falloff: FogFalloff::Linear { start: l.fog_start, end: l.fog_end },
        });
    }
}

/// Hide props past the fog end: the terrain there is the flat fog colour (then discarded at the far
/// clip), so a fully fogged tree on the rim would only be a flat cut-out against the sky.
fn cull_far_props(
    lighting: Option<Res<wrathplus_world::lighting::WowLighting>>,
    camera: Query<&GlobalTransform, With<WorldCamera>>,
    mut props: Query<(&Transform, &mut Visibility), With<PlacedProp>>,
) {
    let (Some(l), Ok(cam)) = (lighting, camera.single()) else { return };
    if l.fog_end <= 1.0 {
        return;
    }
    let (eye, end2) = (cam.translation(), l.fog_end * l.fog_end);
    for (tf, mut v) in &mut props {
        let want = if tf.translation.distance_squared(eye) > end2 {
            Visibility::Hidden
        } else {
            Visibility::Inherited
        };
        v.set_if_neq(want);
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
///
/// The world renders in gamma space: BLPs load as `Unorm` and the FFXGlow combine does the frame's
/// one gamma decode. glTF base colour textures load as `Srgb` and would be decoded twice (too dark,
/// too saturated), so they are switched to the `Unorm` view of the same bytes here.
fn make_unlit(
    ready: On<SceneInstanceReady>,
    children: Query<&Children>,
    handles: Query<&MeshMaterial3d<StandardMaterial>>,
    gains: Query<&PropGain>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut images: ResMut<Assets<Image>>,
    mut brightened: ResMut<Brightened>,
) {
    let gain = gains.get(ready.entity).map_or(1.0, |g| g.0);
    let mut n = 0;
    for e in children.iter_descendants(ready.entity) {
        if let Ok(h) = handles.get(e) {
            if let Some(m) = materials.get_mut(&h.0) {
                m.unlit = true;
                if let Some(img) = m.base_color_texture.as_ref().and_then(|t| images.get_mut(t)) {
                    let f = &mut img.texture_descriptor.format;
                    if *f == TextureFormat::Rgba8UnormSrgb {
                        *f = TextureFormat::Rgba8Unorm;
                    }
                }
                if gain != 1.0 && brightened.0.insert(h.0.id()) {
                    let c = m.base_color.to_linear();
                    m.base_color = Color::linear_rgba(c.red * gain, c.green * gain, c.blue * gain, c.alpha);
                }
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
    /// Render scale over the unit's own scale ([`UNIT_SCALE`] unless the entry says `@k`).
    k: f32,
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
    units: Query<(
        Entity,
        &crate::net::NetEntity,
        Option<&Dressed>,
        &GlobalTransform,
        Has<crate::entities::VisualAttached>,
    )>,
    followers: Query<(Entity, &Follower)>,
) {
    let players = player_source();
    for (unit, net, dressed, gt, attached) in &units {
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
        let (src, k) = match net.kind {
            // A unit needs its M2 loaded no more than a position: the glTF does not depend on it,
            // and an M2 that never loads must not leave the unit invisible. Wait for the first
            // transform propagation so the follower is not born at the world origin.
            wrathplus_protocol::EntityKind::Unit => match display_source(net.display_id) {
                Some(s) if gt.translation() != Vec3::ZERO => s,
                _ => continue,
            },
            wrathplus_protocol::EntityKind::Player if attached => match &players {
                Some(p) => (p.clone(), UNIT_SCALE),
                None => continue,
            },
            _ => continue,
        };
        info!(
            "custom_gltf: dressing {:?} {unit:?} (display {:?}, m2 attached {attached}, unit scale {:.2}) in {src} at x{k}",
            net.kind,
            net.display_id,
            gt.to_scale_rotation_translation().0.x
        );
        commands
            .spawn((
                CustomModel,
                Follower {
                    unit,
                    src: src.clone(),
                    k,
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
            .with_scale(Vec3::splat(scale.x * f.k));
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

#[derive(serde::Deserialize)]
struct GearItem {
    slot: u8,
    #[serde(default)]
    parts: Vec<GearPart>,
}

#[derive(serde::Deserialize)]
struct GearPart {
    file: String,
    /// Joint name for a rigid part; absent for a skinned one.
    bone: Option<String>,
}

#[derive(serde::Deserialize)]
struct GearFile {
    items: std::collections::HashMap<u32, GearItem>,
}

/// On a follower: the gear entry it wears per slot, as last spawned.
#[derive(Component, Default)]
struct Worn(std::collections::HashMap<u8, u32>);

/// A spawned gear part (rigid root, or the skinned mesh), so its slot can be cleared.
#[derive(Component)]
struct GearPartOf {
    follower: Entity,
    slot: u8,
}

/// On the temporary scene of a skinned part: where its mesh goes once loaded.
#[derive(Component)]
struct PendingSkin {
    follower: Entity,
    slot: u8,
    entry: u32,
}

fn read_gear() -> Option<GearFile> {
    let path = std::env::var_os(GEAR_ENV)?;
    let parsed = std::fs::read(&path)
        .map_err(|e| e.to_string())
        .and_then(|b| serde_json::from_slice::<GearFile>(&b).map_err(|e| e.to_string()));
    parsed.map_err(|e| warn!("custom_gltf: gear file {path:?} unreadable: {e}")).ok()
}

/// Keep each dressed player's gear in step with its visible equipment slots.
#[allow(clippy::type_complexity)]
fn sync_gear(
    mut commands: Commands,
    mut gear: Local<Option<Option<GearFile>>>,
    assets: Res<AssetServer>,
    mut followers: Query<(Entity, &Follower, Option<&mut Worn>)>,
    units: Query<(&crate::net::NetEntity, Option<&crate::app_core::session::ObjectStore>)>,
    parts: Query<(Entity, &GearPartOf)>,
    children: Query<&Children>,
    names: Query<&Name>,
) {
    let Some(gear) = gear.get_or_insert_with(read_gear).as_ref() else { return };
    for (fe, f, worn) in &mut followers {
        let (Some(_), Ok((net, Some(store)))) = (f.player, units.get(f.unit)) else { continue };
        if net.kind != wrathplus_protocol::EntityKind::Player {
            continue;
        }
        let Some(mut worn) = worn else {
            commands.entity(fe).insert(Worn::default());
            continue;
        };
        let slots: std::collections::BTreeSet<u8> =
            gear.items.values().map(|i| i.slot).collect();
        for slot in slots {
            let now = store
                .0
                .player_visible_item_entry(slot)
                .filter(|e| gear.items.get(e).is_some_and(|i| i.slot == slot));
            if worn.0.get(&slot).copied() == now {
                continue;
            }
            for (pe, p) in &parts {
                if p.follower == fe && p.slot == slot {
                    commands.entity(pe).despawn();
                }
            }
            worn.0.remove(&slot);
            let Some(entry) = now else { continue };
            worn.0.insert(slot, entry);
            for part in &gear.items[&entry].parts {
                let scene = SceneRoot(assets.load(
                    GltfAssetLabel::Scene(0).from_asset(format!("custom://{}", part.file)),
                ));
                let of = GearPartOf { follower: fe, slot };
                match &part.bone {
                    Some(bone) => {
                        let joint = children
                            .iter_descendants(fe)
                            .find(|&e| names.get(e).is_ok_and(|n| n.as_str() == bone));
                        let Some(joint) = joint else {
                            warn!("custom_gltf: gear {entry}: no joint {bone}");
                            continue;
                        };
                        commands
                            .spawn((CustomModel, of, scene, Transform::IDENTITY, ChildOf(joint)))
                            .observe(make_unlit);
                    }
                    None => {
                        commands
                            .spawn((CustomModel, PendingSkin { follower: fe, slot, entry }, scene))
                            .observe(make_unlit)
                            .observe(adopt_skinned_mesh);
                    }
                }
            }
            info!("custom_gltf: {:?} wears {entry} in slot {slot}", f.unit);
        }
        // A slot that no longer matches (entry removed from the file set) is already handled above.
    }
}

/// The skinned part's scene is only a carrier: copy its mesh and material onto a sibling of the
/// body mesh wearing the body's `SkinnedMesh` (same joints and inverse binds), then drop it.
#[allow(clippy::type_complexity)]
fn adopt_skinned_mesh(
    ready: On<SceneInstanceReady>,
    mut commands: Commands,
    pending: Query<&PendingSkin>,
    children: Query<&Children>,
    carried: Query<(&Mesh3d, &MeshMaterial3d<StandardMaterial>)>,
    bodies: Query<(&bevy::mesh::skinning::SkinnedMesh, &Transform, Option<&ChildOf>), With<Mesh3d>>,
    worn: Query<&Worn>,
) {
    let root = ready.entity;
    commands.entity(root).despawn();
    let Ok(p) = pending.get(root) else { return };
    // The slot changed while the file loaded: the new entry has its own request.
    if worn.get(p.follower).ok().and_then(|w| w.0.get(&p.slot)) != Some(&p.entry) {
        return;
    }
    let Some((skin, tf, parent)) = children
        .iter_descendants(p.follower)
        .find_map(|e| bodies.get(e).ok())
    else {
        warn!("custom_gltf: skinned gear {}: no body mesh", p.entry);
        return;
    };
    for e in children.iter_descendants(root) {
        let Ok((mesh, mat)) = carried.get(e) else { continue };
        let mut c = commands.spawn((
            CustomModel,
            GearPartOf { follower: p.follower, slot: p.slot },
            mesh.clone(),
            mat.clone(),
            skin.clone(),
            *tf,
        ));
        if let Some(parent) = parent {
            c.insert(ChildOf(parent.parent()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{clip_for, parse_entry};

    #[test]
    fn display_entries_take_an_optional_scale() {
        assert_eq!(parse_entry("903=wolf.glb@1"), Some((903, "wolf.glb", Some(1.0))));
        assert_eq!(parse_entry(" 1428 = skeletons/Skeleton_Warrior.glb "), Some((1428, "skeletons/Skeleton_Warrior.glb", None)));
        assert_eq!(parse_entry("903=wolf.glb@x"), None);
        assert_eq!(parse_entry("nonsense"), None);
    }

    #[test]
    fn clips_follow_the_m2_animation() {
        assert_eq!(clip_for(Some(0), false), ("Idle", "Idle"));
        assert_eq!(clip_for(Some(5), false), ("Run", "Running_A"));
        assert_eq!(clip_for(Some(17), false), ("Attack1", "1H_Melee_Attack_Chop"));
        assert_eq!(clip_for(Some(0), true), ("Death", "Death_A"));
        assert_eq!(clip_for(Some(26), false).0, "");
    }
}
