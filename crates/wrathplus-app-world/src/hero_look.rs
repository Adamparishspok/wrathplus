//! Data-driven hero appearance: the catalog (`WRATHPLUS_CUSTOM_APPEARANCE=<appearance.json>`) and
//! the [`HeroLook`] component that dresses a hero glTF scene from the five appearance bytes.
//!
//! The catalog lists, per race and gender, the base glTF and each choice list: skins, faces, hair
//! styles, hair colours and features (WoW's facial hair). A list's position is the byte the client
//! sends in `CMSG_CHAR_CREATE` and reads back from `PLAYER_BYTES` / `PLAYER_BYTES_2` and the
//! character enum, so lists are append-only. An entry whose file is missing or whose index is past
//! the gender's server limit (`CharSections.dbc`) is marked unavailable: never offered, and a byte
//! naming it falls back to entry 0 (a missing `texture` only drops the texture). A gender without a
//! `base` (or whose base file is missing) carries the `reason` it is disabled.
//!
//! Choice fields (all optional): `tint` (raw RGB multiply on the gamma-space texels, see
//! `make_unlit`), `texture` (skin: the body texture; hair style: the hair's tintable texture),
//! `layer` (face/feature: RGBA alpha-over the body texture, in its UV space), `shade` / `paint` / `brows` (face: its
//! layers on the body's `face_base`, composed into the base glTF's `Face` material, see [`compose_face`]), `node` (a node of
//! the base glTF to show; the list's other nodes hide), `file` (hair style: a skinned glTF on the
//! body's skeleton; feature: a rigid glTF under `bone`). Files are `custom://` paths.
//!
//! Put a [`HeroLook`] on a hero scene root (a world follower, the lab's camp heroes) and
//! [`apply_looks`] keeps the scene in step: the body's own material tinted and textured, the hair
//! node or attached hair glTF shown (hidden under a helm) and tinted, feature parts attached.

use std::collections::HashSet;
use std::path::Path;

use bevy::camera::visibility::NoFrustumCulling;
use bevy::gltf::{GltfAssetLabel, GltfMaterialName};
use bevy::mesh::skinning::SkinnedMesh;
use bevy::prelude::*;
use bevy::render::render_resource::TextureFormat;
use bevy::world_serialization::WorldInstanceReady;

/// The joint the eyelids and bone-less features hang under.
const HEAD_BONE: &str = "mixamorig:Head";

/// The catalog file.
pub const ENV: &str = "WRATHPLUS_CUSTOM_APPEARANCE";

#[derive(serde::Deserialize, Clone, Debug, Default)]
pub struct Catalog {
    pub races: Vec<Race>,
}

#[derive(serde::Deserialize, Clone, Debug, Default)]
pub struct Race {
    /// `ChrRaces.dbc` id.
    pub id: u8,
    pub name: String,
    /// `alliance` or `horde`.
    #[serde(default)]
    pub side: String,
    /// The classes the realm lets this race create (`playercreateinfo`).
    #[serde(default)]
    pub classes: Vec<u8>,
    #[serde(default)]
    pub genders: Genders,
}

#[derive(serde::Deserialize, Clone, Debug, Default)]
pub struct Genders {
    pub male: Option<Body>,
    pub female: Option<Body>,
}

/// One race and gender: the base model and its choices.
#[derive(serde::Deserialize, Clone, Debug, Default)]
pub struct Body {
    /// The base glTF (`custom://` path); none means the gender is disabled with `reason`.
    pub base: Option<String>,
    pub reason: Option<String>,
    /// The blink: a glTF with one skin-coloured patch per eye (nodes `LidL`, `LidR`), under the Head
    /// joint, scaled about its origin from 0 (open, hidden) to 1 (shut). Missing file = no blink.
    pub eyelids: Option<String>,
    /// The skin under the face options' layers, in the UV of the base glTF's `Face` material (its own face texture, as
    /// WoW's CharSections face rows sit on the skin texture). Missing file = the faces keep the glTF's face texture.
    pub face_base: Option<String>,
    /// In the world the player keeps its M2 (our body on WoW's skeleton in the lab-models pack, textured by
    /// CharSections and equipment like a stock character). It is the one standard player model: the camp's create
    /// preview and select rows stand the same M2 (mmo-bevy-lab docs/player-model.md); `base` dresses glTF NPCs only.
    #[serde(default)]
    pub wow_model: bool,
    #[serde(default)]
    pub limits: Limits,
    #[serde(default)]
    pub skins: Vec<Choice>,
    #[serde(default)]
    pub faces: Vec<Choice>,
    #[serde(default)]
    pub hair_styles: Vec<Choice>,
    #[serde(default)]
    pub hair_colors: Vec<Choice>,
    #[serde(default)]
    pub features: Vec<Choice>,
}

/// How many values of each byte the server accepts at create (`CharSections.dbc` rows flagged
/// for players, `CharacterFacialHairStyles.dbc` for features); absent is unlimited.
#[derive(serde::Deserialize, Clone, Copy, Debug)]
pub struct Limits {
    #[serde(default = "unlimited")]
    pub skin: u16,
    #[serde(default = "unlimited")]
    pub face: u16,
    #[serde(default = "unlimited")]
    pub hair_style: u16,
    #[serde(default = "unlimited")]
    pub hair_color: u16,
    #[serde(default = "unlimited")]
    pub features: u16,
}

fn unlimited() -> u16 {
    256
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            skin: 256,
            face: 256,
            hair_style: 256,
            hair_color: 256,
            features: 256,
        }
    }
}

#[derive(serde::Deserialize, Clone, Debug, Default)]
pub struct Choice {
    pub name: String,
    pub tint: Option<[f32; 3]>,
    pub texture: Option<String>,
    pub layer: Option<String>,
    pub node: Option<String>,
    pub file: Option<String>,
    pub bone: Option<String>,
    /// Face layers on `Body::face_base` (WoW's face lower/upper textures): RGB mod2x shading with A, absolute colours
    /// with A (the eyes), grey strand luminance in R with A (brows, stubble: coloured by the hair colour).
    pub shade: Option<String>,
    pub paint: Option<String>,
    pub brows: Option<String>,
    /// Hair style: the scalp under its geoset, WoW's hair-coloured scalp texture layer (`ScalpUpper` / `ScalpLower`)
    /// on the face texture, composed last: grey strand luminance in R with A, coloured by the hair colour. A style
    /// whose mesh leaves the scalp bare (ponytails: only the tail is a mesh) names one.
    pub scalp: Option<String>,
    /// A feature that takes the hair colour (facial hair: WoW tints it like the hair).
    #[serde(default)]
    pub tint_hair: bool,
    /// Why it is not offered (a missing file, past the server limit); `None` = available.
    #[serde(skip)]
    pub unavailable: Option<String>,
}

impl Choice {
    pub fn ok(&self) -> bool {
        self.unavailable.is_none()
    }
}

/// The five appearance choices.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Skin,
    Face,
    HairStyle,
    HairColor,
    Features,
}

impl Kind {
    pub const ALL: [Kind; 5] = [
        Kind::Skin,
        Kind::Face,
        Kind::HairStyle,
        Kind::HairColor,
        Kind::Features,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Kind::Skin => "Skin Color",
            Kind::Face => "Face",
            Kind::HairStyle => "Hair Style",
            Kind::HairColor => "Hair Color",
            Kind::Features => "Features",
        }
    }
}

/// The appearance bytes: `CMSG_CHAR_CREATE` order, `PLAYER_BYTES` 0-3 and `PLAYER_BYTES_2` 0.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Bytes {
    pub skin: u8,
    pub face: u8,
    pub hair_style: u8,
    pub hair_color: u8,
    /// WoW's facial hair byte (`characters.facialStyle`).
    pub features: u8,
}

impl Bytes {
    /// From `PLAYER_BYTES` (skin, face, hair style, hair colour) and `PLAYER_BYTES_2` (facial hair).
    pub fn from_player_bytes(pb: u32, pb2: u32) -> Self {
        let b = pb.to_le_bytes();
        Self {
            skin: b[0],
            face: b[1],
            hair_style: b[2],
            hair_color: b[3],
            features: (pb2 & 0xff) as u8,
        }
    }

    pub fn get(&self, k: Kind) -> u8 {
        match k {
            Kind::Skin => self.skin,
            Kind::Face => self.face,
            Kind::HairStyle => self.hair_style,
            Kind::HairColor => self.hair_color,
            Kind::Features => self.features,
        }
    }

    pub fn set(&mut self, k: Kind, v: u8) {
        match k {
            Kind::Skin => self.skin = v,
            Kind::Face => self.face = v,
            Kind::HairStyle => self.hair_style = v,
            Kind::HairColor => self.hair_color = v,
            Kind::Features => self.features = v,
        }
    }
}

impl Catalog {
    pub fn parse(text: &str) -> Result<Self, String> {
        serde_json::from_str(text).map_err(|e| e.to_string())
    }

    /// Read and check a catalog; files resolve against `root` (the `custom://` folder).
    pub fn load(path: &Path, root: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut c = Self::parse(&text)?;
        for line in c.check(|rel| root.join(rel).is_file()) {
            info!("hero_look: {line}");
        }
        Ok(c)
    }

    /// Mark what cannot be used: a base file that is missing disables its gender; an entry past
    /// the server limit or with a missing file is unavailable. Returns one line per thing dropped.
    pub fn check(&mut self, exists: impl Fn(&str) -> bool) -> Vec<String> {
        let mut log = Vec::new();
        for race in &mut self.races {
            for (gender, body) in [
                ("male", &mut race.genders.male),
                ("female", &mut race.genders.female),
            ] {
                let Some(body) = body.as_mut() else { continue };
                if let Some(base) = body.base.clone().filter(|b| !exists(b.as_str())) {
                    log.push(format!(
                        "{} {gender}: base {base} is missing, gender disabled",
                        race.name
                    ));
                    body.base = None;
                    body.reason
                        .get_or_insert_with(|| format!("Its model ({base}) is missing."));
                }
                if let Some(f) = body.eyelids.take_if(|f| !exists(f.as_str())) {
                    log.push(format!(
                        "{} {gender}: eyelids {f} is missing, no blink",
                        race.name
                    ));
                }
                if let Some(f) = body.face_base.take_if(|f| !exists(f.as_str())) {
                    log.push(format!("{} {gender}: face base {f} is missing, faces keep the model's face texture", race.name));
                }
                let lim = body.limits;
                for kind in Kind::ALL {
                    let max = match kind {
                        Kind::Skin => lim.skin,
                        Kind::Face => lim.face,
                        Kind::HairStyle => lim.hair_style,
                        Kind::HairColor => lim.hair_color,
                        Kind::Features => lim.features,
                    } as usize;
                    for (i, c) in body.list_mut(kind).iter_mut().enumerate() {
                        // A missing texture only drops the texture (the entry keeps its tint or
                        // node: hair style 0 must not vanish for want of its tintable copy).
                        if let Some(t) = c.texture.take_if(|t| !exists(t.as_str())) {
                            log.push(format!(
                                "{} {gender} {} {i} {:?}: texture {t} is missing, dropped",
                                race.name,
                                kind.label(),
                                c.name
                            ));
                        }
                        let missing = [&c.layer, &c.file, &c.shade, &c.paint, &c.brows, &c.scalp]
                            .into_iter()
                            .flatten()
                            .find(|f| !exists(f.as_str()))
                            .cloned();
                        c.unavailable = if i >= max {
                            Some(format!("index {i} is past the server limit {max}"))
                        } else {
                            missing.map(|f| format!("file {f} is missing"))
                        };
                        if let Some(why) = &c.unavailable {
                            log.push(format!(
                                "{} {gender} {} {i} {:?} skipped: {why}",
                                race.name,
                                kind.label(),
                                c.name
                            ));
                        }
                    }
                }
            }
        }
        log
    }

    pub fn race(&self, id: u8) -> Option<&Race> {
        self.races.iter().find(|r| r.id == id)
    }

    /// The usable body for a race and gender (0 male, 1 female), if it has a base model.
    pub fn body(&self, race: u8, gender: u8) -> Option<&Body> {
        self.race(race)
            .and_then(|r| r.body(gender))
            .filter(|b| b.base.is_some())
    }
}

impl Race {
    /// The gender's entry, usable or not (0 male, 1 female).
    pub fn body(&self, gender: u8) -> Option<&Body> {
        if gender == 0 {
            self.genders.male.as_ref()
        } else {
            self.genders.female.as_ref()
        }
    }

    /// Whether the race can be picked: any gender with a base model.
    pub fn playable(&self) -> bool {
        (0..2).any(|g| self.body(g).is_some_and(|b| b.base.is_some()))
    }
}

impl Body {
    pub fn list(&self, k: Kind) -> &[Choice] {
        match k {
            Kind::Skin => &self.skins,
            Kind::Face => &self.faces,
            Kind::HairStyle => &self.hair_styles,
            Kind::HairColor => &self.hair_colors,
            Kind::Features => &self.features,
        }
    }

    fn list_mut(&mut self, k: Kind) -> &mut Vec<Choice> {
        match k {
            Kind::Skin => &mut self.skins,
            Kind::Face => &mut self.faces,
            Kind::HairStyle => &mut self.hair_styles,
            Kind::HairColor => &mut self.hair_colors,
            Kind::Features => &mut self.features,
        }
    }

    /// The entry a byte names; an unavailable or unknown index falls back to entry 0 (when usable).
    pub fn pick(&self, k: Kind, i: u8) -> Option<&Choice> {
        let l = self.list(k);
        l.get(i as usize)
            .filter(|c| c.ok())
            .or_else(|| l.first().filter(|c| c.ok()))
    }

    /// The byte to send for `i`: itself when usable, else the fallback's (0).
    pub fn valid(&self, k: Kind, i: u8) -> u8 {
        if self.list(k).get(i as usize).is_some_and(|c| c.ok()) {
            i
        } else {
            0
        }
    }

    /// The next usable index from `cur` in `dir` (+1 / -1), wrapping; `cur` when none other is.
    pub fn step(&self, k: Kind, cur: u8, dir: i32) -> u8 {
        let l = self.list(k);
        let n = l.len() as i32;
        for d in 1..=n {
            let i = (cur as i32 + dir.signum() * d).rem_euclid(n.max(1));
            if l[i as usize].ok() {
                return i as u8;
            }
        }
        cur
    }

    /// How many entries are usable.
    pub fn usable(&self, k: Kind) -> usize {
        self.list(k).iter().filter(|c| c.ok()).count()
    }

    /// Every byte valid (each the fallback when its own entry is not).
    pub fn sanitize(&self, b: Bytes) -> Bytes {
        let mut out = b;
        for k in Kind::ALL {
            out.set(k, self.valid(k, b.get(k)));
        }
        out
    }

    /// A random usable choice per byte from `roll` (any source of numbers).
    pub fn random(&self, mut roll: impl FnMut() -> u32) -> Bytes {
        let mut b = Bytes::default();
        for k in Kind::ALL {
            let ok: Vec<usize> = self
                .list(k)
                .iter()
                .enumerate()
                .filter(|(_, c)| c.ok())
                .map(|(i, _)| i)
                .collect();
            if !ok.is_empty() {
                b.set(k, ok[roll() as usize % ok.len()] as u8);
            }
        }
        b
    }
}

/// The loaded catalog (absent when `ENV` is unset or unreadable).
#[derive(Resource, Default)]
pub struct HeroCatalog(pub Option<Catalog>);

/// A hero scene root's look: race, gender, the bytes, a helm hiding the hair, and a hair tint that
/// overrides the catalog's (the F10 panel's, when set away from white).
#[derive(Component, Clone, Debug, PartialEq)]
pub struct HeroLook {
    pub race: u8,
    pub gender: u8,
    pub bytes: Bytes,
    pub helm: bool,
    pub hair_tint: Option<[f32; 3]>,
}

/// Materials private to one hero (the look's copies, `paint_skins`' copies): edited in place, never
/// cloned again. Shared glTF materials are cloned before a per-hero change.
#[derive(Resource, Default)]
pub struct PrivateMats(pub HashSet<AssetId<StandardMaterial>>);

/// What the look last applied on a root, and what it is still waiting for.
#[derive(Component, Default)]
pub struct LookState {
    applied: Option<HeroLook>,
    /// The body's original base texture and colour (before any skin or layer).
    orig: Option<(Option<Handle<Image>>, Color)>,
    /// The spawned hair file and feature file, with the choice they were spawned for.
    hair_part: Option<(String, Entity)>,
    feature_part: Option<(String, Entity)>,
    /// The eyelid scene under the Head joint, and the lid material's colour as the file has it.
    lids: Option<Entity>,
    lid_base: Option<Color>,
    /// Strong handles to the look's textures: a load whose last handle drops is cancelled.
    held: Vec<Handle<Image>>,
    /// The composed face texture and what it was composed from (face byte, hair style byte, skin tint, hair tint).
    face_tex: Option<((u8, u8, [f32; 3], [f32; 3]), Handle<Image>)>,
    /// The wait for the Face primitive was logged (once per root).
    face_wait_logged: bool,
}

/// A part the look attached (hair glTF meshes, a feature's scene), by owner root.
#[derive(Component)]
pub struct LookPart {
    pub owner: Entity,
    pub hair: bool,
}

/// On a hair file's temporary scene: its meshes move onto the owner's body mesh's skin once loaded.
#[derive(Component)]
struct PendingHair {
    owner: Entity,
    /// The body mesh (not one under a listed node like the base `Hair`, which hides when a hair file is chosen).
    body: Entity,
}

pub struct HeroLookPlugin;

impl Plugin for HeroLookPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<PrivateMats>();
        let catalog = std::env::var_os(ENV).and_then(|path| {
            let root = crate::custom_gltf::custom_root()?;
            Catalog::load(Path::new(&path), &root)
                .map_err(|e| error!("DATA REJECTED: hero_look catalog: {e}"))
                .ok()
        });
        if let Some(c) = &catalog {
            info!(
                "hero_look: catalog with {} race(s), {} playable",
                c.races.len(),
                c.races.iter().filter(|r| r.playable()).count()
            );
        }
        app.insert_resource(HeroCatalog(catalog));
        app.add_systems(Update, apply_looks.in_set(LookSet));
        app.add_systems(Update, (keep_faces, blink_eyelids).after(LookSet));
    }
}

/// The Face primitive is never frustum-culled (a small skinned mesh's bind-pose bounds dropped it from some roots: a
/// flat, faceless head), and the composed face texture stays on it: anything that replaces the material or its texture after
/// [`apply_looks`] (a skin painter, a scene respawn) would leave the base skin there for good, as the look reads as applied.
fn keep_faces(
    mut commands: Commands,
    unculled: Query<(), With<NoFrustumCulling>>,
    roots: Query<(Entity, &LookState)>,
    children: Query<&Children>,
    mut faces: Query<(&GltfMaterialName, &mut MeshMaterial3d<StandardMaterial>), With<SkinnedMesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut private: ResMut<PrivateMats>,
    mut log: Local<HashSet<Entity>>,
) {
    for (root, state) in &roots {
        let Some((_, tex)) = &state.face_tex else {
            continue;
        };
        for e in children.iter_descendants(root) {
            let Ok((n, mut m)) = faces.get_mut(e) else {
                continue;
            };
            if n.0 != "Face" {
                continue;
            }
            let Some(mat) = materials.get(&m.0) else {
                continue;
            };
            if !unculled.contains(e) {
                commands.entity(e).insert(NoFrustumCulling);
            }
            if mat.base_color_texture.as_ref() == Some(tex) {
                continue;
            }
            if log.insert(e) {
                warn!("hero_look: {root:?} Face primitive lost its composed texture, put back");
            }
            let mut fixed = mat.clone();
            fixed.base_color_texture = Some(tex.clone());
            if private.0.contains(&m.0.id()) {
                let _ = materials.insert(m.0.id(), fixed);
            } else {
                let h = materials.add(fixed);
                private.0.insert(h.id());
                m.0 = h;
            }
        }
    }
}

/// Where [`apply_looks`] runs (`paint_skins` goes after it).
#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub struct LookSet;

fn srgb_view(images: &mut Assets<Image>, h: &Handle<Image>) -> bool {
    let Some(mut img) = images.get_mut(h) else {
        return false;
    };
    if img.texture_descriptor.format == TextureFormat::Rgba8UnormSrgb {
        img.texture_descriptor.format = TextureFormat::Rgba8Unorm;
    }
    true
}

/// The material on `e`, made private to this hero first (cloned once if shared).
fn own_material(
    e: Entity,
    mats: &mut Query<&mut MeshMaterial3d<StandardMaterial>>,
    materials: &mut Assets<StandardMaterial>,
    private: &mut PrivateMats,
) -> Option<Handle<StandardMaterial>> {
    let mut mm = mats.get_mut(e).ok()?;
    if !private.0.contains(&mm.0.id()) {
        let mine = materials.get(&mm.0)?.clone();
        let copy = materials.add(mine);
        private.0.insert(copy.id());
        mm.0 = copy;
    }
    Some(mm.0.clone())
}

fn rgb(c: [f32; 3]) -> Color {
    Color::linear_rgb(c[0], c[1], c[2])
}

/// Keep each [`HeroLook`] root's scene in step with its look. Idempotent; a look waiting on a
/// texture or part load is applied again next frame.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn apply_looks(
    mut commands: Commands,
    catalog: Res<HeroCatalog>,
    assets: Res<AssetServer>,
    mut roots: Query<(Entity, &HeroLook, Option<&mut LookState>)>,
    children: Query<&Children>,
    names: Query<&Name>,
    parents: Query<&ChildOf>,
    bodies: Query<Option<&GltfMaterialName>, (With<SkinnedMesh>, With<Mesh3d>, With<Name>)>,
    meshes: Query<(), With<Mesh3d>>,
    parts: Query<&LookPart>,
    unculled: Query<(), With<NoFrustumCulling>>,
    mut vis: Query<&mut Visibility>,
    mut mats: Query<&mut MeshMaterial3d<StandardMaterial>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut images: ResMut<Assets<Image>>,
    mut private: ResMut<PrivateMats>,
) {
    let Some(cat) = catalog.0.as_ref() else {
        return;
    };
    for (root, look, state) in &mut roots {
        let Some(mut state) = state else {
            commands.entity(root).insert(LookState::default());
            continue;
        };
        if state.applied.as_ref() == Some(look) {
            continue;
        }
        let Some(body) = cat.body(look.race, look.gender) else {
            warn!(
                "hero_look: {root:?} race {} gender {} has no body in the catalog",
                look.race, look.gender
            );
            state.applied = Some(look.clone());
            continue;
        };
        let pick = |k| body.pick(k, look.bytes.get(k));
        let (skin, face, hair, color, feature) = (
            pick(Kind::Skin),
            pick(Kind::Face),
            pick(Kind::HairStyle),
            pick(Kind::HairColor),
            pick(Kind::Features),
        );
        // Nodes the lists name: the chosen ones show, the rest hide.
        let node_of = |e: Entity| names.get(e).ok().map(|n| n.as_str().to_string());
        let listed: HashSet<&str> = [Kind::Face, Kind::HairStyle, Kind::Features]
            .into_iter()
            .flat_map(|k| body.list(k).iter().filter_map(|c| c.node.as_deref()))
            .collect();
        let hair_node = hair.and_then(|c| c.node.as_deref());
        let shown: HashSet<&str> = [face, feature]
            .into_iter()
            .flatten()
            .filter_map(|c| c.node.as_deref())
            .chain(hair_node)
            .collect();
        let all: Vec<Entity> = children.iter_descendants(root).collect();
        // Not ready yet: no body mesh.
        let under_listed = |e: Entity| {
            parents
                .iter_ancestors(e)
                .take_while(|&a| a != root)
                .any(|a| names.get(a).is_ok_and(|n| listed.contains(n.as_str())))
        };
        let body_meshes: Vec<Entity> = all
            .iter()
            .copied()
            .filter(|&e| bodies.contains(e) && !parts.contains(e) && !under_listed(e))
            .collect();
        // A faces body's `Face` primitive (its own face texture) is dressed apart from the skin.
        let (face_meshes, body_meshes): (Vec<Entity>, Vec<Entity>) =
            body_meshes.into_iter().partition(|&e| {
                bodies
                    .get(e)
                    .is_ok_and(|n| n.is_some_and(|n| n.0 == "Face"))
            });
        if body_meshes.is_empty() {
            continue;
        }
        let mut waiting = false;
        // A faces body's Face primitive is told apart by its `GltfMaterialName`, which can land a frame after the mesh:
        // without it the primitive would be dressed as body (flat skin) and, the look being applied, never revisited.
        if body.face_base.is_some() && face_meshes.is_empty() {
            if !state.face_wait_logged {
                info!("hero_look: {root:?} faces body: no Face primitive yet, waiting");
                state.face_wait_logged = true;
            }
            waiting = true;
        }
        for &e in &all {
            let Some(n) = node_of(e) else { continue };
            if !listed.contains(n.as_str()) {
                continue;
            }
            let on = shown.contains(n.as_str()) && !(Some(n.as_str()) == hair_node && look.helm);
            if let Ok(mut v) = vis.get_mut(e) {
                v.set_if_neq(if on {
                    Visibility::Inherited
                } else {
                    Visibility::Hidden
                });
            }
        }

        // Body: skin tint, skin texture, face and feature layers on the body's own material.
        let first = body_meshes[0];
        if state.orig.is_none() {
            let m = mats.get(first).ok().and_then(|h| materials.get(&h.0));
            state.orig = Some((
                m.and_then(|m| m.base_color_texture.clone()),
                m.map_or(Color::WHITE, |m| m.base_color),
            ));
        }
        let (orig_tex, orig_col) = state.orig.clone().unwrap_or((None, Color::WHITE));
        let skin_tex = skin
            .and_then(|c| c.texture.as_ref())
            .map(|f| assets.load::<Image>(format!("custom://{f}")));
        let base_tex = skin_tex.clone().or(orig_tex);
        let layers: Vec<Handle<Image>> = [face, feature]
            .into_iter()
            .flatten()
            .filter_map(|c| c.layer.as_ref())
            .map(|f| assets.load(format!("custom://{f}")))
            .collect();
        let tex = match &base_tex {
            Some(b) if !layers.is_empty() => {
                if images.get(b).is_none() || layers.iter().any(|l| images.get(l).is_none()) {
                    waiting = true;
                    None
                } else {
                    // shortcut: a gear skin layer (`paint_skins`) repaints from the original texture
                    // and drops face/feature layers until the look changes; compose both in one pass
                    // once face layers ship.
                    crate::custom_gltf::composite(&mut images, b, layers.iter())
                }
            }
            Some(b) => {
                if !srgb_view(&mut images, b) && skin_tex.is_some() {
                    waiting = true;
                }
                Some(b.clone())
            }
            None => None,
        };
        let tint = skin.and_then(|c| c.tint).unwrap_or([1.0; 3]);
        let o = orig_col.to_linear();
        let col = Color::linear_rgba(
            o.red * tint[0],
            o.green * tint[1],
            o.blue * tint[2],
            o.alpha,
        );
        for &e in &body_meshes {
            let Some(h) = own_material(e, &mut mats, &mut materials, &mut private) else {
                continue;
            };
            if let Some(mut m) = materials.get_mut(&h) {
                m.base_color = col;
                if !waiting && (skin_tex.is_some() || !layers.is_empty()) {
                    m.base_color_texture = tex.clone();
                }
            }
        }

        // Face: the face option's layers composed on the face skin, the skin and hair tints baked in (the material stays
        // untinted); without layers the face is tinted like the body.
        let hair_tint = look
            .hair_tint
            .or(color.and_then(|c| c.tint))
            .unwrap_or([1.0; 3]);
        let face_files: Vec<Option<&String>> = match (&body.face_base, face) {
            (Some(fb), Some(c)) if c.shade.is_some() || c.paint.is_some() || c.brows.is_some() => {
                vec![
                    Some(fb),
                    c.shade.as_ref(),
                    c.paint.as_ref(),
                    c.brows.as_ref(),
                    hair.and_then(|h| h.scalp.as_ref()),
                ]
            }
            _ => Vec::new(),
        };
        let face_layers: Vec<Option<Handle<Image>>> = face_files
            .iter()
            .map(|f| f.map(|f| assets.load::<Image>(format!("custom://{f}"))))
            .collect();
        let face_tex = if face_layers.is_empty() {
            None
        } else {
            let key = (
                body.valid(Kind::Face, look.bytes.face),
                body.valid(Kind::HairStyle, look.bytes.hair_style),
                tint,
                hair_tint,
            );
            match &state.face_tex {
                Some((k, h)) if *k == key => Some(h.clone()),
                _ => match compose_face_image(&images, &face_layers) {
                    Some(px) => {
                        let h = images.add(px(tint, hair_tint));
                        state.face_tex = Some((key, h.clone()));
                        Some(h)
                    }
                    None => {
                        waiting = true;
                        None
                    }
                },
            }
        };
        for &e in &face_meshes {
            let Some(h) = own_material(e, &mut mats, &mut materials, &mut private) else {
                continue;
            };
            if let Some(mut m) = materials.get_mut(&h) {
                match &face_tex {
                    Some(t) => {
                        m.base_color = orig_col;
                        m.base_color_texture = Some(t.clone());
                    }
                    None if face_layers.is_empty() => m.base_color = col,
                    None => {}
                }
            }
        }

        // Hair: an attached file replaces the node (spawned once per choice).
        let want_file = hair.and_then(|c| c.file.clone());
        if state.hair_part.as_ref().map(|p| &p.0) != want_file.as_ref() {
            if let Some((_, e)) = state.hair_part.take() {
                despawn_parts(&mut commands, root, true, e, &all, &parts);
            }
            if let Some(f) = &want_file {
                let scene = commands
                    .spawn((
                        PendingHair {
                            owner: root,
                            body: first,
                        },
                        WorldAssetRoot(
                            assets
                                .load(GltfAssetLabel::Scene(0).from_asset(format!("custom://{f}"))),
                        ),
                    ))
                    .observe(crate::custom_gltf::make_unlit)
                    .observe(adopt_hair)
                    .id();
                state.hair_part = Some((f.clone(), scene));
                waiting = true;
            }
        }
        let hair_meshes: Vec<Entity> = all
            .iter()
            .copied()
            .filter(|&e| meshes.contains(e))
            .filter(|&e| {
                parts.get(e).is_ok_and(|p| p.hair)
                    || hair_node.is_some_and(|hn| {
                        parents
                            .iter_ancestors(e)
                            .take_while(|&a| a != root)
                            .any(|a| names.get(a).is_ok_and(|n| n.as_str() == hn))
                    })
            })
            .collect();
        if want_file.is_some() && !hair_meshes.iter().any(|&e| parts.contains(e)) {
            waiting = true;
        }
        let hair_tex = hair
            .and_then(|c| c.texture.as_ref())
            .map(|f| assets.load::<Image>(format!("custom://{f}")));
        if let Some(t) = &hair_tex {
            if !srgb_view(&mut images, t) {
                waiting = true;
            }
        }
        for &e in &hair_meshes {
            if !unculled.contains(e) {
                // Culled by its bind-pose bounds against the root's transform, the small hair mesh
                // dropped out most frames (the body's bounds are big enough to hide this).
                commands.entity(e).insert(NoFrustumCulling);
            }
            if parts.contains(e) {
                if let Ok(mut v) = vis.get_mut(e) {
                    v.set_if_neq(if look.helm {
                        Visibility::Hidden
                    } else {
                        Visibility::Inherited
                    });
                }
            }
            let Some(h) = own_material(e, &mut mats, &mut materials, &mut private) else {
                continue;
            };
            if let Some(mut m) = materials.get_mut(&h) {
                m.base_color = rgb(hair_tint);
                if let (Some(t), false) = (&hair_tex, waiting) {
                    m.base_color_texture = Some(t.clone());
                }
            }
        }

        // Feature: a rigid file under its bone.
        let want_feature = feature.and_then(|c| c.file.clone().zip(c.bone.clone()));
        if state.feature_part.as_ref().map(|p| &p.0) != want_feature.as_ref().map(|w| &w.0) {
            if let Some((_, e)) = state.feature_part.take() {
                commands.entity(e).try_despawn();
            }
            if let Some((f, bone)) = &want_feature {
                match all
                    .iter()
                    .copied()
                    .find(|&e| names.get(e).is_ok_and(|n| n.as_str() == bone))
                {
                    Some(joint) => {
                        let e = commands
                            .spawn((
                                LookPart {
                                    owner: root,
                                    hair: false,
                                },
                                WorldAssetRoot(assets.load(
                                    GltfAssetLabel::Scene(0).from_asset(format!("custom://{f}")),
                                )),
                                Transform::IDENTITY,
                                ChildOf(joint),
                            ))
                            .observe(crate::custom_gltf::make_unlit)
                            .id();
                        state.feature_part = Some((f.clone(), e));
                    }
                    None => warn!("hero_look: feature {f}: no joint {bone}"),
                }
            }
        }

        // Facial hair takes the hair colour (WoW tints it like the hair): its greyscale texture times the tint.
        if let (Some(c), Some(fe)) = (feature, state.feature_part.as_ref().map(|p| p.1)) {
            if c.tint_hair {
                let ms: Vec<Entity> = children
                    .iter_descendants(fe)
                    .filter(|&e| meshes.contains(e))
                    .collect();
                waiting |= ms.is_empty();
                for e in ms {
                    if let Some(mut m) = own_material(e, &mut mats, &mut materials, &mut private)
                        .and_then(|h| materials.get_mut(&h))
                    {
                        m.base_color = rgb(hair_tint);
                    }
                }
            }
        }

        // Eyelids: the blink's skin-coloured patches under the Head joint, once per root, in the skin tint.
        if state.lids.is_none() {
            if let Some(f) = &body.eyelids {
                match all
                    .iter()
                    .copied()
                    .find(|&e| names.get(e).is_ok_and(|n| n.as_str() == HEAD_BONE))
                {
                    Some(joint) => {
                        // Hidden until `blink_eyelids` has found the lids and set them open.
                        let e = commands
                            .spawn((
                                LookPart {
                                    owner: root,
                                    hair: false,
                                },
                                WorldAssetRoot(assets.load(
                                    GltfAssetLabel::Scene(0).from_asset(format!("custom://{f}")),
                                )),
                                Transform::IDENTITY,
                                Visibility::Hidden,
                                ChildOf(joint),
                            ))
                            .observe(crate::custom_gltf::make_unlit)
                            .id();
                        state.lids = Some(e);
                    }
                    None => warn!("hero_look: eyelids {f}: no joint {HEAD_BONE}"),
                }
            }
        }
        if let Some(le) = state.lids {
            let ms: Vec<Entity> = children
                .iter_descendants(le)
                .filter(|&e| meshes.contains(e))
                .collect();
            waiting |= ms.is_empty();
            for e in ms {
                let Some(mut m) = own_material(e, &mut mats, &mut materials, &mut private)
                    .and_then(|h| materials.get_mut(&h))
                else {
                    continue;
                };
                let base = state.lid_base.get_or_insert(m.base_color).to_linear();
                m.base_color = Color::linear_rgba(
                    base.red * tint[0],
                    base.green * tint[1],
                    base.blue * tint[2],
                    base.alpha,
                );
            }
        }

        state.held = skin_tex
            .iter()
            .chain(hair_tex.iter())
            .chain(layers.iter())
            .chain(face_layers.iter().flatten())
            .cloned()
            .collect();
        if !waiting {
            info!(
                "hero_look: {root:?} race {} gender {} {:?} helm {} -> skin {:?} face {:?} hair {:?} colour {:?} feature {:?}",
                look.race,
                look.gender,
                look.bytes,
                look.helm,
                skin.map(|c| &c.name),
                face.map(|c| &c.name),
                hair.map(|c| &c.name),
                color.map(|c| &c.name),
                feature.map(|c| &c.name)
            );
            state.applied = Some(look.clone());
        }
    }
}

/// sRGB byte to linear.
fn lin(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn srgb(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// A face option on the body's face skin, WoW's CharSections order (tools/face_variants.py `composite`, its preview):
/// Brow and stubble strands' lift, see [`compose_face`].
const BROW_GAIN: f32 = 1.5;

/// `base` x skin tint, then `shade` mod2x (A blends), `paint` over (A), `brows` grey strands (R) in the hair colour (A),
/// then the hair style's `scalp` the same way (the hair-coloured scalp under its geoset).
/// The tints multiply gamma-space texels, as the body and hair meshes are tinted (`make_unlit`); the blends run in
/// linear light. RGBA8 sRGB in, RGBA8 gamma-space bytes out; every layer the base's size (a missing one is `None`).
pub fn compose_face(
    base: &[u8],
    shade: Option<&[u8]>,
    paint: Option<&[u8]>,
    brows: Option<&[u8]>,
    scalp: Option<&[u8]>,
    skin: [f32; 3],
    hair: [f32; 3],
) -> Vec<u8> {
    let lut: Vec<f32> = (0..256).map(|i| lin(i as f32 / 255.0)).collect();
    let half = lin(0.5);
    let mut out = vec![255u8; base.len()];
    for i in (0..base.len()).step_by(4) {
        let mut c = [0.0f32; 3];
        for k in 0..3 {
            c[k] = lin(base[i + k] as f32 / 255.0 * skin[k]);
        }
        if let Some(s) = shade {
            let a = s[i + 3] as f32 / 255.0;
            for k in 0..3 {
                c[k] *= 1.0 - a + a * lut[s[i + k] as usize] / half;
            }
        }
        if let Some(p) = paint {
            let a = p[i + 3] as f32 / 255.0;
            for k in 0..3 {
                c[k] += (lut[p[i + k] as usize] - c[k]) * a;
            }
        }
        // The painted strands are dim (mean luma ~0.5 against the hair meshes' 0.8: tools/hair_grey.py), and a tint is a
        // multiply, so a low-blue blonde on them reads olive: lift them to the meshes' level, as hair of the same colour.
        for (layer, gain) in [(brows, BROW_GAIN), (scalp, 1.0)] {
            let Some(h) = layer else { continue };
            let (a, l) = (
                h[i + 3] as f32 / 255.0,
                (h[i] as f32 / 255.0 * gain).min(1.0),
            );
            for k in 0..3 {
                c[k] += (lin(hair[k] * l) - c[k]) * a;
            }
        }
        for k in 0..3 {
            out[i + k] = (srgb(c[k]) * 255.0 + 0.5) as u8;
        }
    }
    out
}

/// The face layers' pixels once all are loaded (`None` while one is not): returns a maker of the composed image for a
/// skin and hair tint. A layer that is not RGBA8 of the base's size is skipped with a warning.
#[allow(clippy::type_complexity)]
fn compose_face_image(
    images: &Assets<Image>,
    layers: &[Option<Handle<Image>>],
) -> Option<impl FnOnce([f32; 3], [f32; 3]) -> Image> {
    if layers.iter().flatten().any(|h| images.get(h).is_none()) {
        return None;
    }
    let base = images.get(layers[0].as_ref()?)?.clone();
    let n = base.width() as usize * base.height() as usize * 4;
    let px = |i: usize| -> Option<Vec<u8>> {
        let img = images.get(layers.get(i)?.as_ref()?)?;
        let d = img.data.as_ref().filter(|d| d.len() == n).cloned();
        if d.is_none() {
            warn!(
                "hero_look: face layer {i} is not RGBA8 {}x{}, skipped",
                base.width(),
                base.height()
            );
        }
        d
    };
    let (b, s, p, h, sc) = (px(0)?, px(1), px(2), px(3), px(4));
    Some(move |skin: [f32; 3], hair: [f32; 3]| {
        let mut out = base;
        out.data = Some(compose_face(
            &b,
            s.as_deref(),
            p.as_deref(),
            h.as_deref(),
            sc.as_deref(),
            skin,
            hair,
        ));
        // The world is gamma-space (see `make_unlit`).
        out.texture_descriptor.format = TextureFormat::Rgba8Unorm;
        out
    })
}

fn despawn_parts(
    commands: &mut Commands,
    root: Entity,
    hair: bool,
    scene: Entity,
    all: &[Entity],
    parts: &Query<&LookPart>,
) {
    commands.entity(scene).try_despawn();
    for &e in all {
        if parts
            .get(e)
            .is_ok_and(|p| p.owner == root && p.hair == hair)
        {
            commands.entity(e).try_despawn();
        }
    }
}

/// A hair file's scene is only a carrier: copy its meshes onto siblings of the owner's body mesh
/// wearing the body's `SkinnedMesh` (same skeleton, joints by the shared rig), then drop it.
fn adopt_hair(
    ready: On<WorldInstanceReady>,
    mut commands: Commands,
    pending: Query<&PendingHair>,
    children: Query<&Children>,
    carried: Query<(&Mesh3d, &MeshMaterial3d<StandardMaterial>)>,
    bodies: Query<(&SkinnedMesh, &Transform, Option<&ChildOf>), With<Mesh3d>>,
) {
    let root = ready.entity;
    commands.entity(root).despawn();
    let Ok(&PendingHair { owner, body }) = pending.get(root) else {
        return;
    };
    let Ok((skin, tf, parent)) = bodies.get(body) else {
        warn!("hero_look: hair file: body mesh {body:?} of {owner:?} is gone");
        return;
    };
    for e in children.iter_descendants(root) {
        let Ok((mesh, mat)) = carried.get(e) else {
            continue;
        };
        let mut c = commands.spawn((
            LookPart { owner, hair: true },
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

/// On a root whose unit is dead: its eyes stay open (no blink).
#[derive(Component)]
pub struct BlinkOff;

/// The stock 3.3.5 blink, read from `HumanMale.M2` / `HumanFemale.M2`: the model carries a few-vertex eyelid mesh on a bone
/// that a looping global sequence shows (scale 0 -> 1 in a male, a flip in a female) for about 130 ms at fixed times in
/// the loop, no randomness (bone 24's scale track on global sequence 0 in the male, bone 28's rotation on sequence 4 in
/// the female; our lid patch scales for both). Keys are (ms, closure 0..1), linear between, the loop length is the last key.
const BLINK_MALE: &[(f32, f32)] = &[
    (0.0, 0.0),
    (33.0, 1.0),
    (100.0, 1.0),
    (133.0, 0.0),
    (1333.0, 0.0),
    (1367.0, 1.0),
    (1433.0, 1.0),
    (1467.0, 0.0),
    (4767.0, 0.0),
    (4800.0, 1.0),
    (4867.0, 1.0),
    (4900.0, 0.0),
    (6633.0, 0.0),
];
const BLINK_FEMALE: &[(f32, f32)] = &[
    (0.0, 0.0),
    (67.0, 1.0),
    (133.0, 1.0),
    (200.0, 0.0),
    (3933.0, 0.0),
    (4000.0, 1.0),
    (4133.0, 0.0),
    (5867.0, 0.0),
];

/// Where a unit is in its blink loop; units start at random points of it (a model's global sequence runs from its own
/// spawn time). `step` returns the lid closure 0 (open) .. 1 (shut).
#[derive(Clone, Debug)]
pub struct BlinkTimer {
    keys: &'static [(f32, f32)],
    /// Milliseconds into the loop.
    t: f32,
}

impl BlinkTimer {
    pub fn new(seed: u32, female: bool) -> Self {
        let keys = if female { BLINK_FEMALE } else { BLINK_MALE };
        let mut x = seed.wrapping_mul(2_654_435_761) | 1;
        for _ in 0..8 {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
        }
        let cycle = keys[keys.len() - 1].0;
        Self {
            keys,
            t: (x >> 8) as f32 / (1u32 << 24) as f32 * cycle,
        }
    }

    pub fn step(&mut self, dt: f32) -> f32 {
        let cycle = self.keys[self.keys.len() - 1].0;
        self.t = (self.t + dt.clamp(0.0, 0.25) * 1000.0) % cycle;
        let i = self
            .keys
            .partition_point(|k| k.0 <= self.t)
            .clamp(1, self.keys.len() - 1);
        let ((t0, k0), (t1, k1)) = (self.keys[i - 1], self.keys[i]);
        k0 + (k1 - k0) * ((self.t - t0) / (t1 - t0)).clamp(0.0, 1.0)
    }
}

/// On a root with eyelids: its timer and the two lid nodes (`LidL`, `LidR`, scaled: 0 open, 1 shut).
#[derive(Component)]
struct Blink {
    timer: BlinkTimer,
    lids: Vec<Entity>,
}

/// Blink every hero that has eyelids. `WRATHPLUS_BLINK_POSE=<0..1>` holds the lids at that closure (headless shots).
#[allow(clippy::type_complexity)]
fn blink_eyelids(
    mut commands: Commands,
    time: Res<Time>,
    mut roots: Query<(
        Entity,
        &LookState,
        &HeroLook,
        Option<&mut Blink>,
        Has<BlinkOff>,
    )>,
    children: Query<&Children>,
    names: Query<&Name>,
    meshes: Query<(), With<Mesh3d>>,
    mut tfs: Query<&mut Transform>,
    mut vis: Query<&mut Visibility>,
    mut pose: Local<Option<Option<f32>>>,
) {
    let pose = *pose.get_or_insert_with(|| {
        std::env::var("WRATHPLUS_BLINK_POSE")
            .ok()
            .and_then(|v| v.parse::<f32>().ok())
    });
    for (root, state, look, blink, dead) in &mut roots {
        let Some(scene) = state.lids else { continue };
        let Some(mut blink) = blink else {
            let lids: Vec<Entity> = children
                .iter_descendants(scene)
                .filter(|&e| {
                    names
                        .get(e)
                        .is_ok_and(|n| matches!(n.as_str(), "LidL" | "LidR"))
                })
                .collect();
            if lids.len() == 2 {
                for &l in &lids {
                    if let Ok(mut v) = vis.get_mut(l) {
                        *v = Visibility::Hidden;
                    }
                }
                if let Ok(mut v) = vis.get_mut(scene) {
                    *v = Visibility::Inherited;
                }
                // A patch a hair off the face would shadow itself (acne: a dark lid in sunlight).
                for e in children
                    .iter_descendants(scene)
                    .filter(|&e| meshes.contains(e))
                {
                    commands.entity(e).insert(bevy::light::NotShadowCaster);
                }
                let bits = root.to_bits();
                commands.entity(root).insert(Blink {
                    timer: BlinkTimer::new((bits ^ (bits >> 32)) as u32, look.gender == 1),
                    lids,
                });
            }
            continue;
        };
        let k = match pose {
            Some(p) => p,
            None if dead => 0.0,
            None => blink.timer.step(time.delta_secs()),
        };
        let shut = k > 0.001;
        for &l in &blink.lids {
            if let Ok(mut tf) = tfs.get_mut(l) {
                // HumanMale.M2's lid bone scales uniformly about its pivot (here the top of the eye).
                let s = Vec3::splat(k.max(0.001));
                if tf.scale != s {
                    tf.scale = s;
                }
            }
            if let Ok(mut v) = vis.get_mut(l) {
                v.set_if_neq(if shut {
                    Visibility::Inherited
                } else {
                    Visibility::Hidden
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{ "races": [
      { "id": 1, "name": "Human", "classes": [1, 2], "genders": {
        "male": { "base": "hero.glb", "limits": { "hair_color": 3 },
          "skins": [ { "name": "Fair", "tint": [1, 0.9, 0.8] }, { "name": "Ghost", "layer": "gone.png" }, { "name": "Dark", "tint": [0.4, 0.3, 0.2] } ],
          "faces": [ { "name": "A" }, { "name": "Pale", "texture": "nope.png" } ],
          "hair_styles": [ { "name": "Swept", "node": "Hair", "texture": "grey.png" }, { "name": "Long", "file": "long.glb" } ],
          "hair_colors": [ { "name": "Black" }, { "name": "Brown" }, { "name": "Red" }, { "name": "Blonde" } ],
          "features": [ { "name": "None" }, { "name": "Ring", "file": "ring.glb", "bone": "mixamorig:Head" } ] },
        "female": { "reason": "Not made yet." } } },
      { "id": 3, "name": "Dwarf", "classes": [1] },
      { "id": 4, "name": "Night Elf", "genders": { "male": { "base": "elf.glb" } } }
    ] }"#;

    fn sample() -> (Catalog, Vec<String>) {
        let mut c = Catalog::parse(SAMPLE).unwrap();
        let have = ["hero.glb", "grey.png", "ring.glb"];
        let log = c.check(|f| have.contains(&f));
        (c, log)
    }

    #[test]
    fn missing_files_and_server_limits_are_skipped_with_a_log_line() {
        let (c, log) = sample();
        let b = c.body(1, 0).unwrap();
        assert!(b.skins[0].ok() && !b.skins[1].ok() && b.skins[2].ok());
        assert!(!b.hair_styles[1].ok(), "long.glb is missing");
        assert!(
            b.hair_colors[2].ok() && !b.hair_colors[3].ok(),
            "limit 3 drops index 3"
        );
        assert!(b.features[1].ok());
        assert!(
            b.faces[1].ok() && b.faces[1].texture.is_none(),
            "a missing texture is dropped, the entry stays"
        );
        assert!(b.hair_styles[0].texture.is_some());
        assert_eq!(log.len(), 5, "{log:#?}"); // gone.png, nope.png, long.glb, hair colour 3, elf.glb
        assert!(log
            .iter()
            .any(|l| l.contains("Night Elf male: base elf.glb is missing")));
    }

    #[test]
    fn genders_without_a_base_are_disabled_with_their_reason() {
        let (c, _) = sample();
        assert!(c.body(1, 1).is_none());
        assert_eq!(
            c.race(1).unwrap().body(1).unwrap().reason.as_deref(),
            Some("Not made yet.")
        );
        assert!(c.race(1).unwrap().playable());
        assert!(!c.race(3).unwrap().playable(), "no genders");
        assert!(!c.race(4).unwrap().playable(), "base file missing");
        assert_eq!(
            c.race(4).unwrap().body(0).unwrap().reason.as_deref(),
            Some("Its model (elf.glb) is missing.")
        );
    }

    #[test]
    fn bytes_pick_fall_back_and_step_over_unavailable_entries() {
        let (c, _) = sample();
        let b = c.body(1, 0).unwrap();
        assert_eq!(b.pick(Kind::Skin, 2).unwrap().name, "Dark");
        assert_eq!(
            b.pick(Kind::Skin, 1).unwrap().name,
            "Fair",
            "unavailable falls back to 0"
        );
        assert_eq!(
            b.pick(Kind::Skin, 200).unwrap().name,
            "Fair",
            "unknown falls back to 0"
        );
        assert_eq!(b.step(Kind::Skin, 0, 1), 2);
        assert_eq!(b.step(Kind::Skin, 2, 1), 0, "wraps");
        assert_eq!(b.step(Kind::Skin, 0, -1), 2);
        assert_eq!(b.step(Kind::Face, 0, 1), 1);
        assert_eq!(b.step(Kind::Features, 1, 1), 0);
        assert_eq!(b.usable(Kind::HairColor), 3);
        let s = b.sanitize(Bytes {
            skin: 1,
            face: 0,
            hair_style: 1,
            hair_color: 3,
            features: 1,
        });
        assert_eq!(
            s,
            Bytes {
                skin: 0,
                face: 0,
                hair_style: 0,
                hair_color: 0,
                features: 1
            }
        );
        for seed in 0..50u32 {
            let mut x = seed;
            let r = b.random(|| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                x >> 8
            });
            assert_eq!(b.sanitize(r), r, "random only picks usable entries");
        }
    }

    #[test]
    fn bytes_map_to_and_from_player_bytes() {
        // PLAYER_BYTES = skin | face << 8 | hairStyle << 16 | hairColor << 24; PLAYER_BYTES_2 byte 0.
        let b = Bytes::from_player_bytes(0x0503_0204, 0x0201_0006);
        assert_eq!(
            b,
            Bytes {
                skin: 4,
                face: 2,
                hair_style: 3,
                hair_color: 5,
                features: 6
            }
        );
        let mut c = Bytes::default();
        for k in Kind::ALL {
            c.set(k, b.get(k));
        }
        assert_eq!(c, b);
    }

    #[test]
    fn the_lab_catalog_parses() {
        // The committed catalog, when this checkout sits beside the lab repo.
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../mmo-bevy-lab/assets/hero/appearance.json");
        let Ok(text) = std::fs::read_to_string(&path) else {
            return;
        };
        let mut c = Catalog::parse(&text).unwrap();
        c.check(|_| true);
        let b = c.body(1, 0).expect("human male");
        assert_eq!(b.hair_colors.len(), 8);
        for b in [b, c.body(1, 1).expect("human female")] {
            for k in Kind::ALL {
                assert!(b.usable(k) >= 1, "{k:?}");
            }
        }
    }

    #[test]
    fn face_layers_compose_in_charsections_order() {
        let px = |r: u8, g: u8, b: u8, a: u8| vec![r, g, b, a];
        let base = px(200, 150, 100, 255);
        // No layers: the base times the skin tint in gamma space (as the body is tinted).
        assert_eq!(
            compose_face(&base, None, None, None, None, [0.5, 1.0, 1.0], [1.0; 3])[..3],
            [100, 150, 100]
        );
        // Shade 0.5 grey is neutral; a dark shade darkens; alpha 0 leaves the skin alone.
        let neutral = compose_face(
            &base,
            Some(&px(128, 128, 128, 255)),
            None,
            None,
            None,
            [1.0; 3],
            [1.0; 3],
        );
        assert!(
            neutral[..3]
                .iter()
                .zip(&base)
                .all(|(a, b)| a.abs_diff(*b) <= 1),
            "{neutral:?}"
        );
        assert!(
            compose_face(
                &base,
                Some(&px(64, 64, 64, 255)),
                None,
                None,
                None,
                [1.0; 3],
                [1.0; 3]
            )[0] < 150
        );
        assert_eq!(
            compose_face(
                &base,
                Some(&px(0, 0, 0, 0)),
                None,
                None,
                None,
                [1.0; 3],
                [1.0; 3]
            ),
            base
        );
        // Paint replaces (the eyes are not skin-tinted); brows take the hair colour times their grey, like hair meshes.
        assert_eq!(
            compose_face(
                &base,
                None,
                Some(&px(10, 20, 250, 255)),
                None,
                None,
                [0.3; 3],
                [1.0; 3]
            )[..3],
            [10, 20, 250]
        );
        assert_eq!(
            compose_face(
                &base,
                None,
                None,
                Some(&px(255, 255, 255, 255)),
                None,
                [1.0; 3],
                [0.2, 0.4, 0.6]
            )[..3],
            [51, 102, 153]
        );
        // The strands' lift: a mid grey brow reads 1.5x brighter (blonde stays golden, not olive), capped at white.
        assert_eq!(
            compose_face(
                &base,
                None,
                None,
                Some(&px(128, 128, 128, 255)),
                None,
                [1.0; 3],
                [0.2, 0.4, 0.6]
            )[..3],
            [38, 77, 115]
        );
        // The scalp goes over the brows and everything else, in the hair colour, unlifted; alpha 0 leaves them.
        let both = compose_face(
            &base,
            None,
            None,
            Some(&px(255, 255, 255, 255)),
            Some(&px(128, 128, 128, 255)),
            [1.0; 3],
            [0.2, 0.4, 0.6],
        );
        assert_eq!(both[..3], [26, 51, 77]);
        assert_eq!(
            compose_face(
                &base,
                None,
                None,
                None,
                Some(&px(255, 255, 255, 0)),
                [1.0; 3],
                [0.2, 0.4, 0.6]
            ),
            base
        );
    }

    #[test]
    fn blinks_follow_the_stock_m2_loops() {
        // (loop ms, blinks per loop, shut for about this long) as read from HumanMale.M2 / HumanFemale.M2.
        for (female, cycle, blinks) in [(false, 6633.0f32, 3), (true, 5867.0, 2)] {
            let mut t = BlinkTimer::new(11, female);
            let (mut open, mut n, mut peak, mut shut_ms) = (true, 0, 0.0f32, 0.0f32);
            let mut longest = 0.0f32;
            for _ in 0..(cycle * 3.0) as usize {
                let k = t.step(0.001);
                assert!((0.0..=1.0).contains(&k), "closure {k}");
                peak = peak.max(k);
                if k > 0.5 {
                    shut_ms += 1.0;
                    longest = longest.max(shut_ms);
                    if open {
                        n += 1;
                        open = false;
                    }
                } else {
                    open = true;
                    shut_ms = 0.0;
                }
            }
            assert!(peak > 0.99, "a blink shuts the eyes fully");
            assert!(
                (blinks * 3 - 1..=blinks * 3 + 1).contains(&n),
                "{n} blinks in 3 loops (female {female})"
            );
            assert!(
                (60.0..=150.0).contains(&longest),
                "a blink is shut ~0.1 s, got {longest} ms"
            );
        }
    }

    #[test]
    fn blink_timers_start_at_different_points_and_repeat_per_seed() {
        let at = |seed| BlinkTimer::new(seed, false).t as i32;
        assert_eq!(at(5), at(5));
        let starts: HashSet<i32> = (1..20).map(at).collect();
        assert!(
            starts.len() > 15,
            "units spawned together blink together: {starts:?}"
        );
        // The loop is seamless.
        let mut t = BlinkTimer::new(3, true);
        t.t = 5866.0;
        assert!(t.step(0.002) < 0.05 && t.t < 5.0);
    }
}
