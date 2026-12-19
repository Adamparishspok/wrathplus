//! Spike: our own glTF art in the world, beside the MPQ chain. `WRATHPLUS_CUSTOM_GLTF=<file.glb>`
//! spawns that file's first scene a few yards in front of the player once in the world. Nothing
//! else changes; with the variable unset the plugin does nothing.
//!
//! With `WRATHPLUS_CUSTOM_GLTF_DISPLAY=<display id>` too, the scene instead dresses every creature
//! of that display: it follows the unit, the unit's M2 is hidden (still the pick geometry), and the
//! glTF clips follow the M2 animation driver (idle, walk, run, attack, wound, death, jump, cast,
//! loot): full-body clips cross-fade on the driver's base id, and its masked overlay (a swing or
//! cast while moving) plays on the upper body over the legs.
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
//! and span onto the world camera's `DistanceFog` (they are `StandardMaterial`s, which the
//! WoW shaders' in-shader fog never touches), and [`cull_far_props`] hides props past the fog end.
//!
//! `WRATHPLUS_CUSTOM_GEAR=<gear.json>` dresses a dressed player's glTF in gear: for each visible
//! equipment slot holding a listed entry, rigid parts spawn under the joint named by `bone`
//! (identity transform: authored in that joint's frame), a skinned part reuses the body's
//! `SkinnedMesh` on a sibling of the body mesh. Parts go when the slot changes or empties. A helm
//! hides the file's `Hair` node, if it has one.
//! Part files are relative to the first file's folder.
//!
//! `WRATHPLUS_CUSTOM_PROPS=<layout.json>` places static glTF props while the player is on the
//! layout's map: `{"map": 451, "props": [{"model", "pos": [wow x, y, z], "yaw", "scale",
//! "radius"}]}`, models relative to the first file's folder; `radius > 0` adds a solid cylinder.
//! A prop's own `"map"` puts it on another map (our instance interiors, kind "building").

use std::path::Path;

mod aura_models;
mod contact;
pub(crate) mod cover_fx;
pub(crate) mod terrain_rock;
mod flames;
mod gameobjects;
mod glass;
mod glow;
mod interior;
pub(crate) mod npcs;
mod scatter;
mod spells;
mod swirl;
mod texcap;
mod base_color;
pub(crate) mod prop_lod;
pub(crate) mod tree_lod;
mod trunks;
pub(crate) mod unit_anim;

use bevy::animation::graph::AnimationNodeIndex;
use bevy::animation::AnimationTargetId;
use bevy::asset::io::AssetSourceBuilder;
use bevy::gltf::GltfAssetLabel;
use bevy::pbr::{DistanceFog, FogFalloff};
use bevy::prelude::*;
use bevy::render::render_resource::TextureFormat;
use bevy::world_serialization::WorldInstanceReady;

use wrathplus_world::view::WorldCamera;

use crate::app_core::movement::move_flags;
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
    let Some(dir) = file().and_then(|f| f.parent().map(|d| d.to_string_lossy().into_owned()))
    else {
        return;
    };
    app.register_asset_source("custom", AssetSourceBuilder::platform_default(&dir, None));
}

fn file() -> Option<std::path::PathBuf> {
    std::env::var_os(ENV).map(Into::into)
}

/// The `custom://` folder (the first file's).
pub(crate) fn custom_root() -> Option<std::path::PathBuf> {
    file().and_then(|f| f.parent().map(Path::to_path_buf))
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
pub(crate) fn display_source(display: Option<u32>) -> Option<(String, f32)> {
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

/// `<id>=<texture path>,...`: the unit-frame portrait of a dressed display, a texture in the
/// packs (the booth can only draw the hidden base M2, never the overlay).
const PORTRAITS_ENV: &str = "WRATHPLUS_CUSTOM_GLTF_PORTRAITS";

/// The portrait image of a dressed display, if [`PORTRAITS_ENV`] names one.
pub(crate) fn display_portrait(display: Option<u32>) -> Option<String> {
    static TABLE: std::sync::OnceLock<std::collections::HashMap<u32, String>> =
        std::sync::OnceLock::new();
    TABLE
        .get_or_init(|| {
            std::env::var(PORTRAITS_ENV)
                .unwrap_or_default()
                .split(',')
                .filter_map(|e| {
                    let (id, file) = e.split_once('=')?;
                    Some((id.trim().parse().ok()?, file.trim().to_owned()))
                })
                .collect()
        })
        .get(&display?)
        .cloned()
}

fn source_path() -> String {
    let path = file().unwrap();
    let name = Path::new(&path)
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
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
        app.init_resource::<LayoutReload>();
        // Prop texture cap and mips on the compute pool (texcap.rs); `finish` writes results back and unhides props.
        app.init_resource::<texcap::CapJobs>().add_systems(Update, texcap::finish);
        // CPU mip chains for the `custom://` glTF textures (`WOW_MODEL_MIPS=0` to A/B).
        // (ModelMipsPlugin is not added: texcap already mips these; it also reached the sky domes)
        // `WRATHPLUS_CUSTOM_APPEARANCE`: the hero catalog and `HeroLook` (also the lab's camp heroes).
        app.add_plugins(crate::hero_look::HeroLookPlugin);
        app.init_resource::<ModelMaterials>()
            .add_systems(PreUpdate, base_color::refresh_views);
        let gp = glow::GlowParams::from_env();
        app.insert_resource(gp).init_resource::<glow::GlowMaterials>().init_resource::<glass::GlassPending>().init_resource::<glass::GlassKit>().init_resource::<HemiAmbient>().add_systems(Update, (glass::bake_glass, glass::sky_env, glass::retune));
        if gp.enabled {
            app.add_systems(Startup, glow::init_halo)
                .add_systems(Update, (glow::tend_glow, glow::build_halos, glow::face_halos, glow::flicker_lamps.after(glow::tend_glow)));
        }
        let sp = swirl::SwirlParams::from_env();
        app.insert_resource(sp).init_resource::<swirl::SwirlSet>();
        if sp.enabled {
            app.add_systems(Update, swirl::tend_swirl);
        }
        if !lab_modern() {
            app.add_systems(Update, sync_model_light);
        }
        app.add_systems(Update, (sync_fog, sync_m2_look, sync_grade));
        let dressing_gos = std::env::var_os(gameobjects::GO_DISPLAYS_ENV).is_some();
        if dressing_gos {
            app.add_systems(Update, (gameobjects::dress_gameobjects, gameobjects::door_art_follows_state).chain());
        }
        if std::env::var_os(aura_models::AURA_MODELS_ENV).is_some() {
            app.add_systems(Update, aura_models::tend_aura_models);
        }
        app.init_resource::<CustomIndoors>();
        if std::env::var_os(PROPS_ENV).is_some() {
            app.init_resource::<wrathplus_world::weather::ForcedIndoors>();
            app.init_resource::<GrassSettings>();
            if cover_fx::enabled() {
                bevy::asset::embedded_asset!(app, "cover_fx.wesl");
                app.add_plugins(MaterialPlugin::<cover_fx::CoverMaterial>::default());
                app.add_systems(Update, cover_fx::dress_grass_field);
                if cover_fx::push_on() {
                    app.add_systems(Update, cover_fx::update_push);
                }
            }
            app.add_plugins(contact::ContactPlugin);
            bevy::asset::embedded_asset!(app, "terrain_rock.wesl");
            app.add_plugins(MaterialPlugin::<terrain_rock::TerrainRockMaterial>::default())
                .init_resource::<terrain_rock::TerrainRockKit>()
                .add_systems(Update, (terrain_rock::retune, terrain_rock::retune_terrain));
            if tree_lod::enabled() {
                bevy::asset::embedded_asset!(app, "tree_card.wesl");
                app.add_plugins(MaterialPlugin::<tree_lod::TreeCardMaterial>::default());
                app.add_systems(Update, (place_props, tree_lod::stream_lod, scatter::stream_scatter, cull_far_props, indoors).chain());
            } else {
                app.add_systems(Update, (place_props, scatter::stream_scatter, cull_far_props, indoors).chain());
            }
            app.init_resource::<prop_lod::PropLodCounts>()
                .add_systems(Update, (prop_lod::stream_prop_lod, prop_lod::prop_lod_stat).after(place_props));
            // the TREELOD_STAT line (visible mesh counts) is logged with the feature off too, for the before numbers
            app.init_resource::<tree_lod::LodCounts>().add_systems(Update, tree_lod::lod_stat);
            app.add_systems(Startup, flames::init_far);
            app.add_systems(Update, (flames::tend_flames, flames::flicker, flames::animate_far).chain());
            if !glass::building_light_old() {
                app.add_systems(Update, interior::tend_interior);
            }
        }
        if dressing {
            app.init_resource::<PaperDollWanted>().init_resource::<StudioPose>();
            app.add_systems(Update, (dress_units, sync_doll, drive_clips).chain());
            app.add_systems(
                Update,
                (hair_look, sync_looks.before(crate::hero_look::LookSet)).after(drive_clips),
            );
            app.add_systems(
                PostUpdate,
                // After the clips: a rider seats on its mount's Saddle joint as this frame poses it.
                (follow_units, twist_followers)
                    .after(bevy::app::AnimationSystems)
                    .before(bevy::transform::TransformSystems::Propagate),
            );
            app.add_systems(
                PostUpdate,
                // After the mount M2's attachment joint takes this frame's pose (its anchor's local).
                seat_m2_riders
                    .after(follow_units)
                    .after(wrathplus_world::rig_anim::compose_rig_models)
                    .before(bevy::transform::TransformSystems::Propagate),
            );
            if std::env::var_os(GEAR_ENV).is_some() {
                app.add_systems(
                    Update,
                    (
                        sync_gear.before(sync_looks),
                        stow_gear.after(sync_gear),
                        show_ranged.after(sync_gear),
                        sync_custom_glows.after(sync_gear),
                        paint_skins.after(crate::hero_look::LookSet),
                    )
                        .chain()
                        .after(drive_clips),
                );
            }
            app.add_systems(
                PostUpdate,
                hide_dressed_m2
                    .before(bevy::camera::visibility::VisibilitySystems::VisibilityPropagate),
            );
        } else if std::env::var_os(PROPS_ENV).is_none() && !dressing_gos {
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
    /// Flame sockets by a prop's `flame` key or model path (`flames.rs`).
    #[serde(default)]
    flames: std::collections::HashMap<String, flames::FlameDef>,
    /// Models that are solid by their own mesh whatever their kind (castle, walls, towers, big
    /// rocks): `tools/prop_collide.py` writes the list, `tools/zone_vmaps.py` reads it for the server.
    #[serde(default)]
    solid: Vec<String>,
}

/// Materials already brightened: instances share handles, so brighten each once, not per instance.
#[derive(Resource, Default)]
pub(crate) struct Brightened(std::collections::HashSet<AssetId<StandardMaterial>>);

/// On a placed prop: its model's brightness gain, read once by [`make_unlit`].
#[derive(Component)]
pub(crate) struct PropGain(f32);

/// `<layout dir>/graft.json` (written by the lab's `tools/world_gen.py`): map `from`'s layout props stand on map `to` too,
/// shifted by (dx, dy) in WoW x, y. The Hollowmere graft: map 451's village on the continent's pad, one layout for both.
#[derive(serde::Deserialize, Clone, Copy)]
struct Graft {
    to: u32,
    dx: f32,
    dy: f32,
}

fn read_graft() -> Option<Graft> {
    let path = std::env::var_os(PROPS_ENV).map(std::path::PathBuf::from)?.with_file_name("graft.json");
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

#[derive(serde::Deserialize, Clone)]
struct Prop {
    /// Empty: a bare flame socket, no scene (`flames.rs`).
    #[serde(default)]
    model: String,
    /// Key into the layout's `flames` table; absent: the model path.
    #[serde(default)]
    flame: Option<String>,
    pos: [f32; 3],
    yaw: f32,
    scale: f32,
    radius: f32,
    /// gen_zone's placement kind (tree, rock, deadwood, cover, village...); rocks and dead wood get
    /// a trimesh collider from their own mesh so the body can climb onto them.
    #[serde(default)]
    kind: String,
    /// A building's indoor box in its own frame: half x, half z, y from, y to (a multi-floor inn
    /// with a cellar); absent: a square of half-width `radius`, y -1..8.
    #[serde(default)]
    room: Option<[f32; 4]>,
    /// The map this prop stands on; absent: the layout's map.
    #[serde(default)]
    map: Option<u32>,
    /// Window glow of this instance, 0 (dark house) to 1 (full); absent: houses pick 0, 0.6 or 1 from their position (~30% dark).
    #[serde(default)]
    glow: Option<f32>,
    /// A building with nobody home (`false`): its hearth and room lights stay out and it gets no hearth flame. Absent: lit.
    /// Written by the placement generator (tools/painting_place.py), never random.
    #[serde(default)]
    home: Option<bool>,
    /// A lean, for trees on slopes: `[direction, degrees]`, the direction in radians in layout coordinates
    /// (`atan2(dy, dx)` of the downhill side). The top moves that way, about the origin, after the yaw. Absent: upright.
    #[serde(default)]
    tilt: Option<[f32; 2]>,
    /// The prop is drawn with the terrain's cliff rock and moss tiles (triplanar, world space), not its own texture, so it
    /// blends with the ground (`terrain_rock.rs`). Absent: its own material.
    #[serde(default)]
    terrain_rock: bool,
}

impl Prop {
    /// The prop's rotation: its yaw, then its lean if it has one.
    fn rotation(&self) -> Quat {
        let yaw = Quat::from_rotation_y(self.yaw);
        let Some([dir, deg]) = self.tilt else { return yaw };
        let o = wrathplus_assets::coords::wow_to_bevy([0.0, 0.0, 0.0]);
        let mut d = wrathplus_assets::coords::wow_to_bevy([dir.cos(), dir.sin(), 0.0]) - o;
        d.y = 0.0;
        let axis = Vec3::Y.cross(d.normalize_or_zero());
        if axis.length_squared() < 1e-6 {
            return yaw;
        }
        Quat::from_axis_angle(axis.normalize(), deg.clamp(0.0, 15.0).to_radians()) * yaw
    }
}

/// A prop spawned from the layout (or by [`SpawnProp`]).
#[derive(Component)]
pub struct PlacedProp;

/// The Settings window's ground-cover controls for layout grass: `density` is the share of tufts kept (1 = as
/// placed), `range` the share of the 300 yd cut-off the slider tops out at (1 = none beyond the fog end). The defaults
/// change nothing.
#[derive(Resource, Clone, Copy, PartialEq)]
pub struct GrassSettings {
    pub density: f32,
    pub range: f32,
}

impl Default for GrassSettings {
    fn default() -> Self {
        Self { density: 1.0, range: 1.0 }
    }
}

/// A layout grass tuft or fern: the Settings window's ground clutter density and distance act on these. The value is a
/// stable 0..1 hash of its place, so thinning keeps the same tufts every time.
#[derive(Component)]
struct GroundCover(f32);

/// Ground cover shading and spread (`LAB_COVER2=1` turns it on; default OFF: it lost four blind pairs, docs/proof-1213/cover): each tuft and
/// fern gets one of [`COVER_VARIANTS`] hue and value shifts, a height class, a scale and yaw jitter, and the models'
/// vertices a base-to-tip ramp with an up-biased normal; low-frequency noise opens bare patches and tall patches.
/// Cover meshes cast no shadow (twenty thousand cards shading their own bases was the "dark hard base").
fn cover2() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LAB_COVER2").as_deref() == Ok("1"))
}

fn is_cover_model(model: &str) -> bool {
    model.contains("grass") || model.contains("fern")
}

/// The tint variant of a cover instance (index into [`COVER_VARIANTS`]).
#[derive(Component)]
pub(crate) struct CoverLook(u8);

/// Linear multipliers on the material colour: value and hue drift across the meadow.
const COVER_VARIANTS: [[f32; 3]; 6] = [
    [1.00, 1.00, 1.00],
    [1.14, 1.06, 0.80],
    [0.94, 1.08, 0.96],
    [1.20, 1.16, 0.92],
    [1.02, 1.04, 0.78],
    [1.08, 1.12, 1.00],
];

#[derive(Default)]
pub(crate) struct CoverCache {
    mats: std::collections::HashMap<(AssetId<StandardMaterial>, u8), Handle<StandardMaterial>>,
    meshes: std::collections::HashSet<AssetId<Mesh>>,
}

fn cover_hash(x: f32, y: f32, salt: f32) -> f32 {
    let h = ((x + salt) * 12.9898 + (y - salt * 0.37) * 78.233).sin() * 43758.547;
    h - h.floor()
}

/// Smooth low-frequency noise in -1..1 (patches 40 to 70 yd across, a finer octave on top).
fn cover_noise(x: f32, y: f32, salt: f32) -> f32 {
    let a = (x * 0.09 + (y * 0.06 + salt).sin() * 1.7 + salt).sin();
    let b = (y * 0.11 - x * 0.04 + salt * 2.0).sin();
    let c = (x * 0.27 + y * 0.23 + salt * 3.0).sin();
    ((a + b) * 0.5) * 0.8 + c * 0.2
}

/// Base-to-tip colour ramp and up-biased normals on a shared cover mesh (done once per mesh asset).
fn shape_cover_mesh(mesh: &mut Mesh) {
    use bevy::mesh::VertexAttributeValues as V;
    let gain: f32 = std::env::var("LAB_COVER2_GAIN").ok().and_then(|v| v.parse().ok()).unwrap_or(1.0);
    let Some(V::Float32x3(pos)) = mesh.attribute(Mesh::ATTRIBUTE_POSITION).cloned() else { return };
    if pos.is_empty() {
        return;
    }
    let (lo, hi) = pos.iter().fold((f32::MAX, f32::MIN), |(l, h), p| (l.min(p[1]), h.max(p[1])));
    let span = (hi - lo).max(1e-4);
    let (base, tip) = ([0.88, 0.95, 0.72], [1.20, 1.26, 0.92]);
    let colors: Vec<[f32; 4]> = pos
        .iter()
        .map(|p| {
            let t = ((p[1] - lo) / span).clamp(0.0, 1.0);
            let t = t * t * (3.0 - 2.0 * t);
            [0, 1, 2].map(|i| (base[i] + (tip[i] - base[i]) * t) * gain).into_iter().chain([1.0]).collect::<Vec<_>>().try_into().unwrap()
        })
        .collect();
    mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, colors);
    if let Some(V::Float32x3(n)) = mesh.attribute(Mesh::ATTRIBUTE_NORMAL).cloned() {
        let up: Vec<[f32; 3]> = n
            .iter()
            .map(|n| {
                let v = (Vec3::from(*n) * 0.3 + Vec3::Y * 0.7).normalize_or(Vec3::Y);
                v.to_array()
            })
            .collect();
        mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, up);
    }
}

/// A placed prop's layout entry as loaded: what an editor matches it by in `layout.json`.
#[derive(Component, Clone, Debug)]
pub struct PropKey {
    pub model: String,
    pub map: u32,
    pub pos: [f32; 3],
    pub yaw: f32,
    pub scale: f32,
    pub kind: String,
}

/// The layout read at start (props, gains, flame table), for [`SpawnProp`].
#[derive(Resource)]
struct LoadedLayout(Layout);

/// Set `requested` to read the layout file again and place its props afresh (a tool rewrote the file
/// while the game runs: the Hollowmere Editor's object save).
#[derive(Resource, Default)]
pub struct LayoutReload {
    pub requested: bool,
    /// Counts the reloads, so the streamed props (scatter) know theirs were removed.
    pub(crate) generation: u32,
}

/// Spawn one layout prop now, as `place_props` would: `{"model", "pos": [wow x, y, z], "yaw",
/// "scale", "radius", "kind", "map"}`. For the lab's edit mode (a placed or duplicated prop).
pub struct SpawnProp(pub serde_json::Value);

impl Command for SpawnProp {
    type Out = ();
    fn apply(self, world: &mut World) {
        let p: Prop = match serde_json::from_value(self.0) {
            Ok(p) => p,
            Err(e) => return error!("SpawnProp rejected: {e}"),
        };
        let assets = world.resource::<AssetServer>().clone();
        world.resource_scope(|world, layout: Mut<LoadedLayout>| {
            let mut commands = world.commands();
            spawn_prop(&mut commands, &assets, &layout.0, &p);
        });
        world.flush();
    }
}

/// A walk-in building's indoor box (half x and z, y range in yards; yaw about Y), centred on its origin.
#[derive(Component)]
struct Building {
    half: Vec2,
    y: (f32, f32),
    yaw: f32,
    occupied: bool,
}

/// A glTF room has no WMOAreaTable entry. The game can supply its ambience
/// by model, using an existing file in its mounted packs.
#[derive(Resource, Default)]
pub struct RoomAmbiences(pub std::collections::HashMap<&'static str, RoomAmbience>);

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RoomAmbience {
    pub path: &'static str,
    pub volume: f32,
}

impl Building {
    fn contains(&self, d: Vec3) -> bool {
        let (s, c) = self.yaw.sin_cos();
        let (x, z) = (d.x * c - d.z * s, d.x * s + d.z * c);
        x.abs() < self.half.x && z.abs() < self.half.y && d.y > self.y.0 && d.y < self.y.1
    }
}

/// The player stands inside a [`Building`]: our models take the dim indoor light, weather hides.
#[derive(Resource, Default)]
pub(crate) struct CustomIndoors {
    inside: bool,
    pub(crate) ambience: Option<RoomAmbience>,
    room_half_width: Option<f32>,
    exit_grace: f32,
}

impl CustomIndoors {
    pub(crate) fn camera_limit(&self) -> Option<f32> {
        self.room_half_width.map(|half| (half * 0.55).max(3.5))
    }

    // Keep indoor framing during the turn outside a door. Weather and
    // lighting must still change immediately when the feet cross the sill.
    fn frame_room(&mut self, width: Option<f32>, dt: f32) {
        if width.is_some() {
            self.room_half_width = width;
            self.exit_grace = 0.5;
        } else {
            self.exit_grace = (self.exit_grace - dt).max(0.0);
            if self.exit_grace == 0.0 {
                self.room_half_width = None;
            }
        }
    }
}

/// Sun and ambient left for our models indoors (a WMO room has no sun; its baked light is dim).
const INDOOR_SUN: f32 = 0.0;
/// Indoors a WMO room has its own ambient, not the sun: a fixed warm ambient at the day level (k = 1), whatever the hour.
const INDOOR_AMBIENT_COLOR: Color = Color::linear_rgb(1.0, 0.88, 0.7);

#[cfg(test)]
#[test]
fn room_limit_holds_only_through_the_exit_turn() {
    let mut room = CustomIndoors::default();
    assert_eq!(room.camera_limit(), None);
    room.frame_room(Some(8.0), 0.05);
    assert_eq!(room.camera_limit(), Some(4.4));
    room.frame_room(None, 0.32);
    assert_eq!(room.camera_limit(), Some(4.4));
    room.frame_room(None, 0.19);
    assert_eq!(room.camera_limit(), None);
    room.frame_room(Some(2.4), 0.05);
    assert_eq!(room.camera_limit(), Some(3.5));
}

#[cfg(test)]
#[test]
fn room_ambience_leaves_at_the_sill_before_camera_grace_ends() {
    let fire = RoomAmbience {
        path: "fire.wav",
        volume: 0.8,
    };
    let mut app = App::new();
    app.init_resource::<Player>()
        .init_resource::<Time>()
        .init_resource::<wrathplus_world::weather::ForcedIndoors>()
        .init_resource::<CustomIndoors>()
        .insert_resource(RoomAmbiences([("hall", fire)].into()))
        .add_systems(Update, indoors);
    let hall = app.world_mut().spawn((
        GlobalTransform::default(),
        Building {
            half: Vec2::new(11.5, 8.0),
            y: (-5.6, 12.2),
            yaw: 0.0,
            occupied: true,
        },
        PropKey {
            model: "hall".into(),
            map: 13,
            pos: [0.0; 3],
            yaw: 0.0,
            scale: 1.0,
            kind: "building".into(),
        },
    )).id();
    let sample = |app: &mut App, pos| {
        app.world_mut().resource_mut::<Player>().pos = pos;
        app.update();
        app.world().resource::<CustomIndoors>().ambience
    };
    assert_eq!(sample(&mut app, Vec3::Z * 8.1), None);
    assert_eq!(sample(&mut app, Vec3::Z * 7.9), Some(fire));
    assert_eq!(sample(&mut app, Vec3::Z * 8.1), None);
    assert!(app.world().resource::<CustomIndoors>().camera_limit().is_some());
    assert_eq!(sample(&mut app, Vec3::Y * 12.3), None);
    assert_eq!(sample(&mut app, Vec3::Y * -5.0), Some(fire));
    app.world_mut().get_mut::<Building>(hall).unwrap().occupied = false;
    assert_eq!(sample(&mut app, Vec3::ZERO), None);
    app.world_mut().get_mut::<Building>(hall).unwrap().occupied = true;
    app.world_mut().get_mut::<PropKey>(hall).unwrap().model = "shed".into();
    assert_eq!(sample(&mut app, Vec3::ZERO), None);
}

fn indoors(
    player: Option<Res<Player>>,
    buildings: Query<(&GlobalTransform, &Building, &PropKey)>,
    sounds: Option<Res<RoomAmbiences>>,
    time: Res<Time>,
    mut state: ResMut<CustomIndoors>,
    mut forced: ResMut<wrathplus_world::weather::ForcedIndoors>,
) {
    // The narrower room wins where volumes overlap. Sound follows the
    // feet, independent of the camera's half-second grace outside the door.
    let room = player.and_then(|pl| {
        buildings
            .iter()
            .filter(|(t, b, _)| b.contains(pl.pos - t.translation()))
            .min_by(|(_, a, _), (_, b, _)| a.half.min_element().total_cmp(&b.half.min_element()))
    });
    let width = room.map(|(_, b, _)| b.half.min_element());
    let ambience = room
        .filter(|(_, b, _)| b.occupied)
        .and_then(|(_, _, key)| sounds.as_ref()?.0.get(key.model.as_str()).copied());
    if state.ambience != ambience {
        state.ambience = ambience;
    }
    let inside = width.is_some();
    if inside || state.room_half_width.is_some() {
        state.frame_room(width, time.delta_secs());
    }
    if state.inside != inside {
        state.inside = inside;
        forced.0 = inside;
        info!(
            "custom_gltf: player {} a building",
            if inside { "entered" } else { "left" }
        );
    }
}

fn read_layout() -> Option<Layout> {
    let path = std::env::var_os(PROPS_ENV)?;
    let parsed = std::fs::read(&path)
        .map_err(|e| e.to_string())
        .and_then(|b| serde_json::from_slice::<Layout>(&b).map_err(|e| e.to_string()));
    match parsed {
        Ok(mut l) => {
            for p in l.props.iter_mut().filter(|p| p.map.is_some()) {
                if let Some(k) = zone_kind(&p.kind) {
                    p.kind = k.to_owned();
                }
            }
            Some(l)
        }
        Err(e) => {
            error!("LAYOUT REJECTED: {path:?}: {e}");
            None
        }
    }
}

/// A zone's rows carry a kind prefixed with the zone's name (`vale_tree`, `vale_building`) so the home zone's
/// generators, which rewrite rows by kind, leave them alone. Such a row collides, streams and draws as the plain kind:
/// the part after the first `_` when it is one the engine knows. A zone's fences are dressing. `None`: keep the kind.
fn zone_kind(kind: &str) -> Option<&'static str> {
    const KNOWN: [&str; 12] =
        ["tree", "rock", "deadwood", "building", "village", "dress", "basedress", "cover", "bush", "rimcliff", "ambient", "prop"];
    let (_, rest) = kind.split_once('_')?;
    if rest == "fence" {
        return Some("dress");
    }
    KNOWN.into_iter().find(|k| *k == rest)
}

/// Spawn the props of the map the player is on, despawn them on leaving it.
fn place_props(
    mut commands: Commands,
    mut read: Local<bool>,
    layout: Option<Res<LoadedLayout>>,
    mut placed_on: Local<Option<u32>>,
    map: Option<Res<wrathplus_world::world_map::CurrentMap>>,
    placed: Query<Entity, With<PlacedProp>>,
    assets: Res<AssetServer>,
    mut reload: ResMut<LayoutReload>,
) {
    if reload.requested {
        reload.requested = false;
        reload.generation += 1;
        *read = false;
        *placed_on = None;
        for e in &placed {
            commands.entity(e).despawn();
        }
        info!("custom_gltf: layout reload asked for, props removed");
    }
    if !*read {
        *read = true;
        if let Some(l) = read_layout() {
            commands.insert_resource(LoadedLayout(l));
        }
        return;
    }
    let (Some(layout), Some(map)) = (layout.as_ref().map(|l| &l.0), map) else {
        return;
    };
    if *placed_on == Some(map.0) {
        return;
    }
    if !placed.is_empty() {
        for e in &placed {
            commands.entity(e).despawn();
        }
        info!("custom_gltf: left map {:?}, props removed", *placed_on);
    }
    *placed_on = Some(map.0);
    let mut here: Vec<std::borrow::Cow<Prop>> = layout
        .props
        .iter()
        .filter(|p| p.map.unwrap_or(layout.map) == map.0)
        .map(std::borrow::Cow::Borrowed)
        .collect();
    if let Some(g) = read_graft().filter(|g| g.to == map.0) {
        for p in layout.props.iter().filter(|p| p.map.unwrap_or(layout.map) == layout.map) {
            let mut q = p.clone();
            q.pos = [p.pos[0] + g.dx, p.pos[1] + g.dy, p.pos[2]];
            q.map = Some(g.to);
            here.push(std::borrow::Cow::Owned(q));
        }
    }
    // Trees and ground clutter stream by distance (tree_lod.rs); WOW_TREE_LOD=0 spawns them all here as before.
    let (streamed, here): (Vec<_>, Vec<_>) = here.into_iter().partition(|p| tree_lod::streams(p));
    commands.insert_resource(tree_lod::LodProps::new(streamed.iter().map(|p| p.clone().into_owned()).collect()));
    // Rocks, walls, bushes and the like with lower-detail copies stream their levels by distance (prop_lod.rs).
    let (lodded, here): (Vec<_>, Vec<_>) = here.into_iter().partition(|p| prop_lod::streams(p, layout));
    commands.insert_resource(prop_lod::PropLodProps::new(lodded.iter().map(|p| p.clone().into_owned()).collect()));
    if here.is_empty() && streamed.is_empty() && lodded.is_empty() {
        return;
    }
    for p in &here {
        spawn_prop(&mut commands, &assets, layout, p);
    }
    info!(
        "custom_gltf: placed {} props on map {} ({} more streamed by tree_lod, {} by prop_lod)",
        here.len(),
        map.0,
        streamed.len(),
        lodded.len()
    );
}

/// A boxed prop whose camera collision follows the artwork. The host keeps
/// its standable box on the walking layer so the two hulls never compete.
pub fn separate_camera_hull(model: &str) -> bool {
    model == "gen/props/cart.glb"
}

/// One layout prop: its scene, flame socket, gain, glow, ambient clip, colliders and indoor box.
fn spawn_prop(commands: &mut Commands, assets: &AssetServer, layout: &Layout, p: &Prop) -> Entity {
    spawn_prop_level(commands, assets, layout, p, 0)
}

impl Layout {
    fn outdoor(&self, map: Option<u32>) -> bool {
        // Open air: the layout's own map, or the continent it is grafted onto (graft copies carry map = graft target).
        static GRAFT_TO: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
        let graft_to = *GRAFT_TO.get_or_init(|| read_graft().map(|g| g.to));
        map.is_none_or(|m| m == self.map || Some(m) == graft_to)
    }
}

/// [`spawn_prop`] at detail level `lod`: 0 the full prop (every behaviour below), 1 and 2 only the drawn scene of the model's
/// lower-detail copy (`prop_lod.rs`; no colliders, flames or indoor box: level 0 owns them).
fn spawn_prop_level(commands: &mut Commands, assets: &AssetServer, layout: &Layout, p: &Prop, lod: u8) -> Entity {
    let at = wrathplus_assets::coords::wow_to_bevy(p.pos);
    let mut tf = Transform::from_translation(at)
        .with_rotation(p.rotation())
        .with_scale(Vec3::splat(p.scale));
    let cover = cover2() && is_cover_model(&p.model);
    let (mut cover_variant, mut cover_keep) = (0u8, 0.0f32);
    if cover {
        let (x, y) = (p.pos[0], p.pos[1]);
        let n = cover_noise(x, y, 0.0);
        let n2 = cover_noise(x + 311.0, y - 173.0, 4.0);
        let (h1, h2, h3) = (cover_hash(x, y, 1.0), cover_hash(x, y, 2.0), cover_hash(x, y, 3.0));
        // Height class by patch: short meadow, mid, tall; bare patches keep one tuft in five.
        let fern = p.model.contains("fern");
        let class = if n > 0.35 { if fern { 1.1 } else { 1.35 } } else if n < -0.2 { 0.7 } else { 1.0 };
        let hs = p.scale * class * (0.85 + 0.35 * h1);
        let ws = p.scale * (0.9 + 0.2 * h2) * (0.85 + 0.15 * class);
        tf.scale = Vec3::new(ws, hs, ws);
        tf.rotation = Quat::from_rotation_y(h3 * std::f32::consts::TAU) * tf.rotation;
        cover_variant = ((n2 * 0.5 + 0.5 + (h2 - 0.5) * 0.6).clamp(0.0, 0.999) * COVER_VARIANTS.len() as f32) as u8;
        cover_keep = if (n < -0.55 && h1 > 0.2) || (fern && h2 > 0.6) { 2.0 } else { 0.0 };
    }
    let key = PropKey {
        model: p.model.clone(),
        map: p.map.unwrap_or(layout.map),
        pos: p.pos,
        yaw: p.yaw,
        scale: p.scale,
        kind: p.kind.clone(),
    };
    let mut e = commands.spawn((PlacedProp, CustomModel, key, tf, Visibility::default()));
    if !p.model.is_empty() {
        // `X.opt.glb` (KTX2 textures, LOD scenes; tools/model_opt.py) when it exists, scene `lod` of it.
        let src = prop_lod::opt_model(&p.model);
        e.insert(WorldAssetRoot(
            assets.load(GltfAssetLabel::Scene(lod as usize).from_asset(format!("custom://{src}"))),
        ));
    }
    if lod > 0 {
        if let Some(g) = layout.gain.get(&p.model) {
            e.insert(PropGain(*g));
        }
        if let Some(f) = p.glow.or_else(|| glow::auto_factor(&p.model, &p.kind, p.pos)) {
            e.insert(glow::PropGlow(f.clamp(0.0, 1.0)));
        }
        if p.terrain_rock && std::env::var("WOW_TERRAIN_ROCK").as_deref() != Ok("0") {
            e.insert(terrain_rock::TerrainRock);
        }
        e.observe(make_unlit);
        if (p.kind == "rimcliff" || p.model.contains("cliff") || p.model.contains("rock_ledge")) && cliff_look_on() {
            e.observe(cliff_look);
        }
        return e.id();
    }
    if let Some(def) = layout.flames.get(p.flame.as_deref().unwrap_or(&p.model)) {
        e.insert(flames::FlameSocket::new(def, layout.outdoor(p.map)));
    }
    if let Some(g) = layout.gain.get(&p.model) {
        e.insert(PropGain(*g));
    }
    if let Some(f) = p.glow.or_else(|| glow::auto_factor(&p.model, &p.kind, p.pos)) {
        e.insert(glow::PropGlow(f.clamp(0.0, 1.0)));
    }
    if p.model.contains("grass") {
        let h = (p.pos[0] * 12.9898 + p.pos[1] * 78.233).sin() * 43758.547;
        e.insert(GroundCover(if cover_keep > 1.0 { cover_keep } else { h - h.floor() }));
    }
    if cover {
        if p.model.contains("fern") {
            e.insert(GroundCover(if cover_keep > 1.0 { cover_keep } else { cover_hash(p.pos[0], p.pos[1], 5.0) }));
        }
        e.insert(CoverLook(cover_variant));
    }
    // WOW_TERRAIN_ROCK=0 ignores the flag (A/B against the prop's own material).
    if p.terrain_rock && std::env::var("WOW_TERRAIN_ROCK").as_deref() != Ok("0") {
        e.insert(terrain_rock::TerrainRock);
    }
    e.observe(make_unlit);
    if (p.kind == "rimcliff" || p.model.contains("cliff") || p.model.contains("rock_ledge")) && cliff_look_on() {
        e.observe(cliff_look);
    }
    if p.kind == "ambient" {
        // A WoW flying doodad (bird, butterfly) loops its one animation; ours carries the flight path.
        let clip = assets
            .load(GltfAssetLabel::Animation(0).from_asset(format!("custom://{}", p.model)));
        e.insert(AmbientClip(
            clip,
            (p.pos[0] * 7.31 + p.pos[1] * 3.17).abs() % 6.0,
        ));
        e.observe(loop_ambient_clip);
        // Birds roost at night (butterflies keep flying: they glow-less but small).
        if p.model.contains("bird") {
            e.insert(RoostsAtNight);
        }
    }
    if p.kind == "building" {
        // The village shells (house_*, inn, church) only: crypt/interior pieces keep their own KHR lights.
        if p.model.starts_with("gen/buildings/") {
            e.insert(interior::HomeFlag(p.home.unwrap_or(true)));
            e.observe(interior::tag_interior);
        }
        // A walk-in glTF building: its floor, walls and roof are one trimesh, and its footprint
        // (square, half-width = radius) is the "indoors" test of [`indoors`].
        // The forge's fire and a dim ceiling fill, in the smithy's own frame (tools/smithy_shell.py: forge at Blender (1.68, 2.5)).
        // Other buildings carry their lights in the glb (KHR_lights_punctual, tools/inn_build.py).
        let smithy = p.model.contains("smithy");
        e.with_children(|c| {
            if !smithy {
                return;
            }
            c.spawn((
                PointLight {
                    intensity: 50_000.0,
                    color: Color::srgb(1.0, 0.55, 0.25),
                    range: 14.0,
                    shadow_maps_enabled: false,
                    ..default()
                },
                Transform::from_xyz(1.68, 1.4, -2.5),
            ));
            c.spawn((
                PointLight {
                    intensity: 30_000.0,
                    color: Color::srgb(1.0, 0.85, 0.65),
                    range: 14.0,
                    shadow_maps_enabled: false,
                    ..default()
                },
                Transform::from_xyz(0.0, 3.0, -0.4),
            ));
        });
        let [hx, hz, y0, y1] = p.room.unwrap_or([p.radius, p.radius, -1.0, 8.0]);
        e.insert(Building {
            half: Vec2::new(hx, hz),
            y: (y0, y1),
            yaw: p.yaw,
            occupied: p.home.unwrap_or(true) && p.flame.as_deref() != Some("none"),
        })
        .insert(avian3d::prelude::ColliderConstructorHierarchy::new(
            avian3d::prelude::ColliderConstructor::TrimeshFromMesh,
        ))
        .observe(own_static_bodies)
        .observe(decal_floors);
    } else if matches!(p.kind.as_str(), "rock" | "deadwood") || layout.solid.contains(&p.model) {
        // Walkable like a WoW doodad: the mover stands on any default-layer collider.
        e.insert(avian3d::prelude::ColliderConstructorHierarchy::new(
            avian3d::prelude::ColliderConstructor::TrimeshFromMesh,
        ))
        .observe(own_static_bodies);
    } else if separate_camera_hull(&p.model) {
        // The handles set the box height at the opposite end of the cart,
        // leaving air above the wheels. Use the same hull path as GoArt.
        e.insert(
            avian3d::prelude::ColliderConstructorHierarchy::new(
                avian3d::prelude::ColliderConstructor::ConvexHullFromMesh,
            )
            .with_default_layers(wrathplus_world::collision::camera_layers()),
        )
        .observe(own_static_bodies);
    } else if let Some(r) = trunks::layout_radius(p) {
        // A tree: a cylinder round the trunk only (tools/tree_trunks.py's radius for the model, shared with the server),
        // for every layout tree incl. the dressed and rim pines whose layout `radius` is 0. No canopy, no root drum.
        e.with_children(|c| {
            c.spawn(trunks::bundle(Vec3::ZERO, r, p.scale));
            c.spawn(trunks::camera_bundle(Vec3::ZERO, r, p.scale));
        });
    } else if p.radius > 0.0 && !trunks::never_blocks(p) {
        // A solid trunk or wall the body walks into; terrain still carries the ground.
        let h = (4.0 * p.scale).max(6.0); // tall enough that a jump never clears a scaled-up tree
                                          // The root flare: trees (scaled up past 2) splay roots well past the trunk; a wider, low
                                          // drum keeps the body off them, too tall to step up (the mover steps ~1 yd).
        let roots = (p.scale > 2.0).then(|| (p.radius * 1.7, 2.5_f32));
        e.with_children(|c| {
            c.spawn((
                avian3d::prelude::RigidBody::Static,
                trunks::cylinder_layers(p),
                avian3d::prelude::Collider::cylinder(p.radius / p.scale, h / p.scale),
                Transform::from_translation(Vec3::Y * (h / 2.0 / p.scale)),
            ));
            if let Some((r, rh)) = roots {
                c.spawn((
                    avian3d::prelude::RigidBody::Static,
                    trunks::cylinder_layers(p),
                    avian3d::prelude::Collider::cylinder(r / p.scale, rh / p.scale),
                    Transform::from_translation(Vec3::Y * (rh / 2.0 / p.scale)),
                ));
            }
        });
    }
    e.id()
}

/// On an ambient doodad: its glTF's clip and a start offset in seconds, so neighbours are out of step.
#[derive(Component)]
struct AmbientClip(Handle<AnimationClip>, f32);

fn loop_ambient_clip(
    ready: On<WorldInstanceReady>,
    clips: Query<&AmbientClip>,
    children: Query<&Children>,
    mut players: Query<&mut AnimationPlayer>,
    mut graphs: ResMut<Assets<AnimationGraph>>,
    mut commands: Commands,
) {
    let Ok(AmbientClip(clip, offset)) = clips.get(ready.entity) else {
        return;
    };
    let (graph, node) = AnimationGraph::from_clip(clip.clone());
    let graph = graphs.add(graph);
    for e in children.iter_descendants(ready.entity) {
        if let Ok(mut player) = players.get_mut(e) {
            player.play(node).repeat().seek_to(*offset);
            commands
                .entity(e)
                .insert(AnimationGraphHandle(graph.clone()));
        }
    }
}

/// The mover's sweeps read `Position`/`Rotation` off each collider entity, which only a body carries:
/// give every mesh collider the hierarchy built its own static body.
fn own_static_bodies(
    ready: On<avian3d::prelude::ColliderConstructorHierarchyReady>,
    mut commands: Commands,
    kids: Query<&Children>,
    colliders: Query<(), With<avian3d::prelude::Collider>>,
) {
    for e in kids.iter_descendants(ready.entity) {
        if colliders.contains(e) {
            commands
                .entity(e)
                .insert(avian3d::prelude::RigidBody::Static);
        }
    }
}

/// A walk-in building's floors take ground decals (the unit blob shadow, the selection ring), as a WMO's do: without
/// it a character in a glTF interior (the crypts) stands on the floor with no contact shadow.
fn decal_floors(
    ready: On<avian3d::prelude::ColliderConstructorHierarchyReady>,
    mut commands: Commands,
    kids: Query<&Children>,
    colliders: Query<(), With<avian3d::prelude::Collider>>,
) {
    for e in kids.iter_descendants(ready.entity) {
        if colliders.contains(e) {
            commands.entity(e).insert(wrathplus_world::collision::GroundDecalSurface);
        }
    }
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
    me: Query<&crate::app_core::session::ObjectStore, With<crate::app_core::session::Embodied>>,
    mut was_ghost: Local<bool>,
) {
    let Some(l) = lighting else { return };
    let ghost = me.iter().next().is_some_and(|s| s.0.player_is_ghost());
    let flipped = ghost != *was_ghost;
    *was_ghost = ghost;
    for (cam, has) in &cameras {
        if has && !l.is_changed() && !flipped {
            continue;
        }
        // Before the first light resolve the resource is all zeros: no fog yet.
        if l.fog_end <= 1.0 {
            continue;
        }
        let [r, g, b] = l.fog_color;
        // A ghost walks a dim, cold, close world (WoW's death light), not the zone's day fog.
        let (color, start, end) = if ghost {
            (
                Color::linear_rgb(0.10, 0.12, 0.18),
                4.0,
                l.fog_end.min(70.0),
            )
        } else {
            (Color::linear_rgb(r, g, b), l.fog_start, l.fog_end)
        };
        commands.entity(cam).insert(DistanceFog {
            // Gamma-space bytes, like the props' texels (see `make_unlit`): pass them through raw.
            color,
            directional_light_color: Color::NONE,
            directional_light_exponent: 8.0,
            falloff: FogFalloff::Linear { start, end },
        });
    }
}

/// A flying doodad that is hidden while it is night (birds).
#[derive(Component)]
struct RoostsAtNight;

/// Hide props past the fog end: the terrain there is the flat fog colour (then discarded at the far
/// clip), so a fully fogged tree on the rim would only be a flat cut-out against the sky.
fn cull_far_props(
    lighting: Option<Res<wrathplus_world::lighting::WowLighting>>,
    camera: Query<&GlobalTransform, With<WorldCamera>>,
    mut props: Query<(&Transform, &mut Visibility, Has<RoostsAtNight>, Option<&GroundCover>), With<PlacedProp>>,
    grass: Option<Res<GrassSettings>>,
) {
    let grass = grass.map(|g| *g).unwrap_or_default();
    let (Some(l), Ok(cam)) = (lighting, camera.single()) else {
        return;
    };
    let night = glow::night_factor(l.celestial_dir.y) > 0.5;
    if l.fog_end <= 1.0 {
        for (_, mut v, roost, _) in &mut props {
            if roost {
                v.set_if_neq(if night { Visibility::Hidden } else { Visibility::Inherited });
            }
        }
        return;
    }
    // `WOW_PROP_CULL=k` culls at k x the fog end (A/B): the terrain past the fog end still shows a
    // grey silhouette in rain, so props culled exactly there leave it bare (hub castle hill).
    static K: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    let k = *K.get_or_init(|| std::env::var("WOW_PROP_CULL").ok().and_then(|v| v.parse().ok()).unwrap_or(1.0f32).max(1.0));
    let end = l.fog_end * k;
    let (eye, end2) = (cam.translation(), end * end);
    // layout grass: thinned by the density setting and cut past its distance (`range` is a share of the 300 yd the
    // slider tops out at; at the default 1.0 nothing here changes, the fog end still rules)
    let grass_end2 = (grass.range * 300.0).powi(2);
    for (tf, mut v, roost, cover) in &mut props {
        let d2 = tf.translation.distance_squared(eye);
        let thinned = cover.is_some_and(|c| c.0 >= grass.density || (grass.range < 1.0 && d2 > grass_end2));
        let want = if (roost && night) || d2 > end2 || thinned {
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
    let name = Path::new(&path)
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let forward = (cam.forward().as_vec3() * Vec3::new(1.0, 0.0, 1.0)).normalize_or(Vec3::X);
    let at = player.pos + forward * AHEAD;
    info!("custom_gltf: spawning custom://{name} at {at:?}");
    commands
        .spawn((
            CustomModel,
            WorldAssetRoot(assets.load(GltfAssetLabel::Scene(0).from_asset(format!("custom://{name}")))),
            // Face back toward the player (glTF models face +Z).
            Transform::from_translation(at).looking_to(forward, Vec3::Y),
        ))
        .observe(make_unlit);
}

/// Our models take the world's sun: `unlit = false`, matte, lit by [`sync_model_light`]'s sun and
/// ambient (the WoW doodad shading `ambient + diffuse * N.L`, from `WowLighting`). The WoW shaders
/// light themselves and read the shadow sun only for its shadow map, so that light's illuminance
/// reaches only these `StandardMaterial`s. `WorldTuning::model_light.lit = false` restores the flat
/// unlit base colour (A/B), and `LAB_MODERN=1` hands the whole job to the lab's `modern.rs`.
///
/// Gamma rendering samples the base colour as raw bytes. A linear frame needs the sRGB view
/// from the first material binding, including when an already visible model streams in again.
pub(crate) fn make_unlit(
    ready: On<WorldInstanceReady>,
    children: Query<&Children>,
    handles: Query<&MeshMaterial3d<StandardMaterial>>,
    (gains, prop_glow, mut capped, mut cap_jobs, root_vis, mut glass_set, mut glass_kit, rock_flag, mut rock_kit, mut rock_mats, covers, mut cover_cache, mut cover_meshes, mesh3ds): (Query<&PropGain>, Query<&glow::PropGlow>, Local<std::collections::HashSet<AssetId<Image>>>, ResMut<texcap::CapJobs>, Query<&Visibility>, ResMut<glass::GlassPending>, ResMut<glass::GlassKit>, Query<(), With<terrain_rock::TerrainRock>>, ResMut<terrain_rock::TerrainRockKit>, ResMut<Assets<terrain_rock::TerrainRockMaterial>>, Query<&CoverLook>, Local<CoverCache>, ResMut<Assets<Mesh>>, Query<&Mesh3d>),
    tuning: Option<Res<crate::tuning::WorldTuning>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut images: ResMut<Assets<Image>>,
    mut brightened: ResMut<Brightened>,
    mut lit_set: ResMut<ModelMaterials>,
    mut commands: Commands,
    glow_params: Res<glow::GlowParams>,
    mut glow_set: ResMut<glow::GlowMaterials>,
    swirl_params: Res<swirl::SwirlParams>,
    mut swirl_set: ResMut<swirl::SwirlSet>,
    mat_names: Query<&bevy::gltf::GltfMaterialName>,
    roots: Query<&WorldAssetRoot>,
    assets: Res<AssetServer>,
) {
    let mut glow_meshes = Vec::new();
    let mut swirl_meshes = Vec::new();
    let mut glow_mask_hit = false;
    let glow_factor = prop_glow.get(ready.entity).map(|g| g.0).unwrap_or(1.0);
    let mut retarget: Vec<(Entity, StandardMaterial, [f32; 3])> = Vec::new();
    let gain = gains.get(ready.entity).map_or(1.0, |g| g.0);
    let lit = crate::tuning::WorldTuning::get(&tuning).model_light.lit && !lab_modern();
    // Held weapons and shields (gen/gear, not armour shells) keep a little sheen, so a sword does not melt into the dark plate
    // behind it (PS15: "sword merges with the body"). `LAB_WEAPON_SPEC=0` restores the matte look.
    let is_weapon = std::env::var("LAB_WEAPON_SPEC").as_deref() != Ok("0")
        && roots.get(ready.entity).ok().and_then(|r| r.0.path()).map(|p| p.to_string()).is_some_and(|p| {
            p.contains("gen/gear/") && !["shell", "helmet", "breastplate", "legs", "boots", "gloves", "cloak", "lantern", "skin", "newart_"].iter().any(|k| p.contains(k))
        });
    // Armour plates (chest, legs, boots, gloves, helmet, breastplate shells) take a broad soft sheen, a rougher cousin of the weapons' (render lane
    // round 2; PS16: "armour loses material definition"): metal catches the sun where cloth stays matte. `LAB_PLATE_SPEC=0` restores the matte look.
    let is_plate = std::env::var("LAB_PLATE_SPEC").as_deref() != Ok("0")
        && !is_weapon
        && roots.get(ready.entity).ok().and_then(|r| r.0.path()).map(|p| p.to_string()).is_some_and(|p| {
            p.contains("gen/gear/") && ["chest_shell", "legs_shell", "boots_shell", "gloves_shell", "helmet", "breastplate"].iter().any(|k| p.contains(k))
        });
    let mut n = 0;
    // Images of this prop whose cap is still running on the compute pool (texcap): the prop is hidden until they are back.
    let mut cap_wait: Vec<AssetId<Image>> = Vec::new();
    for e in children.iter_descendants(ready.entity) {
        if let Ok(h) = handles.get(e) {
            if let Some(mut m) = materials.get_mut(&h.0) {
                m.unlit = !lit;
                // Matte painted surfaces: no plastic sheen from a sun this bright.
                m.metallic = 0.0;
                m.perceptual_roughness = 1.0;
                m.reflectance = 0.0;
                if is_weapon {
                    m.perceptual_roughness = 0.38;
                    m.reflectance = 0.65;
                } else if is_plate {
                    m.perceptual_roughness = 0.60;
                    m.reflectance = 0.40;
                }
                lit_set.lit.insert(h.0.id());
                let mname = mat_names.get(e).ok().map(|n| n.0.as_str());
                let swirled = swirl_params.enabled && swirl::claim(&mut swirl_set, &h.0, &mut *m, mname, &assets);
                if swirled {
                    swirl_meshes.push(e);
                }
                if !swirled && glass::enabled() {
                    if mname.is_some_and(glass::is_glass_name) {
                        glass::whole(&mut *m, &mut glass_kit, &mut images);
                    } else if m.metallic_roughness_texture.is_some() {
                        m.metallic = 1.0; // baked glass map (the matte reset above would zero its metal)
                    } else if let Some(gm) = glass::mask_for(&h.0, &assets) {
                        glass_set.queue(&h.0, gm);
                    }
                }
                let mask = if glow_params.enabled && !swirled && m.emissive_texture.is_none() { glow::mask_for(&h.0, &assets) } else { None };
                let masked = mask.is_some();
                glow_mask_hit |= masked;
                if mask.is_some() {
                    m.emissive_texture = mask;
                }
                if glow_params.enabled && !swirled && glow::register(&mut glow_set, h.0.id(), &mut *m, mname, masked) {
                    glow_meshes.push(e);
                    if glow_factor < 0.999 {
                        // The material is shared by every instance of the model: this instance gets its own copy, painted at its factor.
                        if let Some(b) = glow_set.base_of(h.0.id()) {
                            retarget.push((e, m.clone(), [b[0] * glow_factor, b[1] * glow_factor, b[2] * glow_factor]));
                        }
                    }
                }
                if let Some(texture) = &m.base_color_texture {
                    lit_set.views.bind(&mut images, texture.id(), wrathplus_world::modern_lighting::linear_frame());
                }
                let cap = texcap::tex_max();
                for t in [&m.base_color_texture, &m.normal_map_texture, &m.metallic_roughness_texture, &m.emissive_texture, &m.occlusion_texture].into_iter().flatten() {
                    if cap > 0 && !capped.contains(&t.id()) {
                        if let Some(mut img) = images.get_mut(t) {
                            capped.insert(t.id());
                            // alpha-tested base colour (grass, leaves): keep its coverage down the mip chain
                            let cutout = match m.alpha_mode {
                                AlphaMode::Mask(c) if m.base_color_texture.as_ref().is_some_and(|b| b.id() == t.id()) => Some(c),
                                _ => None,
                            };
                            if texcap::sample_compressed(&mut *img) {
                                // KTX2 with its own mips: nothing to cap
                            } else if texcap::async_on() {
                                cap_jobs.queue(t.id(), &mut *img, cap, cutout);
                            } else {
                                texcap::cap_image_cutout(&mut *img, cap, cutout);
                            }
                        }
                    }
                    if cap_jobs.is_pending(t.id()) {
                        cap_jobs.note_user(t.id(), h.0.id());
                        if !cap_wait.contains(&t.id()) {
                            cap_wait.push(t.id());
                        }
                    }
                }
                if gain != 1.0 && brightened.0.insert(h.0.id()) {
                    let c = m.base_color.to_linear();
                    m.base_color =
                        Color::linear_rgba(c.red * gain, c.green * gain, c.blue * gain, c.alpha);
                }
                n += 1;
            }
        }
    }
    if !cap_wait.is_empty() {
        let was = root_vis.get(ready.entity).copied().unwrap_or_default();
        // The prop is no longer hidden while its textures are out: they draw uncapped until the capped ones are back.
        let _ = (was, cap_wait);
    }
    for (e, copy, base) in retarget {
        let h = materials.add(copy);
        glow_set.set_base(h.id(), base);
        lit_set.lit.insert(h.id());
        commands.entity(e).insert(MeshMaterial3d(h));
    }
    // Ground cover: per-instance tint variant (a cached material copy per original and variant), no shadow cast,
    // and the shared meshes get their base-to-tip ramp and up-biased normals once.
    if let Ok(CoverLook(v)) = covers.get(ready.entity) {
        let v = *v;
        for e in children.iter_descendants(ready.entity) {
            if let Ok(h) = handles.get(e) {
                let vh = match cover_cache.mats.get(&(h.0.id(), v)) {
                    Some(vh) => Some(vh.clone()),
                    None => materials.get(&h.0).cloned().map(|mut m| {
                        let f = COVER_VARIANTS[(v as usize) % COVER_VARIANTS.len()];
                        let c = m.base_color.to_linear();
                        m.base_color = Color::linear_rgba(c.red * f[0], c.green * f[1], c.blue * f[2], c.alpha);
                        m.diffuse_transmission = 0.25;
                        let vh = materials.add(m);
                        cover_cache.mats.insert((h.0.id(), v), vh.clone());
                        vh
                    }),
                };
                if let Some(vh) = vh {
                    lit_set.lit.insert(vh.id());
                    commands.entity(e).insert((MeshMaterial3d(vh), bevy::light::NotShadowCaster));
                }
            }
            if let Ok(mh) = mesh3ds.get(e) {
                if cover_cache.meshes.insert(mh.0.id()) {
                    if let Some(mut mesh) = cover_meshes.get_mut(&mh.0) {
                        shape_cover_mesh(&mut *mesh);
                    }
                }
            }
        }
    }
    // Terrain-rock props: last, so it wins over every per-material edit and copy above. One shared material for all of them.
    if rock_flag.contains(ready.entity) {
        let rock_tuning = crate::tuning::WorldTuning::get(&tuning).terrain_rock;
        if let Some(rock) = rock_kit.material(&mut images, &mut rock_mats, &rock_tuning, lit) {
            for e in children.iter_descendants(ready.entity) {
                if handles.contains(e) {
                    commands.entity(e).remove::<MeshMaterial3d<StandardMaterial>>().insert(MeshMaterial3d(rock.clone()));
                }
            }
        }
    }
    if !swirl_meshes.is_empty() {
        commands.entity(ready.entity).insert(swirl::SwirlProp::new(swirl_meshes));
    }
    if !glow_meshes.is_empty() {
        let scene = roots.get(ready.entity).ok().and_then(|r| r.0.path()).map_or_else(|| format!("{:?}", ready.entity), |p| p.to_string());
        let glow_scene_is_lantern = scene.contains("lantern");
        info!(
            "glow: {} {} meshes, {}",
            scene,
            glow_meshes.len(),
            if glow_mask_hit { "mask" } else { "name" }
        );
        commands.entity(ready.entity).insert(glow::GlowBuilding {
            meshes: glow_meshes,
            halo_size: if glow_scene_is_lantern { 1.6 } else { 2.5 },
            factor: glow_factor,
            ..default()
        });
    }
    info!(
        "custom_gltf: scene ready, {n} materials ({})",
        if lit { "lit by the world sun" } else { "unlit" }
    );
}

/// LAB_CLIFF_LOOK=1 (default off): far rim cliffs get welded smooth normals and a neutral-warm shadow fill.
fn cliff_look_on() -> bool {
    std::env::var("LAB_CLIFF_LOOK").as_deref() == Ok("1")
}

/// The cliff kit glbs are triangle soup (no shared vertices, normals ~ face normals), so every Tripo facet shows.
/// Weld by position, sum angle-weighted face normals (faces within ~60 deg of each other only), and write them back.
/// Then tint the instance's material toward sky blue by its distance from the camera (aerial perspective).
fn cliff_look(
    ready: On<WorldInstanceReady>,
    children: Query<&Children>,
    meshes_q: Query<&Mesh3d>,
    mats_q: Query<&MeshMaterial3d<StandardMaterial>>,
    xf: Query<&GlobalTransform>,
    cam: Query<&GlobalTransform, With<WorldCamera>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut done: Local<std::collections::HashSet<AssetId<Mesh>>>,
    mut buckets: Local<std::collections::HashMap<(AssetId<StandardMaterial>, u8), Handle<StandardMaterial>>>,
    mut lit_set: ResMut<ModelMaterials>,
    mut commands: Commands,
) {
    use bevy::mesh::{Indices, VertexAttributeValues as V};
    let dist = match (xf.get(ready.entity), cam.single()) {
        (Ok(a), Ok(c)) => a.translation().distance(c.translation()),
        _ => 300.0,
    };
    let t = ((dist - 60.0) / 260.0).clamp(0.0, 1.0);
    let t = t * t * (3.0 - 2.0 * t);
    let bucket = (t * 6.0).round() as u8;
    for e in children.iter_descendants(ready.entity) {
        if let Ok(Mesh3d(h)) = meshes_q.get(e) {
            if done.insert(h.id()) {
                if let Some(mut m) = meshes.get_mut(h) {
                    let pos: Vec<[f32; 3]> = match m.attribute(Mesh::ATTRIBUTE_POSITION) {
                        Some(V::Float32x3(v)) => v.clone(),
                        _ => continue,
                    };
                    let idx: Vec<u32> = match m.indices() {
                        Some(Indices::U32(i)) => i.clone(),
                        Some(Indices::U16(i)) => i.iter().map(|&x| x as u32).collect(),
                        None => (0..pos.len() as u32).collect(),
                    };
                    let key = |p: &[f32; 3]| [(p[0] * 50.0).round() as i32, (p[1] * 50.0).round() as i32, (p[2] * 50.0).round() as i32];
                    let mut ids = std::collections::HashMap::new();
                    let weld: Vec<usize> = pos.iter().map(|p| { let n = ids.len(); *ids.entry(key(p)).or_insert(n) }).collect();
                    let tri_n = |t: &[u32]| {
                        let (a, b, c) = (Vec3::from(pos[t[0] as usize]), Vec3::from(pos[t[1] as usize]), Vec3::from(pos[t[2] as usize]));
                        (b - a).cross(c - a)
                    };
                    let mut acc = vec![Vec3::ZERO; ids.len()];
                    for t in idx.chunks_exact(3) {
                        let n = tri_n(t); // area-weighted
                        for &v in t { acc[weld[v as usize]] += n; }
                    }
                    let mut out = vec![[0.0, 1.0, 0.0]; pos.len()];
                    let mut sm = vec![Vec3::ZERO; pos.len()];
                    // crease: a vertex takes the welded normal only if its own face agrees within ~60 deg
                    for t in idx.chunks_exact(3) {
                        let f = tri_n(t).normalize_or_zero();
                        for &v in t {
                            let w = acc[weld[v as usize]].normalize_or_zero();
                            sm[v as usize] = if f.dot(w) > 0.5 { w } else { f };
                        }
                    }
                    for (o, s) in out.iter_mut().zip(&sm) { *o = s.to_array(); }
                    m.insert_attribute(Mesh::ATTRIBUTE_NORMAL, out);
                }
            }
        }
        {
            if let Ok(MeshMaterial3d(mh)) = mats_q.get(e) {
                let k = (mh.id(), bucket);
                let nh = buckets.entry(k).or_insert_with(|| {
                    let mut m = materials.get(mh).cloned().unwrap_or_default();
                    // Shadow-side lift: sky fill scaled by the albedo (emissive * emissive_texture), so noon rock never goes near-black.
                    if m.emissive_texture.is_none() {
                        m.emissive_texture = m.base_color_texture.clone();
                        m.emissive = LinearRgba::rgb(0.27, 0.25, 0.22) * (1.0 - t) // neutral-warm sky fill; far ridges (t=1) unchanged;
                    }
                    let h = materials.add(m);
                    lit_set.lit.insert(h.id());
                    h
                }).clone();
                commands.entity(e).insert(MeshMaterial3d(nh));
            }
        }
    }
}

fn lab_modern() -> bool {
    std::env::var("LAB_MODERN").as_deref() == Ok("1")
}

/// Every glTF material [`make_unlit`] has seen: the ones the lighting lever flips.
#[derive(Resource, Default)]
pub(crate) struct ModelMaterials {
    lit: std::collections::HashSet<AssetId<StandardMaterial>>,
    views: base_color::Views,
}

/// The fallback sun when no shadow sun exists (Classic profile): same direction and colour, no shadow map.
#[derive(Component)]
struct ModelSun;

/// Camera exposure is Bevy's default EV100 9.7: one unit of output is about 998 lux.
const LUX_PER_UNIT: f32 = 998.0;
/// Bevy's diffuse BRDF at roughness 1 returns about 0.425 of albedo x N.L per 1/pi of illuminance
/// (measured by the lab's `modern.rs`: 2.0 gives 0.85); this lifts a unit sun to the WoW shader's
/// `diffuse * N.L`.
const SUN_UNITS: f32 = 2.0 / 0.85;
/// Bevy's ambient reaches a matte texel at about 0.4 of the colour set (measured on the lab zone
/// against the sunlit side), so lift it to the WoW shader's `ambient * tex`.
const AMBIENT_UNITS: f32 = 2.5;
/// The linear HDR frame's share of the Bevy light (see `sync_model_light`); terrain.wesl divides it back out.
const LINEAR_LIGHT: f32 = 0.7;

/// The WoW model shader clamps `ambient + diffuse * N.L` at 1; Bevy does not, so a sunlit face
/// would go past white. Scale sun and ambient together so their brightest channel peaks at 1.
fn clamp_scale(ambient: [f32; 3], diffuse: [f32; 3], ambient_gain: f32, sun_gain: f32) -> f32 {
    let peak = (0..3)
        .map(|i| ambient[i] * ambient_gain.max(0.0) + diffuse[i] * sun_gain.max(0.0))
        .fold(0.0_f32, f32::max);
    1.0 / peak.max(1.0)
}

/// Light our models with the world sun: the sun's direction and colours follow `WowLighting`
/// (time of day), the ambient colour feeds `GlobalAmbientLight`. A live-tuned `lit` flips every
/// model material between lit and unlit.
/// Live character rim/form/spec sliders (`WorldTuning::model_light`) into the M2 light table.
fn sync_m2_look(tuning: Option<Res<crate::tuning::WorldTuning>>, mut look: ResMut<wrathplus_world::lighting::M2Look>) {
    let t = crate::tuning::WorldTuning::get(&tuning).model_light;
    let want = wrathplus_world::lighting::M2Look { rim: t.rim, form: t.form, spec: t.spec }.with_env();
    if *look != want {
        *look = want;
    }
}

/// Live grade sliders (`WorldTuning::model_light` brightness/saturation/warmth/contrast) into the
/// world view's final combine; `WOW_GRADE` wins for A/B.
fn sync_grade(
    tuning: Option<Res<crate::tuning::WorldTuning>>,
    mut grade: ResMut<wrathplus_world::ffx_glow::FfxGrade>,
    mut glow: ResMut<wrathplus_world::ffx_glow::FfxGlowMult>,
) {
    use wrathplus_world::ffx_glow::FfxGrade;
    let t = crate::tuning::WorldTuning::get(&tuning).model_light;
    if glow.0 != t.glow {
        glow.0 = t.glow;
    }
    let want = FfxGrade::env().unwrap_or(FfxGrade([t.brightness, t.saturation, t.warmth, t.contrast]));
    if *grade != want {
        *grade = want;
    }
}

fn sync_model_light(
    mut commands: Commands,
    tuning: Option<Res<crate::tuning::WorldTuning>>,
    lighting: Option<Res<wrathplus_world::lighting::WowLighting>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    set: Res<ModelMaterials>,
    mut ambient: ResMut<bevy::light::GlobalAmbientLight>,
    mut hemi: ResMut<HemiAmbient>,
    mut shadow_suns: Query<&mut DirectionalLight, Without<ModelSun>>,
    mut own: Query<(Entity, &mut DirectionalLight, &mut Transform), With<ModelSun>>,
    mut last: Local<Option<bool>>,
    inside: Res<CustomIndoors>,
    map: Option<Res<wrathplus_world::world_map::CurrentMap>>,
    sky: Option<Res<wrathplus_world::sky::PaintedSky>>,
    mut dry: Local<std::collections::HashMap<AssetId<StandardMaterial>, (f32, f32)>>,
    mut last_wet: Local<f32>,
) {
    let t = crate::tuning::WorldTuning::get(&tuning).model_light;
    let indoors = inside.inside;
    let wet_k = if indoors { 0.0 } else { sky.as_ref().map_or(0.0, |s| s.wet.clamp(0.0, 1.0)) };
    // Wet roofs and cobbles go glossy (render lane round 2; PS16: "no wet response on roofs and cobbles"): in rain the matte
    // props (roughness 1) drop toward 0.5 and take a little reflectance, so the sun and sky catch on up-facing faces; dry values
    // are kept and restored when it stops. Skipped while the wetness has not moved.
    if (wet_k - *last_wet).abs() > 0.02 || (wet_k == 0.0 && *last_wet != 0.0) {
        *last_wet = wet_k;
        for id in &set.lit {
            if let Some(mut m) = materials.get_mut(*id) {
                let (r0, f0) = *dry.entry(*id).or_insert((m.perceptual_roughness, m.reflectance));
                // Only the fully matte painted surfaces take the wet gloss; weapons, glass and metals keep their own values.
                if r0 >= 0.95 {
                    m.perceptual_roughness = r0 - 0.45 * wet_k;
                    m.reflectance = f0 + 0.32 * wet_k;
                }
            }
        }
    }
    // Wet props read darker: rain takes up to 10% off the sun and ambient (outdoors only).
    let wet = if indoors { 1.0 } else { 1.0 - 0.1 * wet_k };
    // Our dungeon interiors (crypt 901, spire 902) take their own Light row's ambient (dark, cool), not the village's warm fixed one.
    let warm_indoors = indoors && !map.is_some_and(|m| matches!(m.0, 901 | 902));
    if *last != Some(t.lit) {
        *last = Some(t.lit);
        for id in &set.lit {
            if let Some(mut m) = materials.get_mut(*id) {
                m.unlit = !t.lit;
            }
        }
    }
    let Some(l) = lighting.filter(|l| t.lit && l.fog_end > 1.0) else {
        // Off (or no light resolved yet): leave no sun of ours behind, and the shadow sun back at 0.
        for (e, ..) in &own {
            commands.entity(e).despawn();
        }
        if !t.lit {
            for mut sun in &mut shadow_suns {
                if sun.shadow_maps_enabled {
                    sun.illuminance = 0.0;
                }
            }
        }
        return;
    };
    // The linear HDR frame (`modern_lighting::linear_frame`, the default on our map): the Light.dbc colours are gamma
    // bytes, so the sun, ambient and hemisphere light are decoded, as the albedo is (`hdr.rs`), and the frame matches the
    // gamma one where lights and albedo multiply. The gamma frame takes the raw bytes as before.
    // Hue kept: the brightest channel is decoded and the others scale with it. A per-channel decode turns the dusk sun red
    // and the bluish rain light near black (seen in client, 2026-12-14).
    let night = glow::night_factor(l.celestial_dir.y);
    let dec = |c: [f32; 3]| {
        if !wrathplus_world::modern_lighting::linear_frame() {
            return c;
        }
        let d = |v: f32| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
        let m = c[0].max(c[1]).max(c[2]);
        let hue = if m > 0.0 { d(m) / m } else { 0.0 };
        let lin = c.map(|v| v * hue);
        // Moonlight dim and neutral-cool, not the night rows' teal: at night the colour goes most of the way to its own
        // luminance with a faint blue (plants stay green-dark, lantern pools stay the warm accent).
        let y = 0.2126 * lin[0] + 0.7152 * lin[1] + 0.0722 * lin[2];
        let k = 0.75 * night;
        [0, 1, 2].map(|i| lin[i] * (1.0 - k) + y * [0.92, 0.97, 1.12][i] * k)
    };
    let color = |c: [f32; 3], k: f32| { let c = dec(c); Color::linear_rgb(c[0] * k, c[1] * k, c[2] * k) };
    // Day fill (`[model_light] day_fill`): shaded faces get only the ambient, and at the zone's own ambient a wall in
    // shade sat near black at noon (ChatGPT on the castle: "darkest values only in recesses, stronger sky fill").
    // Weighted by the sun's strength, so night keeps its dark ambient.
    let sun_peak = l.diffuse.iter().copied().fold(0.0_f32, f32::max);
    let day = ((sun_peak - 0.25) / 0.30).clamp(0.0, 1.0);
    let ambient_gain = t.ambient_gain.max(0.0) * (1.0 + t.day_fill.max(0.0) * day * day * (3.0 - 2.0 * day));
    let k = clamp_scale(l.ambient, l.diffuse, ambient_gain, t.sun_gain);
    // The gains and the clamp scale `k` multiply gamma values; on the linear HDR frame a gamma scale `s` is `s^2.4` of light.
    // On the linear frame the Bevy-lit props, grass and water also take 0.7 of that light: they read pale against the
    // ground at the same light (the terrain shader takes the 0.7 back, terrain.wesl `pbr_gain`).
    let lin_s = |s: f32| if wrathplus_world::modern_lighting::linear_frame() { s.max(0.0).powf(2.4) * LINEAR_LIGHT } else { s };
    let lux = SUN_UNITS
        * std::f32::consts::PI
        * LUX_PER_UNIT
        * lin_s(t.sun_gain.max(0.0) * k * if indoors { INDOOR_SUN } else { 1.0 } * wet)
        // The moon is a dim key on the linear frame: a quarter of the night row's light, so wet streets are not floodlit
        // and the lanterns carry the night.
        * if wrathplus_world::modern_lighting::linear_frame() { 1.0 - 0.75 * night } else { 1.0 };
    let mut shadow_sun = false;
    for mut sun in &mut shadow_suns {
        if sun.shadow_maps_enabled {
            shadow_sun = true;
            sun.illuminance = lux;
            sun.color = color(l.diffuse, 1.0);
        }
    }
    let travel = l.sun_dir.try_normalize().unwrap_or(Vec3::NEG_Y);
    let rot = Quat::from_rotation_arc(Vec3::NEG_Z, travel);
    if shadow_sun {
        for (e, ..) in &own {
            commands.entity(e).despawn();
        }
    } else if let Ok((_, mut sun, mut tf)) = own.single_mut() {
        sun.illuminance = lux;
        sun.color = color(l.diffuse, 1.0);
        tf.rotation = rot;
    } else if own.is_empty() {
        commands.spawn((
            ModelSun,
            DirectionalLight {
                illuminance: lux,
                color: color(l.diffuse, 1.0),
                shadow_maps_enabled: false,
                ..default()
            },
            Transform::from_rotation(rot),
        ));
    }
    let want = if warm_indoors {
        INDOOR_AMBIENT_COLOR
    } else {
        color(l.ambient, 1.0)
    };
    let brightness =
        LUX_PER_UNIT * AMBIENT_UNITS * lin_s(if warm_indoors { t.ambient_gain.max(0.0) * 0.6 } else { ambient_gain * k * wet });
    // Hemisphere ambient (`[model_light] hemi`): part of the flat ambient moves into a directional term carried by the
    // camera's diffuse environment cube (glass.rs): cool sky on up-facing faces, warm ground bounce on down-facing ones,
    // warm light from the sun's side when it is low. Day only, outdoors only.
    let h = if warm_indoors || indoors { 0.0 } else { t.hemi.clamp(0.0, 1.0) * day };
    let brightness = brightness * (1.0 - 0.35 * h);
    let toward = -travel;
    let low = 1.0 - ((toward.y - 0.15) / 0.45).clamp(0.0, 1.0);
    let (la, ld) = (dec(l.ambient), dec(l.diffuse));
    let want_hemi = HemiAmbient {
        up: [0, 1, 2].map(|i| la[i] * [0.90, 0.97, 1.14][i] * brightness * 0.9 * h),
        down: [0, 1, 2].map(|i| (la[i] + ld[i] * toward.y.max(0.0)) * [0.50, 0.44, 0.34][i] * brightness * 0.24 * h),
        side: [0, 1, 2].map(|i| ld[i] * brightness * 0.55 * h * low),
        sun: Vec3::new(toward.x, 0.0, toward.z).try_normalize().unwrap_or(Vec3::X),
    };
    if *hemi != want_hemi {
        *hemi = want_hemi;
    }
    if ambient.color != want || ambient.brightness != brightness {
        ambient.color = want;
        ambient.brightness = brightness;
    }
}

/// The directional part of the prop and building ambient, in the units `GlobalAmbientLight` colour times brightness
/// uses: light on up-facing faces, on down-facing faces, and on faces turned to the sun's compass side.
#[derive(Resource, Default, Clone, Copy, PartialEq)]
pub struct HemiAmbient {
    pub up: [f32; 3],
    pub down: [f32; 3],
    pub side: [f32; 3],
    pub sun: Vec3,
}

/// Set while the Character window shows its paper doll: a second follower of the player's body, on its
/// own, dressed from the player's gear and look, in the stand clip, weapons sheathed, facing a fixed
/// way (WoW's `PlayerModel` is its own model, not the world's player).
#[derive(Resource, Default)]
pub struct PaperDollWanted(pub bool);

/// On the paper doll's follower.
#[derive(Component)]
pub struct PaperDollBody;

/// Keep one [`PaperDollBody`] beside the player's own follower while [`PaperDollWanted`], none otherwise.
fn sync_doll(
    mut commands: Commands,
    assets: Res<AssetServer>,
    wanted: Res<PaperDollWanted>,
    me: Query<Entity, With<crate::app_core::session::SelfPlayer>>,
    followers: Query<(Entity, &Follower, Has<PaperDollBody>)>,
) {
    let Ok(me) = me.single() else { return };
    let real = followers
        .iter()
        .find(|(_, f, d)| !d && f.unit == me)
        .map(|x| x.1);
    for (e, f, doll) in &followers {
        if doll && (!wanted.0 || real.is_none_or(|r| r.src != f.src)) {
            commands.entity(e).despawn();
        }
    }
    let Some(real) = real.filter(|_| wanted.0) else {
        return;
    };
    if followers
        .iter()
        .any(|(_, f, d)| d && f.unit == me && f.src == real.src)
    {
        return;
    }
    commands
        .spawn((
            CustomModel,
            PaperDollBody,
            Follower {
                unit: me,
                src: real.src.clone(),
                k: real.k,
                player: None,
                base: None,
                over: None,
                fades: Vec::new(),
                swing: false,
                lower: Vec::new(),
                twist: None,
                saddle: None,
                hips: None,
                cer: [None, None],
                rear: None,
                left_arm: Vec::new(),
                step: None,
            },
            WorldAssetRoot(assets.load(GltfAssetLabel::Scene(0).from_asset(real.src.clone()))),
            Transform::default(),
        ))
        .observe(make_unlit)
        .observe(hide_spares_and_find_player);
}

/// Studio (`WOW_CAPTURE=studio`): hold every glTF follower on one clip at a fraction of its length, paused, so a
/// contact sheet can ask for "Run at 0.25". `None` = the unit's own clip driver, as in the game.
/// `clips` is filled with the clips of the first follower that has loaded them (name, seconds), for the sheet labels.
#[derive(Resource, Default)]
pub struct StudioPose {
    /// Candidate clip names (the first the file has is held) and the fraction of its length.
    pub pose: Option<(Vec<String>, f32)>,
    pub clips: Vec<(String, f32)>,
    /// The candidate that matched, as of the last frame.
    pub matched: Option<String>,
}

fn studio_name(n: &str) -> &'static str {
    static NAMES: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    let mut v = NAMES.lock().unwrap();
    if let Some(s) = v.iter().find(|s| **s == n) {
        return s;
    }
    let s: &'static str = Box::leak(n.to_string().into_boxed_str());
    v.push(s);
    s
}

/// On a unit: it has a glTF follower, chosen for this display (a GM `.npc set model` changes it).
#[derive(Component)]
pub(crate) struct Dressed(Option<u32>);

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
    /// The full-body clip playing, from the driver's base id.
    base: Option<&'static str>,
    /// The upper-body clip over it, from the driver's masked overlay id (a swing or cast while
    /// moving).
    over: Option<&'static str>,
    /// Clip weights fading in or out: node, weight, target, rate per second.
    fades: Vec<(AnimationNodeIndex, f32, f32, f32)>,
    /// Alternates Attack1 and Attack2 from one swing to the next.
    swing: bool,
    /// The scene's joints, split at the spine: the overlay's mask leaves the lower ones to the base.
    lower: Vec<AnimationTargetId>,
    /// The joints the strafe counter-twist turns back toward the aim (the M2's SpineLow and Head).
    twist: Option<(Entity, Entity)>,
    /// A mount's `Saddle` joint and its rotation in the follower's frame at rest ([`crate::mount_seat`]).
    saddle: Option<(Entity, Quat)>,
    /// The hips joint a rider seats on a saddle.
    hips: Option<Entity>,
    /// The draw/stow ceremony playing per arm (right, left): its clip and the swap timer ([`spells::Ceremony`]).
    cer: [Option<spells::Ceremony>; 2],
    /// Seconds into a mount's rear (MountSpecial, anim 94). The mount files carry only Idle/Walk/Run, so
    /// [`follow_units`] pitches the whole body instead.
    rear: Option<f32>,
    /// The left shoulder's joints, which a right-arm ceremony clip leaves to the left arm's own ([`LEFT_ARM`]).
    left_arm: Vec<AnimationTargetId>,
    /// The gait clip and half-cycle (0 or 1) last stepped on: each change is one footstep ([`step_edge`]).
    step: Option<(&'static str, u8)>,
}

/// The `anim_id` of a footstep this module fires itself. A dressed unit's hidden M2 may have no `$FSD` keys
/// or no model at all, and its clock is not the glTF's feet, so [`crate::sound`] hears only these from it.
pub(crate) const GLTF_STEP: u16 = u16::MAX;

/// A gait clip's two footfalls per cycle: true when the unit crossed into the other half of `name`'s cycle
/// (`seek` seconds into a `dur` s clip). `name` None (not walking on the ground) forgets the phase.
fn step_edge(
    last: &mut Option<(&'static str, u8)>,
    name: Option<&'static str>,
    seek: f32,
    dur: f32,
) -> bool {
    let Some(name) = name.filter(|_| dur > 0.0) else {
        *last = None;
        return false;
    };
    let half = ((seek / dur * 2.0).floor() as i64).rem_euclid(2) as u8;
    // Setting off plants a foot at once (a 4 yd walk must not be all silence before the first half cycle);
    // a clip switch (Walk to Run) restarts the phase without a step.
    last.replace((name, half)).is_none_or(|(n, h)| n == name && h != half)
}

/// A glTF file's clips as one graph: a full-body node per clip for the driver's base, and an
/// upper-body node (masked off [`LOWER`]) added the first time a clip plays as an overlay
/// ([`ClipGraph::overlay`]); `masked` once that group is filled.
struct ClipGraph {
    graph: Handle<AnimationGraph>,
    full: std::collections::HashMap<String, AnimationNodeIndex>,
    /// Every clip by name, for the overlay nodes made on demand.
    clips: std::collections::HashMap<String, Handle<AnimationClip>>,
    upper: std::collections::HashMap<String, AnimationNodeIndex>,
    masked: bool,
    /// The upper-body clips again, without the left arm's joints: a right-arm ceremony beside a left-arm one.
    upper_nl: std::collections::HashMap<String, AnimationNodeIndex>,
    left_masked: bool,
    /// Each clip's length in seconds.
    dur: std::collections::HashMap<String, f32>,
}

impl ClipGraph {
    /// `name`'s upper-body node (`nl`: also without the left arm), added on first use. Bevy's
    /// `animate_targets` walks every graph node for every joint, so the 103-clip hero body pays
    /// for 103 nodes instead of 309. `WOW_GLTF_EAGER_OVERLAYS=1` adds them all up front.
    fn overlay(
        &mut self,
        graphs: &mut Assets<AnimationGraph>,
        name: &str,
        nl: bool,
    ) -> Option<AnimationNodeIndex> {
        let map = if nl { &mut self.upper_nl } else { &mut self.upper };
        if let Some(&node) = map.get(name) {
            return Some(node);
        }
        let clip = self.clips.get(name)?.clone();
        let mut g = graphs.get_mut(&self.graph)?;
        let mask = if nl { 1 << LOWER | 1 << LEFT_ARM } else { 1 << LOWER };
        let root = g.root;
        let node = g.add_clip_with_mask(clip, mask, 1.0, root);
        map.insert(name.to_string(), node);
        Some(node)
    }
}

/// Per glTF file: its handle and, once it loads, its [`ClipGraph`].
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
    stores: Query<&crate::app_core::session::ObjectStore>,
    catalog: Option<Res<crate::hero_look::HeroCatalog>>,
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
            wrathplus_protocol::EntityKind::Unit => match npc_source(&catalog, stores.get(unit).ok())
                .or_else(|| display_source(net.display_id))
            {
                Some((s, k)) if gt.translation() != Vec3::ZERO => (unit_anim::model(s), k),
                _ => continue,
            },
            // The catalog's base for the player's race and gender, else PLAYER_ENV.
            // A race and gender the catalog marks `wow_model` keeps its M2 (WoW's skeleton, CharSections
            // skin and equipment geosets): no glTF over it.
            wrathplus_protocol::EntityKind::Player
                if attached && wow_model(&catalog, stores.get(unit).ok()) =>
            {
                continue
            }
            wrathplus_protocol::EntityKind::Player if attached => {
                match (catalog_base(&catalog, stores.get(unit).ok()), &players) {
                    (Some(b), _) => (b, UNIT_SCALE),
                    (None, Some(p)) => (p.clone(), UNIT_SCALE),
                    (None, None) => continue,
                }
            }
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
                    base: None,
                    over: None,
                    fades: Vec::new(),
                    swing: false,
                    lower: Vec::new(),
                    twist: None,
                    saddle: None,
                    hips: None,
                    cer: [None, None],
                    rear: None,
                    left_arm: Vec::new(),
                step: None,
                },
                WorldAssetRoot(assets.load(GltfAssetLabel::Scene(0).from_asset(src))),
                Transform::default(),
            ))
            .observe(make_unlit)
            .observe(hide_spares_and_find_player);
        commands.entity(unit).insert(Dressed(net.display_id));
    }
}

/// The mount rear: length (s), peak pitch (rad) and hind-hoof hinge (model units behind the origin).
const REAR_SECS: f32 = 1.8;
const REAR_PITCH: f32 = 0.6;
const REAR_PIVOT: f32 = -1.2;

/// Track each unit's pose and drop followers whose unit left. In `PostUpdate` before propagation,
/// from a root unit's own `Transform`: its `GlobalTransform` is last frame's until then, which left
/// the body a frame behind every turn.
#[allow(clippy::type_complexity)]
fn follow_units(
    mut commands: Commands,
    mut followers: Query<(Entity, &Follower, &mut Transform, Has<PaperDollBody>)>,
    units: Query<
        (
            &Transform,
            &GlobalTransform,
            Option<&ChildOf>,
            Option<&crate::app_core::session::ObjectStore>,
            Has<crate::entities::mount::MountBody>,
            Option<&crate::app_core::state::CollisionHeight>,
            Option<&crate::entities::mount::MountChild>,
        ),
        Without<Follower>,
    >,
    joints: Query<(&Transform, Option<&ChildOf>), Without<Follower>>,
    rigs: Query<&wrathplus_world::rig_anim::RigPose>,
    globals: Query<&GlobalTransform>,
    tuning: Option<Res<crate::tuning::WorldTuning>>,
) {
    let (seat, anim) = {
        let t = crate::tuning::WorldTuning::get(&tuning);
        (t.seat, t.anim)
    };
    // Saddled mount followers by their mount unit, and the riders to seat on them once all are placed.
    let mut saddles = std::collections::HashMap::new();
    let mut riders = Vec::new();
    for (e, f, mut tf, doll) in &mut followers {
        let Ok((local, gt, parent, store, is_mount, height, mount_child)) = units.get(f.unit)
        else {
            commands.entity(e).despawn();
            continue;
        };
        // A root unit from its own Transform; a child (a mount under its rider) composed onto its
        // root parent's, so it is this frame's too.
        let world = match parent.map(|p| units.get(p.parent())) {
            None => *local,
            Some(Ok((pl, _, None, ..))) => pl.mul_transform(*local),
            Some(_) => gt.compute_transform(), // shortcut: deeper nesting lags a frame
        };
        let (mut scale, rot, mut at) = (world.scale, world.rotation, world.translation);
        let mut k = f.k;
        if doll {
            // Alone high above the world (the booth camera sees only its layer), so the player's
            // running never moves it under the camera; a fixed way round (the camera turns, not the body).
            let k = k * if is_hero(&f.src) {
                anim.hero_scale
            } else {
                1.0
            };
            *tf = Transform::from_translation(Vec3::new(0.0, 3000.0, 0.0))
                .with_rotation(Quat::from_rotation_y(std::f32::consts::PI))
                .with_scale(Vec3::splat(scale.x * k));
            continue;
        }
        if is_hero(&f.src) {
            k *= anim.hero_scale;
        }
        if is_mount && f.saddle.is_some() {
            // Authored in hero model units: the rider's scale, not the display's creature size or MOUNT_K.
            scale /= local.scale.x.max(0.001);
            k *= anim.hero_scale;
        } else if is_mount {
            k *= seat.mount_k;
        } else if store.is_some_and(|s| s.0.unit_mount_display_id() != 0) {
            // The rider sits on the mount's back: hips at the saddle, not on the ground (a mount
            // file without a Saddle joint; a saddled one re-seats the rider below).
            at.y += (seat.wolf_back * seat.mount_k - seat.hero_hips * UNIT_SCALE) * scale.x;
            if let (Some(m), Some(hips)) = (mount_child, f.hips) {
                riders.push((e, m.0, hips));
            }
        } else if let Some((hips, under)) = match f.base {
            Some("Swim") => Some((seat.swim_hips, 0.1)), // crawl: the back at the surface
            Some("SwimIdle") => Some((seat.swim_idle_hips, 0.35)), // treading: the shoulders out
            _ => None,
        } {
            // A surface swimmer's unit sits SWIM_SEAT x its collision height under the water
            // (measured: y 17.32 under a 19.0 surface at h 2.03); lift the clip's hips to `under`.
            let h = height.map_or(2.0, |h| h.0);
            at.y += seat.swim_seat * h - (hips * UNIT_SCALE + under) * scale.x;
        }
        // M2s face Bevy -Z after `wow_to_bevy`; glTF models face +Z.
        let yaw = rot * Quat::from_rotation_y(std::f32::consts::PI);
        let (mut rot, mut at) = (yaw, at);
        if let (true, Some(t)) = (is_mount, f.rear) {
            // Forehand up and back down on a half sine, hinged at the hind hooves (z < 0 behind a +Z model).
            rot = yaw
                * Quat::from_rotation_x(-REAR_PITCH * (std::f32::consts::PI * t / REAR_SECS).sin());
            let pivot = Vec3::new(0.0, 0.0, REAR_PIVOT) * (scale.x * k);
            at += yaw * pivot - rot * pivot;
        }
        *tf = Transform::from_translation(at)
            .with_rotation(rot)
            .with_scale(Vec3::splat(scale.x * k));
        if let (true, Some(s)) = (is_mount, f.saddle) {
            saddles.insert(f.unit, (*tf, e, s));
        }
    }
    // Riders on a saddled mount: hips on the Saddle joint, this frame's pose of both (after the clips).
    let get = |e| {
        joints
            .get(e)
            .ok()
            .map(|(t, p)| (*t, p.map(ChildOf::parent)))
    };
    for (rider, mount, hips) in riders {
        let Some(&(mount_tf, mount_e, (saddle, rest))) = saddles.get(&mount) else {
            // A stock M2 mount (a flying mount has no glTF): the rider's hips go on the mount's
            // attachment-0 seat anchor, which the hidden M2 rig is rooted on (`0x60ce70`), so the
            // rider follows the mount's wing beats instead of a fixed height.
            let Ok((_, f, _, _)) = followers.get(rider) else {
                continue;
            };
            let Some(anchor) = rigs
                .get(f.unit)
                .ok()
                .map(|r| r.joints_root)
                .filter(|&a| a != f.unit)
            else {
                continue;
            };
            let (Ok(seat_gt), Some(hips_tf)) = (
                globals.get(anchor),
                crate::mount_seat::in_root(hips, rider, get),
            ) else {
                continue;
            };
            if let Ok((_, _, mut tf, _)) = followers.get_mut(rider) {
                let (base, k) = (tf.rotation, tf.scale.x);
                let at = Transform::from_translation(seat_gt.translation());
                *tf = crate::mount_seat::seat(
                    &Transform::IDENTITY,
                    &at,
                    Quat::IDENTITY,
                    hips_tf.translation,
                    base,
                    k,
                    0.0,
                );
            }
            continue;
        };
        let (Some(saddle_tf), Some(hips_tf)) = (
            crate::mount_seat::in_root(saddle, mount_e, get),
            crate::mount_seat::in_root(hips, rider, get),
        ) else {
            continue;
        };
        if let Ok((_, _, mut tf, _)) = followers.get_mut(rider) {
            let base = tf.rotation;
            let k = tf.scale.x;
            *tf = crate::mount_seat::seat(
                &mount_tf,
                &saddle_tf,
                rest,
                hips_tf.translation,
                base,
                k,
                seat.hips_lift,
            );
        }
    }
}

/// An M2 rider (no follower: a `wow_model` race and gender) on a saddled glTF mount. Its rig's frame
/// is the seat anchor under the hidden mount M2's attachment-0 joint, so it would sit where that M2's
/// saddle is, not ours. Move the anchor so the rider's origin, where WoW's Mount pose seats the hips,
/// lands on the glTF mount's Saddle joint; the anchor keeps its rotation and scale.
#[allow(clippy::type_complexity)]
fn seat_m2_riders(
    followers: Query<(&Follower, &Transform, Entity)>,
    riders: Query<
        (
            Entity,
            &crate::entities::mount::MountChild,
            &wrathplus_world::rig_anim::RigPose,
            Option<&crate::app_core::session::ObjectStore>,
        ),
        Without<Follower>,
    >,
    tuning: Option<Res<crate::tuning::WorldTuning>>,
    mut tfs: ParamSet<(
        Query<(&Transform, Option<&ChildOf>), Without<Follower>>,
        Query<&mut Transform, Without<Follower>>,
    )>,
) {
    let mut seats = Vec::new();
    {
        let joints = tfs.p0();
        let get = |e| {
            joints
                .get(e)
                .ok()
                .map(|(t, p)| (*t, p.map(ChildOf::parent)))
        };
        let aurenai_drop = crate::tuning::WorldTuning::get(&tuning).seat.aurenai_drop;
        for (rider, mount, rig, store) in &riders {
            let anchor = rig.joints_root;
            if anchor == rider || followers.iter().any(|(f, ..)| f.unit == rider) {
                continue;
            }
            let Some((f, ftf, fe)) = followers
                .iter()
                .find(|(f, ..)| f.unit == mount.0 && f.saddle.is_some())
            else {
                continue;
            };
            let Some((saddle, _)) = f.saddle else {
                continue;
            };
            let Some(parent) = joints
                .get(anchor)
                .ok()
                .and_then(|(_, p)| p.map(ChildOf::parent))
            else {
                continue;
            };
            let (Some(s), Some(j), Ok((unit, _))) = (
                crate::mount_seat::in_root(saddle, fe, get),
                crate::mount_seat::in_root(parent, rider, get),
                joints.get(rider),
            ) else {
                continue;
            };
            // Aurenai hold the hips higher over the seat than the Mount pose assumes (`aurenai_drop`).
            let drop = if store.is_some_and(|s| s.0.unit_race() == Some(10)) {
                aurenai_drop
            } else {
                0.0
            };
            let at = crate::mount_seat::m2_seat(
                &unit.mul_transform(j),
                ftf.transform_point(s.translation) - Vec3::Y * drop,
            );
            seats.push((anchor, at));
        }
    }
    let mut anchors = tfs.p1();
    for (anchor, at) in seats {
        if let Ok(mut tf) = anchors.get_mut(anchor) {
            tf.translation = at;
        }
    }
}

/// A mount's glTF over its creature size, and the fallback seat of a mount file with no `Saddle`
/// joint: the mount's back and the hero's standing hips in model units (`bramble_wolf.glb`,
/// `hero_base.glb`). A saddled mount ([`crate::mount_seat`]) seats the rider's hips `hips_lift` over
/// its Saddle joint instead, at its authored size. Live values: `WorldTuning::seat` (`mount_k` 1.25, `wolf_back` 1.42,
/// `hero_hips` 1.336, `hips_lift` 0.352: the Mount clip's hips over the hero's seat, `tools/mount_preview.py`).
/// The swim clips' mean hips height (model units, `hero_base.glb` Swim / SwimIdle), and the depth
/// of a surface swimmer's unit under the water as a share of its collision height.
/// Live values: `WorldTuning::seat` (`swim_hips` 0.96, `swim_idle_hips` 1.23, `swim_seat` 0.83).
/// The hero bodies (`hero/hero_base.glb`, `hero/female_base.glb`, ...: all on the hero skeleton
/// with its clips), the files the gait rate and the hero scale apply to.
/// shortcut: the female's 0.94 root scale shortens her stride a little against the male's tuned
/// stride, and she sits a touch low on mounts; per-body strides and hips if that shows.
fn is_hero(src: &str) -> bool {
    src.rsplit_once("hero/")
        .is_some_and(|(_, f)| !f.contains('/') && f.ends_with("_base.glb"))
}

/// The strafe counter-twist on the glTF (the M2's is [`crate::creature_anim::twist`]): a strafe
/// turns the body toward the slide, and the spine turns back half the gap and the head the rest, so
/// the face stays on the aim. After the clips are applied, so it composes on this frame's pose:
/// `local' = local · Quat(g⁻¹·Y, θ)`, `g` the joint's rotation in the follower's frame.
fn twist_followers(
    followers: Query<(Entity, &Follower), Without<PaperDollBody>>,
    units: Query<(
        Option<&crate::app_core::anim::BodyTwist>,
        Option<&crate::app_core::session::ObjectStore>,
    )>,
    mut joints: Query<(&mut Transform, Option<&ChildOf>), Without<Follower>>,
) {
    for (root, f) in &followers {
        let (Some((spine, head)), Ok((Some(t), store))) = (f.twist, units.get(f.unit)) else {
            continue;
        };
        if t.yaw_gap == 0.0 {
            continue;
        }
        let mounted = store.is_some_and(|s| s.0.unit_mount_display_id() != 0);
        let (a_spine, a_head) = crate::creature_anim::twist::armed_shares(t.yaw_gap, mounted);
        for (joint, angle) in [(spine, a_spine), (head, a_head)] {
            if angle == 0.0 {
                continue;
            }
            // The joint's rotation up to the follower (after the spine's own twist, for the head).
            let mut g = Quat::IDENTITY;
            let mut e = joint;
            while e != root {
                let Ok((tf, parent)) = joints.get(e) else {
                    break;
                };
                g = tf.rotation * g;
                let Some(p) = parent else { break };
                e = p.parent();
            }
            if let Ok((mut tf, _)) = joints.get_mut(joint) {
                let axis = (g.inverse() * Vec3::Y).normalize();
                tf.rotation *= Quat::from_axis_angle(axis, angle);
            }
        }
    }
}

/// Hide a dressed unit's M2 parts every frame. In `PostUpdate`, after every `Update` writer: the
/// model-visibility authority and the self-model fade both set parts back to `Inherited` each frame,
/// which showed the player's WoW head and arms through the glTF.
fn hide_dressed_m2(
    followers: Query<&Follower>,
    units: Query<Option<&crate::entities::HeldAttached>>,
    children: Query<&Children>,
    seats: Query<(), With<crate::quest_markers::MarkerSeat>>,
    mounts: Query<(), With<crate::entities::mount::MountBody>>,
    fx_roots: Query<(), With<crate::entities::spell_fx::FxRoot>>,
    mut meshes: Query<&mut Visibility, With<Mesh3d>>,
) {
    for f in &followers {
        let Ok(held) = units.get(f.unit) else {
            continue;
        };
        // The M2 body, and the held weapons and shields (their own roots, not the unit's children).
        let items = held
            .into_iter()
            .flat_map(|h| h.spawned_slots().iter().flatten().copied());
        let mut stack: Vec<Entity> = std::iter::once(f.unit).chain(items).collect();
        while let Some(part) = stack.pop() {
            // The quest marker's seat hangs under the M2's overhead joint: keep it visible.
            if seats.contains(part) {
                continue;
            }
            // A rider's mount hangs under it too: a stock M2 mount (a flying mount has no glTF) stays drawn;
            // a glTF mount is its own follower and hides its own M2.
            if part != f.unit && mounts.contains(part) {
                continue;
            }
            // A spell effect hangs under the M2's attach joints but is drawn on the glTF body.
            if fx_roots.contains(part) {
                continue;
            }
            if let Ok(mut v) = meshes.get_mut(part) {
                v.set_if_neq(Visibility::Hidden);
            }
            stack.extend(children.get(part).into_iter().flatten().copied());
        }
    }
}

fn hide_spares_and_find_player(
    ready: On<WorldInstanceReady>,
    children: Query<&Children>,
    mut names: Query<(&Name, &mut Visibility)>,
    players: Query<(), With<AnimationPlayer>>,
    targets: Query<(&AnimationTargetId, Option<&Name>)>,
    mut followers: Query<&mut Follower>,
    nodes: Query<(&Transform, Option<&ChildOf>, Option<&Name>)>,
) {
    // Joints below the spine (root, hips, legs) stay with the base clip under an overlay.
    let mut lower = Vec::new();
    let mut stack = vec![(ready.entity, false)];
    while let Some((e, above)) = stack.pop() {
        let t = targets.get(e).ok();
        let upper = above
            || t.and_then(|t| t.1)
                .is_some_and(|n| n.as_str().contains("Spine"));
        if let (Some((&id, _)), false) = (t, upper) {
            lower.push(id);
        }
        if let Ok(kids) = children.get(e) {
            stack.extend(kids.iter().map(|k| (k, upper)));
        }
    }
    let joint = |n: &str| {
        children.iter_descendants(ready.entity).find(|&e| {
            targets
                .get(e)
                .ok()
                .and_then(|t| t.1)
                .is_some_and(|m| m.as_str() == n)
        })
    };
    let twist = joint("mixamorig:Spine").zip(joint("mixamorig:Head"));
    // A mount's saddle (no clip keys it, so it may carry no target id: found by name) and its rest.
    let saddle = children
        .iter_descendants(ready.entity)
        .find(|&e| {
            nodes
                .get(e)
                .ok()
                .and_then(|n| n.2)
                .is_some_and(|n| n.as_str() == "Saddle")
        })
        .and_then(|e| {
            let get = |e| {
                nodes
                    .get(e)
                    .ok()
                    .map(|(t, p, _)| (*t, p.map(ChildOf::parent)))
            };
            crate::mount_seat::in_root(e, ready.entity, get).map(|t| (e, t.rotation))
        });
    if let Ok(mut f) = followers.get_mut(ready.entity) {
        f.lower = lower;
        f.left_arm = joint("mixamorig:LeftShoulder")
            .into_iter()
            .flat_map(|sh| std::iter::once(sh).chain(children.iter_descendants(sh)))
            .filter_map(|e| targets.get(e).ok().map(|t| *t.0))
            .collect();
        f.twist = twist;
        f.saddle = saddle;
        f.hips = joint("mixamorig:Hips");
    }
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

/// A clip choice for one M2 animation id: candidate clip names in order (ours from
/// `tools/convert.py`, then KayKit's), each with whether it loops. The first the file has wins.
type Pick = &'static [(&'static str, bool)];

const ATTACK: Pick = &[("Attack1", false), ("1H_Melee_Attack_Chop", false)];
const ATTACK_ALT: Pick = &[
    ("Attack2", false),
    ("Attack1", false),
    ("1H_Melee_Attack_Chop", false),
];
const ATTACK_2H: Pick = &[
    ("Attack2H", false),
    ("Attack1", false),
    ("1H_Melee_Attack_Chop", false),
];
const ATTACK_2H_ALT: Pick = &[
    ("Attack2H_B", false),
    ("Attack2H", false),
    ("Attack2", false),
    ("Attack1", false),
];
const DEATH: Pick = &[("Death", false), ("Death_A", false)];

/// The clips for the M2 animation the unit's driver is playing (AnimationData ids). `alt` picks the
/// second attack clip, alternated per swing. Ids with no clip of their own fall back to the closest
/// one a file has (Ready to Idle, a jump's air to the one Jump clip, Loot to Idle).
fn clip_for(anim: Option<u16>, dead: bool, alt: bool) -> Pick {
    if dead {
        return DEATH;
    }
    match anim {
        Some(1 | 6) => DEATH,
        Some(id @ 506..=599) => {
            spells::spell_pick(id).unwrap_or(&[("Cast", false), ("Idle", true)])
        } // lab spell types (tools/spell_anims.py)
        Some(91) => &[("Mount", true), ("Idle", true)],
        Some(41) => &[("SwimIdle", true), ("Idle", true)],
        Some(42..=45) => &[("Swim", true), ("Run", true)],
        Some(187) => &[("Run", true), ("Running_A", true)], // JumpLandRun
        Some(4 | 11 | 12 | 13) => &[("Walk", true), ("Walking_A", true)],
        Some(5 | 92 | 93 | 143) => &[("Run", true), ("Running_A", true)], // 143 Sprint: 11 yd/s and up (Charge)
        // Ranged ids (AnimationData.dbc): Ready 29/48/108, Load 105/106/112, Hold 109/110/111, Attack 46/49/107.
        Some(29) => &[("BowHold", true), ("Ready", true), ("Idle", true)],
        Some(105) => &[
            ("BowDraw", false),
            ("BowHold", true),
            ("Ready", true),
            ("Idle", true),
        ],
        Some(109) => &[("BowHold", true), ("Ready", true), ("Idle", true)],
        Some(46) => &[
            ("BowShoot", false),
            ("Attack1", false),
            ("1H_Melee_Attack_Chop", false),
        ],
        Some(48) => &[("RifleHold", true), ("Ready", true), ("Idle", true)],
        Some(106) => &[
            ("RifleAim", false),
            ("RifleHold", true),
            ("Ready", true),
            ("Idle", true),
        ],
        Some(110) => &[("RifleHold", true), ("Ready", true), ("Idle", true)],
        Some(49) => &[
            ("RifleShoot", false),
            ("Attack1", false),
            ("1H_Melee_Attack_Chop", false),
        ],
        Some(108 | 111 | 112) => &[("ThrowReady", true), ("Ready", true), ("Idle", true)],
        Some(107) => &[
            ("ThrowAttack", false),
            ("Attack1", false),
            ("1H_Melee_Attack_Chop", false),
        ],
        Some(16) if alt => &[
            ("AttackUnarmedB", false),
            ("AttackUnarmed", false),
            ("Attack2", false),
            ("Attack1", false),
        ], // AttackUnarmed: Mixamo punches
        Some(16) => &[
            ("AttackUnarmed", false),
            ("Attack1", false),
            ("1H_Melee_Attack_Chop", false),
        ],
        Some(24) => &[("ShieldBlock", false), ("Idle", true)], // ShieldBlock: the defender's block reaction
        Some(25) => &[
            ("ReadyUnarmed", true),
            ("Ready", true),
            ("2H_Melee_Idle", true),
            ("Idle", true),
        ],
        Some(18 | 19) if alt => ATTACK_2H_ALT, // Attack2H / Attack2HL: the greatsword's own swings
        Some(18 | 19) => ATTACK_2H,
        Some(16..=19 | 57..=59 | 85..=88 | 95) if alt => ATTACK_ALT,
        Some(16..=19 | 57..=59 | 85..=88 | 95) => ATTACK,
        Some(27 | 28) => &[
            ("Ready2H", true),
            ("Ready", true),
            ("2H_Melee_Idle", true),
            ("Idle", true),
        ],
        Some(25..=28 | 56) => &[("Ready", true), ("2H_Melee_Idle", true), ("Idle", true)],
        Some(31 | 51 | 52) => &[("CastLoop", true), ("Cast", true), ("Idle", true)],
        Some(2 | 32 | 33 | 53..=55) => &[("Cast", false), ("Idle", true)],
        Some(8..=10 | 14) => &[("Hit", false), ("Hit_A", false)],
        Some(37) => &[("JumpStart", false), ("Jump", false)],
        Some(38) => &[("JumpLoop", true), ("Fall", true), ("Jump", false)], // Jump: the airborne loop
        Some(40) => &[("Fall", true), ("JumpLoop", true), ("Jump", false)],
        Some(39) => &[("JumpEnd", false), ("Land", false), ("Idle", true)],
        Some(50) => &[("Loot", false), ("Kneel", false), ("Idle", true)],
        // Stand-state poses (creature_anim `Special::Pose`, tools/pose_clips.py): down, loop, up; a rig
        // without a clip falls through the list to Idle.
        Some(96) => &[("SitDown", false), ("Sit", true), ("Idle", true)],
        Some(97 | 72) => &[("Sit", true), ("Idle", true)], // 72 EmoteSit
        Some(98) => &[("SitUp", false), ("Idle", true)],
        Some(99) => &[("SleepDown", false), ("Sleep", true), ("Idle", true)],
        Some(100 | 71) => &[("Sleep", true), ("Idle", true)], // 71 EmoteSleep
        Some(101) => &[("SleepUp", false), ("Idle", true)],
        Some(102..=104) => &[("SitChair", true), ("Sit", true), ("Idle", true)],
        // Emotes.dbc AnimIDs (EmotesText -> Emotes -> AnimationData); Mixamo clips baked by tools/emote_clips.args.
        Some(60) => &[("EmoteTalk", false), ("Emote", false), ("Idle", true)],
        Some(61) => &[("EmoteEat", false), ("Emote", false), ("Idle", true)],
        Some(64) => &[("EmoteExclaim", false), ("Emote", false), ("Idle", true)],
        Some(65) => &[("EmoteQuestion", false), ("Emote", false), ("Idle", true)],
        Some(66) => &[("EmoteBow", false), ("Emote", false), ("Idle", true)],
        Some(67) => &[("EmoteWave", false), ("Emote", false), ("Idle", true)],
        Some(68) => &[("EmoteCheer", false), ("Emote", false), ("Idle", true)],
        Some(69) => &[("EmoteDance", true), ("Emote", false), ("Idle", true)],
        Some(70) => &[("EmoteLaugh", false), ("Emote", false), ("Idle", true)],
        Some(73) => &[("EmoteRude", false), ("Emote", false), ("Idle", true)],
        Some(74 | 81) => &[("EmoteRoar", false), ("Emote", false), ("Idle", true)],
        Some(75 | 79) => &[("EmotePray", false), ("Emote", false), ("Idle", true)],
        Some(76) => &[("EmoteKiss", false), ("Emote", false), ("Idle", true)],
        Some(77) => &[("EmoteCry", false), ("Emote", false), ("Idle", true)],
        Some(78) => &[("EmoteChicken", false), ("Emote", false), ("Idle", true)],
        Some(80) => &[("EmoteApplaud", false), ("Emote", false), ("Idle", true)],
        Some(82) => &[("EmoteFlex", false), ("Emote", false), ("Idle", true)],
        Some(83) => &[("EmoteShy", false), ("Emote", false), ("Idle", true)],
        Some(84) => &[("EmotePoint", false), ("Emote", false), ("Idle", true)],
        Some(113) => &[("EmoteSalute", false), ("Emote", false), ("Idle", true)],
        Some(185) => &[("EmoteNod", false), ("Emote", false), ("Idle", true)],
        Some(186) => &[("EmoteNo", false), ("Emote", false), ("Idle", true)],
        // STATE_WORK (creature_addon emote 173/233/234, the smith's hammer loop): a swing on repeat for bodies with no work clip.
        Some(62 | 136) => &[("Paladin_Hammer", true), ("Attack1", true), ("Idle", true)],
        Some(34 | 35 | 63) => &[("Emote", false), ("Idle", true)], // no clip of their own

        _ => &[("Idle", true)],
    }
}

/// `WRATHPLUS_CLIP_LOG=1` logs every base clip change and replay (headless animation checks).
fn clip_log() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("WRATHPLUS_CLIP_LOG").is_some())
}

/// A gait clip's ground speed at scale 1 (model units/s), printed as `STRIDE` by
/// `tools/mixamo_clips.py`; the client scales its rate to the unit's speed.
fn stride(clip: &str, a: &crate::tuning::AnimTuning) -> Option<f32> {
    match clip {
        "Walk" => Some(a.walk_stride),
        "Run" => Some(a.run_stride),
        _ => None,
    }
}

// Cross-fades are live values, `WorldTuning::anim`: `base_fade` 0.2 s (a full-body clip into the
// next), `swing_fade` 0.1 s (into a swing), `over_fade_in` 0.1 s (an upper-body overlay in; it
// fades out over `base_fade`).
/// The overlay's weight against the base's 1 on the upper body: about 90 % of the pose.
const OVER_WEIGHT: f32 = 9.0;
/// The mask group of the joints below the spine (root, hips, legs): the overlay leaves them to the base.
const LOWER: u32 = 0;
/// The mask group of the left arm's joints (shoulder to fingertips).
const LEFT_ARM: u32 = 1;

/// A one-shot replays when the driver starts a new animation on the same id, once this far in.
const REPLAY_AFTER: f32 = 0.25;

/// The first of `pick` the file has: its name, whether it loops, its node.
fn resolve(
    pick: Pick,
    nodes: &std::collections::HashMap<String, AnimationNodeIndex>,
) -> Option<(&'static str, bool, AnimationNodeIndex)> {
    pick.iter()
        .find_map(|&(n, looped)| nodes.get(n).map(|&node| (n, looped, node)))
}

/// Fades `node`'s weight to `target` over `secs`, from where it is now.
fn fade_to(
    player: &mut AnimationPlayer,
    fades: &mut Vec<(AnimationNodeIndex, f32, f32, f32)>,
    node: AnimationNodeIndex,
    target: f32,
    secs: f32,
) {
    let from = player.animation(node).map_or(0.0, |a| a.weight());
    fades.retain(|f| f.0 != node);
    fades.push((
        node,
        from,
        target,
        (target - from).abs().max(1.0) / secs.max(0.01),
    ));
}

/// Plays `node` from the start (or keeps it running when it loops and already plays), weight
/// unchanged for a running one and 0 for a fresh one; the caller fades it in.
fn arm(player: &mut AnimationPlayer, node: AnimationNodeIndex, looped: bool, replay: bool) {
    let fresh = player.animation(node).is_none();
    let a = player.play(node);
    if fresh {
        a.set_weight(0.0);
    }
    if fresh || replay || (!looped && a.is_finished()) {
        a.replay();
    }
    if looped {
        a.repeat();
    } else {
        a.set_repeat(bevy::animation::RepeatAnimation::Never);
    }
}

fn drive_clips(
    mut commands: Commands,
    mut clips: Local<Clips>,
    time: Res<Time>,
    assets: Res<AssetServer>,
    gltfs: Res<Assets<bevy::gltf::Gltf>>,
    mut graphs: ResMut<Assets<AnimationGraph>>,
    anim_clips: Res<Assets<AnimationClip>>,
    mut steps: MessageWriter<crate::creature_anim::AnimSoundEvent>,
    mut casts: MessageReader<crate::creature_anim::CastEvent>,
    // A listed NPC's own spell clip playing (npcs.json `spell_clips`): its pick and seconds left, per follower.
    mut abilities: Local<std::collections::HashMap<Entity, (Pick, f32)>>,
    spells: Option<Res<crate::app_core::state::Spells>>,
    mut followers: Query<(Entity, &mut Follower, &Transform, Has<PaperDollBody>)>,
    units: Query<(
        Option<&crate::creature_anim::AnimDriver>,
        Option<&crate::app_core::session::ObjectStore>,
        Option<&crate::creature_anim::MovementState>,
        Option<&crate::entities::mount::MountBody>,
        Option<&crate::creature_anim::Casting>,
        Has<wrathplus_world::rig_anim::AnimParked>,
    )>,
    mut players: Query<(&mut AnimationPlayer, Has<AnimationGraphHandle>)>,
    tuning: Option<Res<crate::tuning::WorldTuning>>,
    mut studio: Option<ResMut<StudioPose>>,
) {
    let dt = time.delta_secs();
    let anim = crate::tuning::WorldTuning::get(&tuning).anim;
    let cast_edges: Vec<(Entity, u32)> = casts
        .read()
        .filter(|e| matches!(e.kind, crate::creature_anim::CastEventKind::Start | crate::creature_anim::CastEventKind::Go))
        .map(|e| (e.entity, e.spell_id))
        .collect();
    abilities.retain(|fe, _| followers.contains(*fe));
    for (fe, mut f, ftf, doll) in &mut followers {
        let f = &mut *f;
        let (gltf, graph) = clips
            .0
            .entry(f.src.clone())
            .or_insert_with(|| (assets.load(unit_anim::clips(&f.src)), None));
        if graph.is_none() {
            let Some(g) = gltfs.get(&*gltf) else { continue };
            // Each clip once, full body for the base; the overlay copies come on demand.
            let mut anim = AnimationGraph::new();
            let root = anim.root;
            let mut full = std::collections::HashMap::new();
            let mut clips = std::collections::HashMap::new();
            let mut dur = std::collections::HashMap::new();
            for (n, h) in &g.named_animations {
                dur.insert(n.to_string(), anim_clips.get(h).map_or(0.0, |c| c.duration()));
                full.insert(n.to_string(), anim.add_clip(h.clone(), 1.0, root));
                clips.insert(n.to_string(), h.clone());
            }
            info!("custom_gltf: {} clips loaded from {}", full.len(), f.src);
            let mut cg = ClipGraph {
                graph: graphs.add(anim),
                full,
                clips,
                upper: Default::default(),
                masked: false,
                upper_nl: Default::default(),
                left_masked: false,
                dur,
            };
            if std::env::var("WOW_GLTF_EAGER_OVERLAYS").as_deref() == Ok("1") {
                let names: Vec<String> = cg.clips.keys().cloned().collect();
                for n in &names {
                    cg.overlay(&mut graphs, n, false);
                    cg.overlay(&mut graphs, n, true);
                }
            }
            *graph = Some(cg);
        }
        let Some(cg) = graph.as_mut() else { continue };
        // The mask group needs the scene's joints, known once one follower of this file is ready.
        if !cg.masked && !f.lower.is_empty() {
            if let Some(mut g) = graphs.get_mut(&cg.graph) {
                for &t in &f.lower {
                    g.add_target_to_mask_group(t, LOWER);
                }
                cg.masked = true;
            }
        }
        if !cg.left_masked && !f.left_arm.is_empty() {
            if let Some(mut g) = graphs.get_mut(&cg.graph) {
                for &t in &f.left_arm {
                    g.add_target_to_mask_group(t, LEFT_ARM);
                }
                cg.left_masked = true;
            }
        }
        let (Some(pe), Ok((drv, store, mut motion, mount, casting, parked))) = (f.player, units.get(f.unit)) else {
            continue;
        };
        // The paper doll only stands: none of the player's movement, combat, death or mount reaches it.
        let (drv, store, mount) = if doll {
            (None, None, None)
        } else {
            (drv, store, mount)
        };
        if doll {
            motion = None;
        }
        let Ok((mut player, has_graph)) = players.get_mut(pe) else {
            continue;
        };
        if let Some(sc) = studio.as_deref_mut().filter(|c| c.clips.is_empty()) {
            let mut v: Vec<(String, f32)> = cg.dur.iter().map(|(k, d)| (k.clone(), *d)).collect();
            v.sort_by(|a, b| a.0.cmp(&b.0));
            sc.clips = v;
        }
        if let Some(st) = studio.as_deref_mut().filter(|s| s.pose.is_some()) {
            let (names, frac) = st.pose.clone().unwrap();
            if let Some((clip, &node)) = names.iter().find_map(|n| Some((n, cg.full.get(n.as_str())?))) {
                if !has_graph {
                    commands.entity(pe).insert(AnimationGraphHandle(cg.graph.clone()));
                }
                let t = frac.clamp(0.0, 1.0) * cg.dur.get(clip.as_str()).copied().unwrap_or(0.0);
                if f.base != Some(studio_name(clip)) {
                    player.stop_all();
                    f.fades.clear();
                    f.base = Some(studio_name(clip));
                }
                let a = player.play(node);
                a.set_weight(1.0);
                a.seek_to(t);
                a.pause();
                st.matched = Some(clip.clone());
                continue;
            }
            st.matched = None;
        }
        // A parked rig (off screen, in an unseen room) drops its graph: Bevy's `animate_targets`
        // walks every graph node (three per clip) for every joint, so a live off-screen hero body
        // costs as much as a visible one. Without the handle its joints bail at once and its clocks
        // stand still; on waking it resumes where it stopped.
        if f.base.is_some() && (parked && !doll) == has_graph {
            if has_graph {
                commands.entity(pe).remove::<AnimationGraphHandle>();
            } else {
                commands.entity(pe).insert(AnimationGraphHandle(cg.graph.clone()));
            }
        }
        let (mut base, overlay) = drv.map_or((None, None), |d| d.playing());
        // A mount child has no movement of its own: it gaits on its rider's speed.
        if let Some(m) = mount {
            motion = units.get(m.host).ok().and_then(|u| u.2);
            if !matches!(base, Some(4 | 5 | 11..=13 | 92 | 93 | 143)) {
                base = match motion.map_or(0.0, |m| m.speed) {
                    s if s > 4.0 => Some(5),
                    s if s > 0.5 => Some(4),
                    _ => base,
                };
            }
        }
        // shortcut: a pitch of the body, not a Rear clip; swap for the clip when the mounts get one.
        f.rear = match (mount.is_some() && base == Some(94), f.rear) {
            (true, r) => Some((r.unwrap_or(0.0) + dt).min(REAR_SECS)),
            _ => None,
        };
        // Landing on the move runs on: the JumpEnd one-shot would slide the feet (WoW's JumpLandRun).
        if base == Some(39) && motion.is_some_and(|m| m.speed > 1.0) {
            base = Some(187);
        }
        let started = drv.is_some_and(|d| d.started_anim());
        let dead = store.is_some_and(|s| s.0.unit_is_dead());
        // A listed NPC's own clip for its spell: held while the cast runs, played through once from a cast edge
        // (an instant has only the GO); the GO ending a cast does not restart it.
        if let Some(n) = (!doll).then(|| npcs::of(store)).flatten() {
            let clip_secs = |p: Pick| cg.dur.get(p[0].0).copied().unwrap_or(1.0);
            // Its own clip for the spell, else the school and kind default (npcs.json overrides win).
            let pick_of = |spell: u32| {
                npcs::spell_pick(n, spell).or_else(|| {
                    spells.as_ref().and_then(|s| s.catalog.get(spell)).and_then(npcs::default_pick)
                })
            };
            if let Some(p) = casting.and_then(|c| pick_of(c.spell_id)) {
                let e = abilities.entry(fe).or_insert((p, clip_secs(p)));
                e.1 = e.1.max(0.3);
            }
            for &(_, spell) in cast_edges.iter().filter(|(u, _)| *u == f.unit) {
                if let Some(p) = pick_of(spell) {
                    if abilities.get(&fe).is_none_or(|a| a.0 != p) {
                        abilities.insert(fe, (p, clip_secs(p)));
                    }
                }
            }
        }
        if let Some(a) = abilities.get_mut(&fe) {
            a.1 -= dt;
            if a.1 <= 0.0 || dead {
                abilities.remove(&fe);
            }
        }
        let pick = abilities.get(&fe).map_or_else(|| clip_for(base, dead, f.swing), |a| a.0);

        // Base: full body, cross-faded; a one-shot the driver starts again replays (a new swing
        // flips to the other attack clip).
        if let Some((mut name, mut looped, mut node)) = resolve(pick, &cg.full)
        {
            let again = |p: &AnimationPlayer, node| {
                p.animation(node)
                    .is_some_and(|a| a.is_finished() || a.elapsed() > REPLAY_AFTER)
            };
            let replay = started
                && !looped
                && f.base == Some(name)
                && !name.starts_with("Death")
                && again(&player, node);
            if replay && name.starts_with("Attack") {
                f.swing = !f.swing;
                if let Some(r) = resolve(clip_for(base, dead, f.swing), &cg.full) {
                    (name, looped, node) = r;
                }
            }
            match f.base {
                None => {
                    commands
                        .entity(pe)
                        .insert(AnimationGraphHandle(cg.graph.clone()));
                    info!("custom_gltf: {:?} in {} starts {name}", f.unit, f.src);
                    arm(&mut player, node, looped, true);
                    player.animation_mut(node).map(|a| a.set_weight(1.0));
                    f.base = Some(name);
                }
                Some(old) if old != name || replay => {
                    if clip_log() {
                        info!(
                            "custom_gltf: clip {:?} {old} -> {name}{} (anim {base:?})",
                            f.unit,
                            if replay { " (replay)" } else { "" }
                        );
                    }
                    let secs = if name.starts_with("Attack") {
                        anim.swing_fade
                    } else {
                        anim.base_fade
                    };
                    if old != name {
                        if old.starts_with("Attack") && !name.starts_with("Attack") {
                            f.swing = !f.swing;
                        }
                        if let Some(&o) = cg.full.get(old) {
                            fade_to(&mut player, &mut f.fades, o, 0.0, secs);
                        }
                    }
                    arm(
                        &mut player,
                        node,
                        looped,
                        replay || (old != name && !looped),
                    );
                    fade_to(&mut player, &mut f.fades, node, 1.0, secs);
                    f.base = Some(name);
                }
                _ => {}
            }
        }

        // Overlay: upper body over the base while moving (the driver's masked swing or cast).
        let want = overlay
            .and_then(|id| resolve(clip_for(Some(id), false, f.swing), &cg.full))
            .and_then(|(n, l, _)| Some((n, l, cg.overlay(&mut graphs, n, false)?)));
        let replay = matches!((want, f.over), (Some((n, l, node)), Some(o)) if n == o && !l && started && player.animation(node).is_some_and(|a| a.is_finished() || a.elapsed() > REPLAY_AFTER));
        if want.map(|w| w.0) != f.over || replay {
            if let Some(o) = f.over.and_then(|o| cg.upper.get(o)).copied() {
                if want.map(|w| w.2) != Some(o) {
                    fade_to(&mut player, &mut f.fades, o, 0.0, anim.base_fade);
                }
            }
            if let Some((_, looped, node)) = want {
                arm(&mut player, node, looped, true);
                fade_to(
                    &mut player,
                    &mut f.fades,
                    node,
                    OVER_WEIGHT,
                    anim.over_fade_in,
                );
            }
            if clip_log() {
                info!(
                    "custom_gltf: overlay {:?} -> {:?} (anim {overlay:?})",
                    f.unit,
                    want.map(|w| w.0)
                );
            }
            f.over = want.map(|w| w.0);
        }

        // Draw/stow ceremony: each arm's driver leg (Sheath 89 / HipSheath 90) plays as its Mixamo clip on the upper body; a
        // shield's left-arm leg is its own clip (keys the left arm only), and the right arm's clip then leaves that arm alone.
        let legs = drv.map_or([None, None], |d| d.sheath_legs());
        let left_shield = legs[1].is_some_and(|l| spells::is_shield_leg(1, l.0, l.2));
        for side in 0..2 {
            let leg = legs[side];
            let changed =
                matches!((leg, f.cer[side].as_ref()), (Some(l), Some(c)) if c.drawing != l.1);
            if let Some(c) = f.cer[side].take_if(|_| leg.is_none() || changed) {
                for set in [&cg.upper, &cg.upper_nl] {
                    if let Some(&node) = set.get(c.clip) {
                        fade_to(&mut player, &mut f.fades, node, 0.0, anim.base_fade);
                    }
                }
            }
            match (leg, f.cer[side].as_mut()) {
                (Some((id, drawing, slot)), None) => {
                    let c =
                        spells::Ceremony::new(id, drawing, spells::is_shield_leg(side, id, slot));
                    if let Some(node) = cg.overlay(&mut graphs, c.clip, side == 0 && left_shield) {
                        arm(&mut player, node, false, true);
                        fade_to(
                            &mut player,
                            &mut f.fades,
                            node,
                            OVER_WEIGHT,
                            anim.over_fade_in,
                        );
                    }
                    if clip_log() {
                        info!(
                            "custom_gltf: ceremony {:?} {} (side {side}, sheath anim {id})",
                            f.unit, c.clip
                        );
                    }
                    f.cer[side] = Some(c);
                }
                (Some(_), Some(c)) => c.advance(dt),
                _ => {}
            }
        }

        // Gait rate: walk and run play at the unit's ground speed over the clip's own stride, as
        // the M2 driver's `playback_rate`, so the feet keep pace with the ground.
        // Capped at 1.3x: the hero's stride is short for WoW's 7 yd/s, and full speed-matching ran
        // the legs at 1.65x, which read as frantic; a little slide reads better than that.
        let mut gait_node = None;
        if let (Some(name), Some(mv), true) = (f.base, motion, is_hero(&f.src)) {
            if let (Some(stride), Some(&node)) = (stride(name, &anim), cg.full.get(name)) {
                let rate = (mv.speed / (stride * ftf.scale.x.max(0.01)))
                    .clamp(anim.gait_rate_min, anim.gait_rate_max);
                player
                    .animation_mut(node)
                    .map(|a| a.set_speed(rate * anim.speed_mult));
                gait_node = Some(node);
            }
        }
        // Footsteps: two per gait cycle while the unit walks or runs on the ground (not mounted: its
        // clip is Mount; not swimming or falling). The M2's own `$FSD` keys are muted for a dressed unit.
        // A parked rig (off screen, in an unseen room) fires no keys, as the M2's scan skips it.
        let on_foot = !parked && motion.is_some_and(|m| {
            m.speed > 0.5 && m.flags & (move_flags::FALLING | move_flags::SWIMMING) == 0 && !m.flying
        });
        let gait = f
            .base
            .filter(|n| on_foot && matches!(*n, "Walk" | "Walking_A" | "Run" | "Running_A"));
        let seek = gait
            .and_then(|n| player.animation(*cg.full.get(n)?))
            .map_or(0.0, |a| a.seek_time());
        let len = gait.and_then(|n| cg.dur.get(n)).copied().unwrap_or(0.0);
        if step_edge(&mut f.step, gait, seek, len) {
            steps.write(crate::creature_anim::AnimSoundEvent {
                entity: f.unit,
                ident: *b"$FSD",
                data: 0,
                anim_id: GLTF_STEP,
                pos: None,
            });
        }

        // The global speed multiplier on everything but the gait clip, which carries it above.
        for (&node, a) in player.playing_animations_mut() {
            if Some(node) != gait_node {
                a.set_speed(anim.speed_mult);
            }
        }

        // Step the fades; a clip faded out stops.
        f.fades.retain_mut(|(node, w, target, rate)| {
            let step = *rate * dt;
            *w = if *w < *target {
                (*w + step).min(*target)
            } else {
                (*w - step).max(*target)
            };
            let Some(a) = player.animation_mut(*node) else {
                return false;
            };
            a.set_weight(*w);
            if *w == *target {
                if *target <= 0.0 {
                    player.stop(*node);
                }
                return false;
            }
            true
        });
    }
}

#[derive(serde::Deserialize)]
struct GearItem {
    slot: u8,
    /// `"skin"`: the parts are RGBA images in the body texture's UV space, alpha-over the body's
    /// base colour (WoW's chest and leg textures) instead of meshes.
    #[serde(default)]
    kind: Option<String>,
    /// Weapon type for the back stow: `"2h"` (also staves), `"1h"` (also daggers, maces) or `"shield"`.
    #[serde(default)]
    stow: Option<String>,
    /// Enchant-glow attachment points in the part's frame, index = M2 attachment id 0..4 (`null` =
    /// the weapon authors none there), laid out like a stock weapon's by `tools/fit_attach.py`.
    #[serde(default)]
    attach: Vec<Option<[f32; 3]>>,
    /// The blade or shaft direction in the part's frame, which orients the glow models.
    #[serde(default)]
    attach_axis: Option<[f32; 3]>,
    #[serde(default)]
    parts: Vec<GearPart>,
}

#[derive(serde::Deserialize)]
struct GearPart {
    file: String,
    /// Joint name for a rigid part; absent for a skinned one.
    bone: Option<String>,
    /// `"skin"` items: the same layer for the female body (its own UV layout); absent = `file`.
    #[serde(default)]
    female: Option<String>,
    /// Per-body files by the body's `custom://` path (gear.json `bodies`): a skinned shell fitted to that body
    /// (tools/make_shell.py SHELL_BODY), or a skin layer in that body's UV layout (tools/bake_starter.py);
    /// "" = none for that body; a body not listed wears `file` (`female` for a female body's layer).
    #[serde(default)]
    bodies: std::collections::HashMap<String, String>,
}

impl GearPart {
    /// The file this part loads on a body worn from `src` (with or without the `custom://` prefix).
    fn file_for(&self, src: &str) -> &str {
        let body = src.strip_prefix("custom://").unwrap_or(src);
        self.bodies
            .get(body)
            .map_or(self.file.as_str(), String::as_str)
    }
}

#[derive(serde::Deserialize)]
struct GearFile {
    items: std::collections::HashMap<u32, GearItem>,
}

/// On a follower: the gear entry it wears per slot, as last spawned.
#[derive(Component, Default)]
struct Worn(std::collections::HashMap<u8, u32>);

/// On a follower: its skin layers (slot to image in the body's UV space), the body's own texture
/// and the follower's own body material once painted (other players in the same file keep theirs).
#[derive(Component, Default)]
struct Skins {
    /// Per slot: the layer for the male body and for the female one.
    layers: std::collections::BTreeMap<u8, (Handle<Image>, Handle<Image>)>,
    gender: u8,
    dirty: bool,
    base: Option<Handle<Image>>,
    mat: Option<Handle<StandardMaterial>>,
    /// The skin tint baked into the painted texture (the material is then white), see `paint_skins`.
    baked: Option<[f32; 3]>,
}

/// On a weapon part with glow points: the glow root currently hung on it and the visual it shows.
#[derive(Component)]
struct GearGlow {
    points: Vec<Option<[f32; 3]>>,
    axis: Option<[f32; 3]>,
    shown: i32,
    root: Option<Entity>,
}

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
    parsed
        .map_err(|e| error!("DATA REJECTED: {path:?}: {e}"))
        .ok()
}

/// Keep each dressed player's gear in step with its visible equipment slots.
#[allow(clippy::type_complexity)]
fn sync_gear(
    mut commands: Commands,
    mut gear: Local<Option<Option<GearFile>>>,
    assets: Res<AssetServer>,
    mut followers: Query<(Entity, &Follower, Option<&mut Worn>, Option<&mut Skins>)>,
    units: Query<(
        &crate::net::NetEntity,
        Option<&crate::app_core::session::ObjectStore>,
    )>,
    parts: Query<(Entity, &GearPartOf)>,
    children: Query<&Children>,
    names: Query<&Name>,
) {
    let Some(gear) = gear.get_or_insert_with(read_gear).as_ref() else {
        return;
    };
    for (fe, f, worn, mut skins) in &mut followers {
        let (Some(_), Ok((net, Some(store)))) = (f.player, units.get(f.unit)) else {
            continue;
        };
        let npc = npcs::of(Some(store)).filter(|_| net.kind == wrathplus_protocol::EntityKind::Unit);
        if net.kind != wrathplus_protocol::EntityKind::Player && npc.is_none() {
            continue;
        }
        let Some(mut worn) = worn else {
            commands
                .entity(fe)
                .insert((Worn::default(), Skins::default()));
            continue;
        };
        let slots: std::collections::BTreeSet<u8> = gear.items.values().map(|i| i.slot).collect();
        for slot in slots {
            let now = match npc {
                Some(n) => n.gear.iter().copied().find(|e| gear.items.get(e).is_some_and(|i| i.slot == slot)),
                None => store.0.player_visible_item_entry(slot),
            }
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
            if let Some(s) = skins.as_mut() {
                if s.layers.remove(&slot).is_some() {
                    s.dirty = true;
                }
            }
            let Some(entry) = now else { continue };
            worn.0.insert(slot, entry);
            let item = &gear.items[&entry];
            if item.kind.as_deref() == Some("skin") {
                // A body listed with "" has no layer of its own yet (its UV layout differs): it wears none.
                let part = item
                    .parts
                    .first()
                    .filter(|p| !p.file_for(&f.src).is_empty());
                if let (Some(s), Some(part)) = (skins.as_mut(), part) {
                    // A body with a layout of its own (gear.json `bodies`, be_female_base) wears its own layer.
                    let own = part.file_for(&f.src);
                    let male = assets.load(format!("custom://{own}"));
                    let female = match &part.female {
                        Some(fl) if own == part.file => assets.load(format!("custom://{fl}")),
                        _ => male.clone(),
                    };
                    s.layers.insert(slot, (male, female));
                    s.dirty = true;
                }
                info!(
                    "custom_gltf: {:?} wears skin {entry} in slot {slot}",
                    f.unit
                );
            }
            // A skin item's first part is its layer; any further part is a skinned mesh (a robe's skirt).
            let skip = usize::from(item.kind.as_deref() == Some("skin"));
            for part in item.parts.iter().skip(skip) {
                let scene = WorldAssetRoot(
                    assets.load(
                        GltfAssetLabel::Scene(0)
                            .from_asset(format!("custom://{}", part.file_for(&f.src))),
                    ),
                );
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
                        let mut part = commands.spawn((
                            CustomModel,
                            of,
                            scene,
                            Transform::IDENTITY,
                            ChildOf(joint),
                        ));
                        part.observe(make_unlit);
                        if item.attach.iter().any(Option::is_some) {
                            part.insert(GearGlow {
                                points: item.attach.clone(),
                                axis: item.attach_axis,
                                shown: 0,
                                root: None,
                            });
                        }
                        // The ranged slot (17) has no sheath point: shown only drawn (sheath state 2), detached when stowed.
                        if slot == RANGED_SLOT {
                            part.insert((RangedPart, Visibility::Hidden));
                        }
                        // Weapons and shields (the main and off hand slots) have a sheath point.
                        let bone_of = |name: &str| {
                            children
                                .iter_descendants(fe)
                                .find(|&e| names.get(e).is_ok_and(|n| n.as_str() == name))
                        };
                        if let (true, Some(back), Some(hip)) = (
                            matches!(slot, 15 | 16),
                            bone_of(STOW_BONE),
                            bone_of(HIP_BONE),
                        ) {
                            part.insert(Stowable {
                                hand: joint,
                                back,
                                hip,
                                entry,
                                kind: item.stow.clone(),
                                at: None,
                                stowed: false,
                            });
                        }
                    }
                    None => {
                        commands
                            .spawn((
                                CustomModel,
                                PendingSkin {
                                    follower: fe,
                                    slot,
                                    entry,
                                },
                                scene,
                            ))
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

/// Hang the enchant glow the unit's stock held model resolved (`ItemGlow`, from the display's visual
/// else the enchants, `item_glow::effective_visual`) on the custom weapon's own attachment points,
/// so it follows the part drawn or sheathed and goes when the enchant does.
fn sync_custom_glows(
    mut commands: Commands,
    mut parts: Query<(Entity, &GearPartOf, &mut GearGlow)>,
    followers: Query<&Follower>,
    units: Query<Option<&crate::entities::HeldAttached>>,
    glows: Query<&crate::entities::item_glow::ItemGlow>,
) {
    for (part, of, mut g) in &mut parts {
        let Ok(f) = followers.get(of.follower) else {
            continue;
        };
        // The hand the part rides decides whose glow it shows: main hand 15, off hand 16, ranged 17
        // are the first three attach slots of the unit's held roots (`ATTACH_SLOT_NAMES`).
        let hand = match of.slot {
            15 => 0,
            16 => 1,
            _ => 2,
        };
        let want = units
            .get(f.unit)
            .ok()
            .flatten()
            .and_then(|h| h.spawned_slots()[hand].and_then(|r| glows.get(r).ok()))
            .map_or(0, |i| i.visual());
        if want == g.shown {
            continue;
        }
        if let Some(root) = g.root.take() {
            commands.entity(root).despawn();
        }
        info!("custom_gltf: weapon glow of slot {} is now visual {want}", of.slot);
        g.shown = want;
        if want != 0 {
            let points = crate::entities::item_glow::CustomGlowPoints::from_gear(&g.points, g.axis);
            let bundle = crate::entities::item_glow::custom_glow_root(f.unit, want, points);
            g.root = Some(commands.spawn((bundle, ChildOf(part))).id());
        }
    }
}

/// The joint a back-sheathed weapon or shield rides on (the Mixamo upper spine).
const STOW_BONE: &str = "mixamorig:Spine2";
/// The joint a hip-sheathed one-hander rides on.
const HIP_BONE: &str = "mixamorig:Hips";

/// Sheathed fits: the part's transform under its bone (its mesh stays authored in the hand joint's
/// frame, so each is `inverse(bone) * placement * hand` at the bind pose, solved by
/// `tools/fit_stow.py` in the lab). Two-hander and staff lie diagonally across the back, hilt over
/// the right shoulder; the shield sits flat on the back; the one-hander hangs at the left hip.
const STOW_2H: Transform = stow(
    Vec3::new(-0.1416, 0.1352, 0.0319),
    [0.6824, 0.3138, 0.4538, 0.4795],
);
/// Head-heavy two-hander or staff (gear.json stow "2h_head"): head over the right shoulder, tilted.
const STOW_2H_HEAD: Transform = stow(
    Vec3::new(-0.2297, -0.3545, -0.0479),
    [-0.4842, 0.4923, -0.3515, 0.6321],
);
const STOW_HIP: Transform = stow(
    Vec3::new(0.009, -0.0289, -0.2006),
    [0.1594, -0.4099, 0.3404, 0.8311],
);
/// Pole-gripped one-hander (gear.json stow "1h_pole", the glaive: butt end behind the grip): same belt point, tipped back to ~70 deg from vertical.
const STOW_HIP_POLE: Transform = stow(
    Vec3::new(-0.1604, -0.0994, -0.385),
    [0.9012, 0.2821, -0.1089, -0.3103],
);
const STOW_SHIELD: Transform = stow(
    Vec3::new(-0.1447, 0.0135, 0.0573),
    [0.8113, 0.0881, -0.4106, -0.4067],
);

const fn stow(translation: Vec3, q: [f32; 4]) -> Transform {
    Transform {
        translation,
        rotation: Quat::from_xyzw(q[0], q[1], q[2], q[3]),
        scale: Vec3::ONE,
    }
}

/// Where a sheathed weapon rides (`true` = the hip bone, else the back bone) and its fit. WoW picks
/// the point by the item's `item_template.sheath` (what the server sent in the item query):
/// 1 two-hander and 2 staff on the back, 3 one-hander at the hip, 4 shield on the back (the same
/// table as `entities::equipment::resolve::placement`); 0 and the rest show nothing. Until the item
/// answer is cached, gear.json's `stow` ("2h", "1h", "shield") and the first three entries stand in.
fn stow_fit(entry: u32, kind: Option<&str>, sheath: Option<u8>) -> Option<(bool, Transform)> {
    let by_sheath = |s| match s {
        1 | 2 if kind == Some("2h_head") => Some((false, STOW_2H_HEAD)),
        1 | 2 => Some((false, STOW_2H)),
        3 if kind == Some("1h_pole") => Some((true, STOW_HIP_POLE)),
        3 => Some((true, STOW_HIP)),
        4 => Some((false, STOW_SHIELD)),
        _ => None,
    };
    match sheath {
        Some(s) => by_sheath(s),
        None => match (kind, entry) {
            (Some("2h" | "2h_head"), _) | (None, 990110) => by_sheath(1),
            (Some("1h" | "1h_pole"), _) | (None, 990100) => by_sheath(3),
            (Some("shield"), _) | (None, 990101) => by_sheath(4),
            _ => None,
        },
    }
}

/// Whether weapons ride on the back: stowed (sheath state 0), or mounted whatever the state.
fn sheathed(state: u8, mounted: bool) -> bool {
    state == 0 || mounted
}

/// A weapon or shield part that moves between its hand joint and its sheath point.
#[derive(Component)]
struct Stowable {
    hand: Entity,
    back: Entity,
    hip: Entity,
    entry: u32,
    kind: Option<String>,
    /// The sheath joint it currently rides on, while stowed.
    at: Option<Entity>,
    stowed: bool,
}

/// `EQUIPMENT_SLOT_RANGED`: a bow rides the left hand, a gun or thrown weapon the right (the part's
/// `bone` in gear.json), and only in sheath state 2 (`entities::equipment::resolve::placement`).
const RANGED_SLOT: u8 = 17;

/// `EQUIPMENT_SLOT_OFFHAND`: the shield or second weapon, which the left arm draws and stows.
const OFFHAND_SLOT: u8 = 16;

/// A ranged weapon part (slot 17): see [`show_ranged`].
#[derive(Component)]
struct RangedPart;

/// Whether the ranged weapon shows: the unit's ranged sheath is drawn.
fn ranged_shown(sheath_state: Option<u8>) -> bool {
    sheath_state == Some(2)
}

/// Show each [`RangedPart`] only while its unit has the ranged sheath drawn.
fn show_ranged(
    mut parts: Query<(&GearPartOf, &mut Visibility), With<RangedPart>>,
    followers: Query<(&Follower, Has<PaperDollBody>)>,
    units: Query<Option<&crate::creature_anim::AnimDriver>>,
) {
    for (of, mut vis) in &mut parts {
        let Ok((f, doll)) = followers.get(of.follower) else {
            continue;
        };
        let drawn = !doll
            && units
                .get(f.unit)
                .ok()
                .flatten()
                .is_some_and(|d| ranged_shown(d.sheath_state()));
        let want = if drawn {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        };
        if *vis != want {
            *vis = want;
        }
    }
}

/// Reparent each [`Stowable`] to its sheath point or the hand by its unit's sheath state and mount.
fn stow_gear(
    mut commands: Commands,
    mut parts: Query<(Entity, &GearPartOf, &mut Stowable, &mut Transform)>,
    followers: Query<(&Follower, Has<PaperDollBody>)>,
    units: Query<(
        Option<&crate::creature_anim::AnimDriver>,
        Option<&crate::app_core::session::ObjectStore>,
    )>,
    items: Res<crate::items::Items>,
) {
    for (e, of, mut st, mut tf) in &mut parts {
        let Ok((f, doll)) = followers.get(of.follower) else {
            continue;
        };
        let Ok((drv, store)) = units.get(f.unit) else {
            continue;
        };
        // The doll's weapons are always sheathed, on foot.
        let (drv, store) = if doll { (None, None) } else { (drv, store) };
        let state = drv.and_then(|d| d.sheath_state()).unwrap_or(0);
        let mounted = store.is_some_and(|s| s.0.unit_mount_display_id() != 0);
        let sheath = items.template_cached(st.entry).map(|i| i.sheath as u8);
        let slot = stow_fit(st.entry, st.kind.as_deref(), sheath)
            .map(|(hip, fit)| (if hip { st.hip } else { st.back }, fit));
        let stowed = sheathed(state, mounted);
        // Mid-ceremony the weapon changes hands at the clip's swap time, not when the state commits; mounting is instant.
        let (own, other) = if of.slot == OFFHAND_SLOT {
            (1, 0)
        } else {
            (0, 1)
        };
        let stowed = if mounted {
            stowed
        } else {
            f.cer[own]
                .as_ref()
                .or(f.cer[other].as_ref())
                .map_or(stowed, |c| c.stowed_now(stowed))
        };
        let want = stowed && slot.is_some();
        if want == st.stowed && (!want || st.at == slot.map(|s| s.0)) {
            continue;
        }
        st.stowed = want;
        match slot.filter(|_| want) {
            Some((bone, fit)) => {
                st.at = Some(bone);
                commands.entity(e).insert(ChildOf(bone));
                *tf = fit;
            }
            None => {
                st.at = None;
                commands.entity(e).insert(ChildOf(st.hand));
                *tf = Transform::IDENTITY;
            }
        }
    }
}

/// The equipment slot a helm sits in (`EQUIPMENT_SLOT_HEAD`).
const HELM_SLOT: u8 = 0;

/// The hero glTF's `Hair` node (`tools/hair_split.py` in the lab; a skull cap stays on the body):
/// hidden while a helm is worn, as WoW does, and tinted by `WorldTuning::anim.hair_tint` (a raw
/// multiply on the gamma-space texture, see `make_unlit`). Files without a `Hair` node are untouched.
#[allow(clippy::type_complexity)]
fn hair_look(
    mut commands: Commands,
    unculled: Query<(), With<bevy::camera::visibility::NoFrustumCulling>>,
    followers: Query<
        (Entity, Option<&Worn>),
        (With<Follower>, Without<crate::hero_look::HeroLook>),
    >,
    children: Query<&Children>,
    mut nodes: Query<(&Name, &mut Visibility)>,
    handles: Query<&MeshMaterial3d<StandardMaterial>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    tuning: Option<Res<crate::tuning::WorldTuning>>,
) {
    let [r, g, b] = crate::tuning::WorldTuning::get(&tuning).anim.hair_tint;
    let tint = Color::linear_rgb(r, g, b);
    for (fe, worn) in &followers {
        let hair = children
            .iter_descendants(fe)
            .find(|&e| nodes.get(e).is_ok_and(|(n, _)| n.as_str() == HAIR));
        let Some(hair) = hair else { continue };
        let helm = worn.is_some_and(|w| w.0.contains_key(&HELM_SLOT));
        if let Ok((_, mut v)) = nodes.get_mut(hair) {
            v.set_if_neq(if helm {
                Visibility::Hidden
            } else {
                Visibility::Inherited
            });
        }
        for e in children.iter_descendants(hair) {
            let Ok(h) = handles.get(e) else { continue };
            // Culled by its bind-pose bounds against the follower's transform, the small hair mesh
            // dropped out most frames (the body's bounds are big enough to hide this).
            if !unculled.contains(e) {
                commands
                    .entity(e)
                    .insert(bevy::camera::visibility::NoFrustumCulling);
            }
            // Only on a change: `get_mut` marks the material for re-upload.
            if materials.get(&h.0).is_some_and(|m| m.base_color != tint) {
                if let Some(mut m) = materials.get_mut(&h.0) {
                    m.base_color = tint;
                }
            }
        }
    }
}

/// The hair node's name in the hero glTF.
const HAIR: &str = "Hair";

/// A player's race and gender body in the appearance catalog, as its `custom://` base.
fn catalog_base(
    catalog: &Option<Res<crate::hero_look::HeroCatalog>>,
    store: Option<&crate::app_core::session::ObjectStore>,
) -> Option<String> {
    let (cat, store) = (catalog.as_ref()?.0.as_ref()?, store?);
    let body = cat.body(store.0.unit_race()?, store.0.unit_gender()?)?;
    Some(format!("custom://{}", body.base.as_ref()?))
}

/// A listed NPC (`WRATHPLUS_CUSTOM_NPCS`) on its race and gender's catalog base, wow_model or not.
fn npc_source(
    catalog: &Option<Res<crate::hero_look::HeroCatalog>>,
    store: Option<&crate::app_core::session::ObjectStore>,
) -> Option<(String, f32)> {
    let npc = npcs::of(store)?;
    let body = catalog.as_ref()?.0.as_ref()?.body(npc.race, npc.gender)?;
    Some((format!("custom://{}", body.base.as_ref()?), UNIT_SCALE))
}

/// Whether the catalog draws this player's race and gender as its own M2 (`Body::wow_model`).
fn wow_model(
    catalog: &Option<Res<crate::hero_look::HeroCatalog>>,
    store: Option<&crate::app_core::session::ObjectStore>,
) -> bool {
    let Some((cat, store)) = catalog.as_ref().and_then(|c| c.0.as_ref()).zip(store) else {
        return false;
    };
    let (Some(race), Some(gender)) = (store.0.unit_race(), store.0.unit_gender()) else {
        return false;
    };
    cat.race(race)
        .and_then(|r| r.body(gender))
        .is_some_and(|b| b.wow_model)
}

/// A player follower wearing its race and gender's catalog base takes its look from the server:
/// `PLAYER_BYTES` / `PLAYER_BYTES_2` (the bytes chosen at create), a worn helm, and the F10 hair
/// tint as an override only when it is set away from white. Others keep [`hair_look`].
#[allow(clippy::type_complexity)]
fn sync_looks(
    mut commands: Commands,
    catalog: Option<Res<crate::hero_look::HeroCatalog>>,
    followers: Query<(
        Entity,
        &Follower,
        Option<&Worn>,
        Option<&crate::hero_look::HeroLook>,
        Has<crate::hero_look::BlinkOff>,
    )>,
    units: Query<(
        &crate::net::NetEntity,
        Option<&crate::app_core::session::ObjectStore>,
    )>,
    tuning: Option<Res<crate::tuning::WorldTuning>>,
) {
    let tint = crate::tuning::WorldTuning::get(&tuning).anim.hair_tint;
    let hair_tint = (tint != [1.0; 3]).then_some(tint);
    for (fe, f, worn, had, eyes_off) in &followers {
        let Ok((net, store)) = units.get(f.unit) else {
            continue;
        };
        if net.kind == wrathplus_protocol::EntityKind::Unit {
            if let Some(npc) = npcs::of(store) {
                let look = npcs::look(npc, worn.is_some_and(|w| w.0.contains_key(&HELM_SLOT)));
                if had != Some(&look) {
                    commands.entity(fe).insert(look);
                }
            }
            continue;
        }
        if net.kind != wrathplus_protocol::EntityKind::Player
            || catalog_base(&catalog, store).as_ref() != Some(&f.src)
        {
            continue;
        }
        let Some(s) = store.map(|s| &s.0) else {
            continue;
        };
        let (Some(race), Some(gender), Some(pb)) =
            (s.unit_race(), s.unit_gender(), s.player_bytes())
        else {
            continue;
        };
        let look = crate::hero_look::HeroLook {
            race,
            gender,
            bytes: crate::hero_look::Bytes::from_player_bytes(pb, s.player_bytes_2().unwrap_or(0)),
            // Any worn helm hides the hair: a gear.json part (`Worn`) or an own helm shown by its display (item model).
            helm: worn.is_some_and(|w| w.0.contains_key(&HELM_SLOT))
                || s.player_visible_item_entry(HELM_SLOT).is_some_and(|e| e != 0),
            hair_tint,
        };
        if had != Some(&look) {
            commands.entity(fe).insert(look);
        }
        // A dead hero's eyes stay open.
        match (s.unit_is_dead(), eyes_off) {
            (true, false) => drop(commands.entity(fe).insert(crate::hero_look::BlinkOff)),
            (false, true) => drop(commands.entity(fe).remove::<crate::hero_look::BlinkOff>()),
            _ => {}
        }
    }
}

/// Repaint a follower's body when its skin layers change: base texture, then each layer by slot,
/// alpha-over, into the follower's own material.
#[allow(clippy::type_complexity)]
fn paint_skins(
    mut followers: Query<(
        Entity,
        &Follower,
        &mut Skins,
        Option<&crate::hero_look::HeroLook>,
    )>,
    children: Query<&Children>,
    mut bodies: Query<
        &mut MeshMaterial3d<StandardMaterial>,
        (
            With<bevy::mesh::skinning::SkinnedMesh>,
            Without<GearPartOf>,
            Without<crate::hero_look::LookPart>,
        ),
    >,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut images: ResMut<Assets<Image>>,
    parents: Query<&ChildOf>,
    names: Query<&Name>,
    material_names: Query<&bevy::gltf::GltfMaterialName>,
    mut private: ResMut<crate::hero_look::PrivateMats>,
) {
    // The hair mesh and a faces body's `Face` primitive have their own materials (hero_look composes the
    // face texture); skins paint the body's atlas only.
    let in_hair = |e: Entity| {
        parents
            .get(e)
            .is_ok_and(|p| names.get(p.parent()).is_ok_and(|n| n.as_str() == HAIR))
            || material_names.get(e).is_ok_and(|n| n.0 == "Face")
    };
    for (fe, f, mut s, look) in &mut followers {
        let gender = look.map_or(0, |l| l.gender);
        if gender != s.gender {
            s.gender = gender;
            s.dirty = true;
        }
        let pick = |h: &(Handle<Image>, Handle<Image>)| {
            if gender == 1 {
                h.1.clone()
            } else {
                h.0.clone()
            }
        };
        // A painted body carries its skin tint in the texture and a white material. A look change puts the
        // tint back on the material (`hero_look::apply_looks`): repaint with the new one.
        let on_mat = s.mat.as_ref().and_then(|h| materials.get(h)).map(|m| {
            let c = m.base_color.to_linear();
            [c.red, c.green, c.blue]
        });
        let white = |c: [f32; 3]| c.iter().all(|v| (v - 1.0).abs() < 1e-3);
        if s.baked.is_some() && on_mat.is_some_and(|c| !white(c)) {
            s.baked = None;
            s.dirty = true;
        }
        if !s.dirty
            || f.player.is_none()
            || s.layers.values().any(|h| images.get(&pick(h)).is_none())
        {
            continue;
        }
        let body: Vec<Entity> = children
            .iter_descendants(fe)
            .filter(|&e| bodies.contains(e) && !in_hair(e))
            .collect();
        let Some(&first) = body.first() else { continue };
        if s.mat.is_none() {
            let orig = bodies.get(first).map(|m| m.0.clone()).ok();
            let Some(m) = orig.as_ref().and_then(|h| materials.get(h)).cloned() else {
                continue;
            };
            s.base = m.base_color_texture.clone();
            let own = materials.add(m);
            private.0.insert(own.id());
            for &e in &body {
                if let Ok(mut mm) = bodies.get_mut(e) {
                    if Some(&mm.0) == orig.as_ref() {
                        mm.0 = own.clone();
                    }
                }
            }
            s.mat = Some(own);
        }
        s.dirty = false;
        let Some(base) = s.base.clone() else { continue };
        // The body material multiplies the whole texture by the skin tint, which would darken the clothes too
        // (and dividing it out of them clamps at white: a pale shirt came out skin-coloured on a dark skin,
        // blue trousers green). So the tint goes into the skin pixels and the material turns white.
        let t = s.baked.unwrap_or_else(|| {
            s.mat
                .as_ref()
                .and_then(|h| materials.get(h))
                .map_or([1.0; 3], |m| {
                    let c = m.base_color.to_linear();
                    [c.red, c.green, c.blue]
                })
        });
        let tex = if s.layers.is_empty() {
            Some(base)
        } else {
            let picked: Vec<Handle<Image>> = s.layers.values().map(pick).collect();
            composite_tinted(&mut images, &base, picked.iter(), t)
        };
        let painted = !s.layers.is_empty() && tex.is_some();
        if let (Some(tex), Some(mut m)) = (tex, s.mat.as_ref().and_then(|h| materials.get_mut(h))) {
            let a = m.base_color.to_linear().alpha;
            if painted {
                m.base_color = Color::linear_rgba(1.0, 1.0, 1.0, a);
                s.baked = Some(t);
            } else if s.baked.take().is_some() {
                m.base_color = Color::linear_rgba(t[0], t[1], t[2], a);
            }
            m.base_color_texture = Some(tex);
            info!(
                "custom_gltf: {:?} body painted with {} skin layer(s)",
                f.unit,
                s.layers.len()
            );
        }
    }
}

/// `base` with each layer alpha-over on top (gamma-space bytes, nearest sample when sizes differ).
pub(crate) fn composite<'a>(
    images: &mut Assets<Image>,
    base: &Handle<Image>,
    layers: impl Iterator<Item = &'a Handle<Image>>,
) -> Option<Handle<Image>> {
    composite_tinted(images, base, layers, [1.0; 3])
}

/// [`composite`] with the base multiplied by `tint` first (the skin tone, which the caller then takes off the
/// material), so the layers on top keep their own colours on any skin.
pub fn composite_tinted<'a>(
    images: &mut Assets<Image>,
    base: &Handle<Image>,
    layers: impl Iterator<Item = &'a Handle<Image>>,
    tint: [f32; 3],
) -> Option<Handle<Image>> {
    let mut out = images.get(base)?.clone();
    let (w, h) = (out.width() as usize, out.height() as usize);
    // Textures arrive with a CPU mip chain (texcap): paint level 0, then rebuild the chain below.
    out.texture_descriptor.mip_level_count = 1;
    let px = out.data.as_mut()?;
    if px.len() >= w * h * 4 {
        px.truncate(w * h * 4);
    }
    if px.len() != w * h * 4 {
        warn!(
            "custom_gltf: body texture is not RGBA8 ({} bytes for {w}x{h})",
            px.len()
        );
        return None;
    }
    if tint != [1.0; 3] {
        // The world renders in gamma space (see `make_unlit`): the material's tint multiplies the raw texture
        // bytes there, so the baked tint multiplies them the same way.
        for p in px.chunks_exact_mut(4) {
            for c in 0..3 {
                p[c] = (p[c] as f32 * tint[c]).round().min(255.0) as u8;
            }
        }
    }
    for l in layers {
        let Some(li) = images.get(l) else { continue };
        let (lw, lh) = (li.width() as usize, li.height() as usize);
        let Some(ld) = li.data.as_ref().filter(|d| d.len() >= lw * lh * 4) else {
            warn!("custom_gltf: skin layer is not RGBA8");
            continue;
        };
        for y in 0..h {
            let row = (y * lh / h) * lw;
            for x in 0..w {
                let s = (row + x * lw / w) * 4;
                let a = ld[s + 3] as u32;
                if a == 0 {
                    continue;
                }
                let d = (y * w + x) * 4;
                for c in 0..3 {
                    let lc = ld[s + c] as u32;
                    px[d + c] = ((lc * a + px[d + c] as u32 * (255 - a) + 127) / 255) as u8;
                }
            }
        }
    }
    // The world is gamma-space (see `make_unlit`).
    out.texture_descriptor.format = TextureFormat::Rgba8Unorm;
    texcap::cap_image(&mut out, texcap::tex_max());
    Some(images.add(out))
}

/// The skinned part's scene is only a carrier: copy its mesh and material onto a sibling of the
/// body mesh wearing the body's `SkinnedMesh` (same joints and inverse binds), then drop it.
#[allow(clippy::type_complexity)]
fn adopt_skinned_mesh(
    ready: On<WorldInstanceReady>,
    mut commands: Commands,
    pending: Query<&PendingSkin>,
    children: Query<&Children>,
    carried: Query<(&Mesh3d, &MeshMaterial3d<StandardMaterial>)>,
    bodies: Query<
        (
            &bevy::mesh::skinning::SkinnedMesh,
            &Transform,
            Option<&ChildOf>,
        ),
        (With<Mesh3d>, Without<crate::hero_look::LookPart>),
    >,
    worn: Query<&Worn>,
    names: Query<&Name>,
) {
    let root = ready.entity;
    commands.entity(root).despawn();
    let Ok(p) = pending.get(root) else { return };
    // The slot changed while the file loaded: the new entry has its own request.
    if worn.get(p.follower).ok().and_then(|w| w.0.get(&p.slot)) != Some(&p.entry) {
        return;
    }
    // Not the hair mesh: the part would sit under the `Hair` node and hide with it.
    let Some((skin, tf, parent)) = children
        .iter_descendants(p.follower)
        .filter_map(|e| bodies.get(e).ok())
        .find(|(_, _, c)| {
            !c.is_some_and(|c| names.get(c.parent()).is_ok_and(|n| n.as_str() == HAIR))
        })
    else {
        warn!("custom_gltf: skinned gear {}: no body mesh", p.entry);
        return;
    };
    for e in children.iter_descendants(root) {
        let Ok((mesh, mat)) = carried.get(e) else {
            continue;
        };
        let mut c = commands.spawn((
            CustomModel,
            GearPartOf {
                follower: p.follower,
                slot: p.slot,
            },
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
    use super::{clamp_scale, clip_for, is_hero, parse_entry, step_edge};

    /// A mipped body texture (texcap's chain) still composites: the gear layer lands on level 0.
    #[test]
    fn composite_paints_a_mipped_base() {
        use bevy::asset::RenderAssetUsages;
        use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
        let img = |px: [u8; 4]| {
            let mut i = bevy::image::Image::new(
                Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
                TextureDimension::D2,
                px.repeat(16),
                TextureFormat::Rgba8UnormSrgb,
                RenderAssetUsages::default(),
            );
            super::texcap::cap_image(&mut i, 1024);
            i
        };
        let mut images = bevy::asset::Assets::<bevy::image::Image>::default();
        let (base, layer) = (images.add(img([10, 10, 10, 255])), images.add(img([200, 0, 0, 255])));
        assert!(images.get(&base).unwrap().data.as_ref().unwrap().len() > 64, "base is mipped");
        let out = super::composite(&mut images, &base, [&layer].into_iter()).expect("composite");
        assert_eq!(images.get(&out).unwrap().data.as_ref().unwrap()[0], 200);
    }

    #[test]
    fn emote_anim_ids_play_their_own_clips_and_dance_loops() {
        // Emotes.dbc AnimID per slash command: wave 67, bow 66, cheer 68, dance 69, laugh 70, salute 113.
        for (id, clip) in [
            (60, "EmoteTalk"),
            (66, "EmoteBow"),
            (67, "EmoteWave"),
            (68, "EmoteCheer"),
            (70, "EmoteLaugh"),
            (74, "EmoteRoar"),
            (75, "EmotePray"),
            (76, "EmoteKiss"),
            (77, "EmoteCry"),
            (80, "EmoteApplaud"),
            (84, "EmotePoint"),
            (113, "EmoteSalute"),
            (185, "EmoteNod"),
            (186, "EmoteNo"),
        ] {
            assert_eq!(
                clip_for(Some(id), false, false)[0],
                (clip, false),
                "anim {id}"
            );
        }
        assert_eq!(
            clip_for(Some(69), false, false)[0],
            ("EmoteDance", true),
            "dance loops"
        );
        assert_eq!(
            clip_for(Some(67), false, false).last(),
            Some(&("Idle", true)),
            "one-shots return to idle"
        );
        assert_eq!(
            clip_for(Some(63), false, false)[0],
            ("Emote", false),
            "unmapped emote ids keep the generic clip"
        );
    }

    #[test]
    fn stand_state_poses_play_their_sit_and_sleep_clips() {
        // creature_anim `Special::Pose`: 96/97/98 sit, 99/100/101 sleep, 102..=104 chair loops.
        for (id, first, looped) in [
            (96, "SitDown", false),
            (97, "Sit", true),
            (98, "SitUp", false),
            (99, "SleepDown", false),
            (100, "Sleep", true),
            (101, "SleepUp", false),
            (102, "SitChair", true),
            (103, "SitChair", true),
            (104, "SitChair", true),
            (72, "Sit", true),
            (71, "Sleep", true),
        ] {
            assert_eq!(clip_for(Some(id), false, false)[0], (first, looped), "anim {id}");
            assert_eq!(
                clip_for(Some(id), false, false).last(),
                Some(&("Idle", true)),
                "anim {id}: a rig without the clip falls back to Idle"
            );
        }
        assert_eq!(clip_for(Some(96), false, false)[1], ("Sit", true), "no SitDown: straight to the loop");
    }

    /// Steps counted over `secs` of a `dur` s gait clip played at 60 fps; `None` name is a unit standing still.
    fn steps_over(name: Option<&'static str>, dur: f32, secs: f32) -> u32 {
        let (mut last, mut n, mut t) = (None, 0, 0.0f32);
        while t < secs {
            n += u32::from(step_edge(&mut last, name, t % dur, dur));
            t += 1.0 / 60.0;
        }
        n
    }

    #[test]
    fn a_moving_gltf_unit_steps_twice_per_cycle_and_a_still_one_never() {
        // 0.8 s cycle: 2 steps per 0.8 s, so 10 s gives 25 and the set-off step makes 26.
        assert!((25..=26).contains(&steps_over(Some("Walk"), 0.8, 10.0)));
        assert_eq!(steps_over(None, 0.8, 10.0), 0);
        let mut last = None;
        assert!(step_edge(&mut last, Some("Walk"), 0.0, 0.8), "setting off is a step");
        assert!(!step_edge(&mut last, Some("Run"), 0.5, 0.8), "a clip switch restarts the phase");
        assert!(step_edge(&mut last, Some("Run"), 0.1, 0.8), "wrapping the cycle is a step");
        assert!(!step_edge(&mut last, None, 0.0, 0.8));
        assert!(last.is_none(), "stopping forgets the phase");
    }

    #[test]
    fn sprint_plays_run_so_a_charge_runs() {
        assert_eq!(clip_for(Some(143), false, false)[0].0, "Run");
    }

    #[test]
    fn ranged_weapon_shows_only_in_sheath_state_2() {
        use super::ranged_shown;
        assert!(ranged_shown(Some(2)));
        assert!(!ranged_shown(Some(0)) && !ranged_shown(Some(1)) && !ranged_shown(None));
    }

    #[test]
    fn ranged_weapons_draw_hold_and_shoot_with_their_own_clips() {
        for (id, first, looped) in [
            (29, "BowHold", true),
            (105, "BowDraw", false),
            (109, "BowHold", true),
            (46, "BowShoot", false),
            (48, "RifleHold", true),
            (106, "RifleAim", false),
            (110, "RifleHold", true),
            (49, "RifleShoot", false),
            (108, "ThrowReady", true),
            (111, "ThrowReady", true),
            (112, "ThrowReady", true),
            (107, "ThrowAttack", false),
        ] {
            assert_eq!(
                clip_for(Some(id), false, false)[0],
                (first, looped),
                "anim {id}"
            );
        }
        assert!(clip_for(Some(46), false, false)
            .iter()
            .any(|c| c.0 == "Attack1")); // 1H fallback
        assert_eq!(
            clip_for(Some(105), false, false).last(),
            Some(&("Idle", true))
        );
    }

    #[test]
    fn two_handers_swing_and_ready_with_their_own_clips() {
        assert_eq!(clip_for(Some(18), false, false)[0].0, "Attack2H");
        assert_eq!(clip_for(Some(18), false, true)[0].0, "Attack2H_B");
        assert_eq!(clip_for(Some(27), false, false)[0], ("Ready2H", true));
        // A body without the 2H clips falls back to the one-hander's.
        assert!(clip_for(Some(18), false, false)
            .iter()
            .any(|c| c.0 == "Attack1"));
        assert!(clip_for(Some(27), false, false)
            .iter()
            .any(|c| c.0 == "Ready"));
        assert_eq!(clip_for(Some(17), false, false)[0].0, "Attack1");
        assert_eq!(clip_for(Some(26), false, false)[0].0, "Ready");
    }

    #[test]
    fn model_light_peaks_at_white_like_the_wow_clamp() {
        assert_eq!(clamp_scale([0.3; 3], [0.5; 3], 1.0, 1.0), 1.0);
        let k = clamp_scale([0.5, 0.4, 0.4], [0.8, 0.7, 0.6], 1.5, 1.0);
        assert!((k * (0.5 * 1.5 + 0.8) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn hero_bodies_are_the_base_files_in_hero() {
        assert!(is_hero("custom://gen/hero/hero_base.glb"));
        assert!(is_hero("gen/hero/female_base.glb"));
        assert!(!is_hero("gen/hero/hair/hair_m_crop.glb"));
        assert!(!is_hero("gen/npc/guard.glb"));
    }

    #[test]
    fn display_entries_take_an_optional_scale() {
        assert_eq!(
            parse_entry("903=wolf.glb@1"),
            Some((903, "wolf.glb", Some(1.0)))
        );
        assert_eq!(
            parse_entry(" 1428 = skeletons/Skeleton_Warrior.glb "),
            Some((1428, "skeletons/Skeleton_Warrior.glb", None))
        );
        assert_eq!(parse_entry("903=wolf.glb@x"), None);
        assert_eq!(parse_entry("nonsense"), None);
    }

    #[test]
    fn clips_follow_the_m2_animation() {
        assert_eq!(clip_for(Some(0), false, false)[0], ("Idle", true));
        assert_eq!(clip_for(Some(5), false, false)[0], ("Run", true));
        assert_eq!(clip_for(Some(17), false, false)[0], ("Attack1", false));
        assert_eq!(clip_for(Some(17), false, true)[0], ("Attack2", false));
        assert_eq!(clip_for(Some(0), true, false)[0], ("Death", false));
        // No Ready clip: Idle. A jump's air holds the one Jump clip (same name, no restart).
        assert_eq!(
            clip_for(Some(26), false, false).last(),
            Some(&("Idle", true))
        );
        assert_eq!(
            clip_for(Some(38), false, false).last(),
            Some(&("Jump", false))
        );
        assert_eq!(clip_for(Some(50), false, false)[0], ("Loot", false));
    }
}

#[cfg(test)]
mod stow_tests {
    use super::{sheathed, stow_fit, STOW_2H, STOW_2H_HEAD, STOW_HIP, STOW_HIP_POLE, STOW_SHIELD};

    #[test]
    fn stow_follows_the_item_sheath_type_like_wow() {
        assert_eq!(stow_fit(990200, None, Some(1)), Some((false, STOW_2H))); // two-hander: back
        assert_eq!(stow_fit(990200, None, Some(2)), Some((false, STOW_2H))); // staff: back
        assert_eq!(stow_fit(990200, None, Some(3)), Some((true, STOW_HIP))); // one-hander: hip
        assert_eq!(stow_fit(990200, None, Some(4)), Some((false, STOW_SHIELD)));
        assert_eq!(stow_fit(990200, Some("2h"), Some(0)), None); // the template wins over gear.json
        assert_eq!(stow_fit(990110, None, Some(3)), Some((true, STOW_HIP)));
        assert_eq!(
            stow_fit(990200, Some("2h_head"), Some(2)),
            Some((false, STOW_2H_HEAD))
        ); // head-heavy: head up
        assert_eq!(
            stow_fit(990200, Some("2h_head"), Some(3)),
            Some((true, STOW_HIP))
        );
        assert_eq!(
            stow_fit(990200, Some("1h_pole"), Some(3)),
            Some((true, STOW_HIP_POLE))
        ); // glaive: own hip fit
    }

    #[test]
    fn stow_before_the_item_answer_uses_gear_json_then_the_first_three_entries() {
        assert_eq!(stow_fit(990200, Some("2h"), None), Some((false, STOW_2H)));
        assert_eq!(stow_fit(990200, Some("1h"), None), Some((true, STOW_HIP)));
        assert_eq!(
            stow_fit(990200, Some("shield"), None),
            Some((false, STOW_SHIELD))
        );
        assert_eq!(stow_fit(990110, None, None), Some((false, STOW_2H)));
        assert_eq!(stow_fit(990100, None, None), Some((true, STOW_HIP)));
        assert_eq!(stow_fit(990101, None, None), Some((false, STOW_SHIELD)));
        assert_eq!(stow_fit(990102, None, None), None);
        assert_eq!(stow_fit(990102, Some("bogus"), None), None);
    }

    #[test]
    fn sheathed_when_stowed_or_mounted() {
        assert!(sheathed(0, false));
        assert!(!sheathed(1, false));
        assert!(!sheathed(2, false));
        assert!(sheathed(1, true));
        assert!(sheathed(2, true));
        assert!(sheathed(0, true));
    }
}
