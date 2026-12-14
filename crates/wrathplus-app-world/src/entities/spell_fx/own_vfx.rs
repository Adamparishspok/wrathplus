//! Our own spell effects, in place of M2 effect models. A `SpellVisualEffectName` row whose model
//! path ends `.vfx` names a JSON particle preset in the packs (the lab's `assets/vfx`, docs/vfx.md)
//! instead of an `.mdx`; every kit consumer that goes through [`super::resolve_spell_fx`] (precast,
//! cast, impact, state and channel kits, melee spurts, loot art, level-up) then plays it at the
//! same attach point and on the same lifecycle. Each emitter becomes a [`ParticleEmitterDef`] with
//! constant tracks, so the M2 particle lane simulates and draws it. Each mesh ([`MeshSpec`]) is a
//! shape built here, drawn unlit with a scrolling texture by [`tick_own_meshes`]. A path without
//! `.vfx` never reaches this module, so stock rows behave as before.

use std::collections::HashMap;
use std::sync::Arc;

use bevy::prelude::*;
use serde::Deserialize;
use wrathplus_assets::ModelEmitter;
use wrathplus_formats::{
    CellRamp, EmitParams, EmitTiming, OverLife, ParamsNow, ParticleBlend, ParticleEmitterDef,
    ParticleShape,
};
use wrathplus_world::particles;

/// Whether an effect-name path is one of ours (`…\name.vfx`, any case).
pub fn is_vfx_path(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() > 4 && b[b.len() - 4..].eq_ignore_ascii_case(b".vfx")
}

/// One effect file: a one-shot's span and its emitters.
#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct VfxDef {
    /// Seconds a self-terminating instance emits before its emitters drain (its particles then
    /// live out their lifespan). A persistent instance (precast hold, aura state) ignores it.
    #[serde(default = "one")]
    pub life: f32,
    /// A `SoundEntries.dbc` id rung at the host unit when the effect starts, for the effects whose
    /// stock M2 carried its own sound event (the level-up pillar's `$SND`).
    #[serde(default)]
    pub sound: Option<u32>,
    #[serde(default)]
    pub emitters: Vec<EmitterSpec>,
    /// Textured effect meshes ([`MeshSpec`]): rune discs, light columns, shield bubbles.
    #[serde(default)]
    pub meshes: Vec<MeshSpec>,
}

fn one() -> f32 {
    1.0
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Blend {
    #[default]
    Add,
    Alpha,
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Shape {
    #[default]
    Sphere,
    Plane,
}

/// One emitter, in the attach point's frame (WoW axes: +Z up, yards, seconds).
#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields, default)]
pub struct EmitterSpec {
    /// Texture name, `<texture>.blp` beside the `.vfx` file.
    pub texture: String,
    pub blend: Blend,
    pub shape: Shape,
    /// Particles per second, or with `burst` the one-shot count born at once.
    pub rate: f32,
    pub burst: bool,
    pub lifespan: f32,
    pub speed: f32,
    /// Fractional random speed spread.
    pub speed_var: f32,
    /// Cone half-angle (plane) or latitude range (sphere), radians.
    pub spread: f32,
    /// Azimuth range, radians (π: all around).
    pub azimuth: f32,
    /// Downward acceleration, yd/s²; negative rises.
    pub gravity: f32,
    pub drag: f32,
    /// Plane: `[length, width]`; sphere: `[min radius, max radius]`.
    pub area: [f32; 2],
    /// Normalized age where the colour and size ramps take their middle key.
    pub mid: f32,
    /// RGBA at birth, `mid` and death (0..1; A is opacity).
    pub colors: [[f32; 4]; 3],
    /// Half-size in yards at birth, `mid` and death.
    pub sizes: [f32; 3],
    /// Quad spin, rad/s.
    pub spin: f32,
    /// Emitter origin from the attach point.
    pub offset: [f32; 3],
    /// Quads lie flat in the ground plane (rings, ground glows).
    pub flat: bool,
    /// Sphere births fly straight up instead of outward.
    pub up: bool,
    /// Particles ride the host (a hand glow); else they stay where born (a trail).
    pub follow: bool,
    /// Above 0, draw a velocity streak this many seconds long instead of a quad (wind lines).
    pub streak: f32,
    /// Flipbook atlas `[rows, cols]` (powers of two): the cells play in order over the particle's life,
    /// birth to `mid` in segment A, `mid` to death in B (flames, impact bursts).
    pub tiles: [u16; 2],
}

impl Default for EmitterSpec {
    fn default() -> Self {
        Self {
            texture: String::new(),
            blend: Blend::Add,
            shape: Shape::Sphere,
            rate: 10.0,
            burst: false,
            lifespan: 1.0,
            speed: 1.0,
            speed_var: 0.0,
            spread: std::f32::consts::PI,
            azimuth: std::f32::consts::PI,
            gravity: 0.0,
            drag: 0.0,
            area: [0.0, 0.0],
            mid: 0.5,
            colors: [[1.0; 4]; 3],
            sizes: [0.2; 3],
            spin: 0.0,
            offset: [0.0; 3],
            flat: false,
            up: false,
            follow: false,
            streak: 0.0,
            tiles: [1, 1],
        }
    }
}

impl EmitterSpec {
    /// The flipbook's two segment ramps: cells `0..k` up to `mid`, `k..n` after it.
    fn cells(&self) -> [CellRamp; 2] {
        let n = (self.tiles[0].max(1) * self.tiles[1].max(1)).max(1);
        let k = ((f32::from(n) * self.mid).round() as u16).clamp(1, n);
        [CellRamp::new(0, k - 1), CellRamp::new(k.min(n - 1), n - 1)]
    }

    /// The M2 emitter this spec stands for, every track constant.
    pub fn emitter_def(&self) -> ParticleEmitterDef {
        // M2 file flags: 0x10 model space, 0x100 sphere up, 0x1000 flat quad, 0x8000 burst.
        let flags = u32::from(self.follow) * 0x10
            | u32::from(self.up) * 0x100
            | u32::from(self.flat) * 0x1000
            | u32::from(self.burst) * 0x8000;
        ParticleEmitterDef {
            flags,
            position: self.offset,
            bone: 0,
            shape: match self.shape {
                Shape::Sphere => ParticleShape::Sphere,
                Shape::Plane => ParticleShape::Plane,
            },
            blend: match self.blend {
                Blend::Add => ParticleBlend::Add,
                Blend::Alpha => ParticleBlend::Alpha,
            },
            lit: false,
            geometry_model: None,
            recursion_model: None,
            texture: None,
            tile_rows: self.tiles[0],
            tile_cols: self.tiles[1],
            head_tail: u8::from(self.streak > 0.0),
            timing: EmitTiming::constant(self.rate),
            params: EmitParams::constant(ParamsNow {
                emission_speed: self.speed,
                speed_variation: self.speed_var,
                vertical_range: self.spread,
                horizontal_range: self.azimuth,
                gravity: self.gravity,
                lifespan: self.lifespan,
                area_length: self.area[0],
                area_width: self.area[1],
                z_source: 0.0,
            }),
            drag: self.drag,
            tail_time: self.streak,
            angular_velocity_min: [0.0; 3],
            angular_velocity_max: [0.0; 3],
            inherit_scale: 0.0,
            follow_speed1: 0.0,
            follow_scale1: 0.0,
            follow_speed2: 0.0,
            follow_scale2: 0.0,
            twinkle_speed: 0.0,
            twinkle_percent: 1.0,
            twinkle_min: 0.0,
            twinkle_max: 0.0,
            spline: None,
            spin: self.spin,
            over_life: OverLife {
                mid: self.mid,
                color: self.colors,
                scale: self.sizes,
                head_cells: self.cells(),
                tail_cells: self.cells(),
                repeat: [1.0; 2],
                head_track: Vec::new(),
                tail_track: Vec::new(),
            },
        }
    }
}

/// A mesh effect's geometry, built here (no model file), in the attach frame: +Z up, base at 0.
#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum MeshShape {
    /// A flat ground quad, `2·radius` square, the texture laid on it as painted (rune circles).
    #[default]
    Disc,
    /// A flat band from `inner·radius` to `radius`; U runs around, V outward (ripples).
    Ring,
    /// An open tube of `radius` and `height`; U around, V down from the top (light columns).
    Cylinder,
    /// An open tube from `inner·radius` at the base to `radius` at `height` (whirlwinds).
    Cone,
    /// A sphere of `radius` centred on the origin; U around, V pole to pole (shield bubbles).
    Sphere,
    /// A ribbon `width` tall winding `turns` times up a helix of `radius` and `height`; U along it.
    Spiral,
    /// An upright quad, `2·radius` wide and `height` tall, across the host's forward axis.
    Plane,
}

/// One textured effect mesh: the WoW way of drawing shields, beams, whirlwinds and ground runes, a
/// procedural shape with its texture scrolling over it.
#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields, default)]
pub struct MeshSpec {
    pub shape: MeshShape,
    /// Texture name, `<texture>.blp` beside the `.vfx` file, sampled with wrap so it can scroll.
    pub texture: String,
    pub blend: Blend,
    /// Seconds of one pass of the over-life keys; 0 takes the effect's `life`. A persistent
    /// instance (an aura) loops its following meshes on this period.
    pub life: f32,
    pub radius: f32,
    pub height: f32,
    /// Ring and cone: the inner (base) radius as a fraction of `radius`.
    pub inner: f32,
    /// Spiral: windings, and the ribbon's height in yards.
    pub turns: f32,
    pub width: f32,
    /// Uniform scale at birth, `mid` and death.
    pub sizes: [f32; 3],
    /// RGBA at birth, `mid` and death; it multiplies the texture (A is opacity).
    pub colors: [[f32; 4]; 3],
    pub mid: f32,
    /// Spin about the up axis, rad/s.
    pub spin: f32,
    /// UV scroll, texture widths per second, `[u, v]`.
    pub scroll: [f32; 2],
    /// UV tiling, `[u, v]`.
    pub repeat: [f32; 2],
    pub offset: [f32; 3],
    /// Rides the host; off, it stays where it was born and ends after one `life`.
    pub follow: bool,
}

impl Default for MeshSpec {
    fn default() -> Self {
        Self {
            shape: MeshShape::Disc,
            texture: String::new(),
            blend: Blend::Add,
            life: 0.0,
            radius: 1.0,
            height: 1.0,
            inner: 0.5,
            turns: 2.0,
            width: 0.3,
            sizes: [1.0; 3],
            colors: [[1.0; 4]; 3],
            mid: 0.5,
            spin: 0.0,
            scroll: [0.0; 2],
            repeat: [1.0; 2],
            offset: [0.0; 3],
            follow: true,
        }
    }
}

/// A three-key over-life ramp (birth, `mid`, death), as the particle lane's `OverLife`.
fn ramp<const N: usize>(keys: &[[f32; N]; 3], mid: f32, t: f32) -> [f32; N] {
    let (a, b, f) = if t < mid {
        (&keys[0], &keys[1], t / mid.max(1e-4))
    } else {
        (&keys[1], &keys[2], (t - mid) / (1.0 - mid).max(1e-4))
    };
    let f = f.clamp(0.0, 1.0);
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * f)
}

impl MeshSpec {
    /// The shape as a Bevy mesh: WoW-frame vertices through [`wrathplus_assets::coords::wow_to_bevy`],
    /// a `(cols + 1)·(rows + 1)` grid, both faces drawn by the material.
    pub fn mesh(&self) -> Mesh {
        use std::f32::consts::{PI, TAU};
        let (r, h) = (self.radius, self.height);
        let (cols, rows) = match self.shape {
            MeshShape::Disc | MeshShape::Plane => (1, 1),
            MeshShape::Ring | MeshShape::Cylinder | MeshShape::Cone => (32, 1),
            MeshShape::Sphere => (32, 16),
            MeshShape::Spiral => (64, 1),
        };
        let at = |u: f32, v: f32| -> [f32; 3] {
            match self.shape {
                MeshShape::Disc => [(v * 2.0 - 1.0) * r, (u * 2.0 - 1.0) * r, 0.0],
                MeshShape::Ring => {
                    let rr = r * (self.inner + (1.0 - self.inner) * v);
                    [rr * (u * TAU).cos(), rr * (u * TAU).sin(), 0.0]
                }
                MeshShape::Cylinder | MeshShape::Cone => {
                    let base = if self.shape == MeshShape::Cone {
                        self.inner
                    } else {
                        1.0
                    };
                    let rr = r * (1.0 + (base - 1.0) * v);
                    [rr * (u * TAU).cos(), rr * (u * TAU).sin(), h * (1.0 - v)]
                }
                MeshShape::Sphere => {
                    let lat = PI * (0.5 - v);
                    let rr = r * lat.cos();
                    [rr * (u * TAU).cos(), rr * (u * TAU).sin(), r * lat.sin()]
                }
                MeshShape::Spiral => {
                    let a = u * self.turns * TAU;
                    [r * a.cos(), r * a.sin(), h * u + self.width * (0.5 - v)]
                }
                MeshShape::Plane => [0.0, (u * 2.0 - 1.0) * r, h * (1.0 - v)],
            }
        };
        let mut pos = Vec::new();
        let mut uv = Vec::new();
        for j in 0..=rows {
            for i in 0..=cols {
                let (u, v) = (i as f32 / cols as f32, j as f32 / rows as f32);
                pos.push(wrathplus_assets::coords::wow_to_bevy(at(u, v)).to_array());
                uv.push([u, v]);
            }
        }
        let mut idx = Vec::new();
        for j in 0..rows {
            for i in 0..cols {
                let a = (j * (cols + 1) + i) as u32;
                let b = a + cols as u32 + 1;
                idx.extend([a, b, a + 1, a + 1, b, b + 1]);
            }
        }
        let n = pos.len();
        Mesh::new(
            bevy::mesh::PrimitiveTopology::TriangleList,
            bevy::asset::RenderAssetUsages::default(),
        )
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, pos)
        .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0, 1.0, 0.0]; n])
        .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, uv)
        .with_inserted_indices(bevy::mesh::Indices::U32(idx))
    }
}

/// A loaded mesh effect: its spec, its built shape and its texture.
pub struct OwnMesh {
    pub spec: Arc<MeshSpec>,
    /// The resolved pass length (the spec's, else the effect's `life`).
    pub life: f32,
    pub mesh: Handle<Mesh>,
    pub texture: Handle<Image>,
}

/// A live effect mesh. Its material is made on first sight by [`tick_own_meshes`], which then
/// drives scale, spin, tint and UV scroll on its own clock and despawns it after one pass (a
/// persistent following one loops until its instance root goes).
#[derive(Component)]
pub struct OwnMeshLive {
    spec: Arc<MeshSpec>,
    life: f32,
    texture: Handle<Image>,
    persistent: bool,
    born: Option<f32>,
}

/// Drive every live effect mesh ([`OwnMeshLive`]).
pub fn tick_own_meshes(
    mut commands: Commands,
    time: Res<Time>,
    mut meshes: Query<(
        Entity,
        &mut OwnMeshLive,
        &mut Transform,
        Option<&MeshMaterial3d<StandardMaterial>>,
        Has<ChildOf>,
    )>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    let now = time.elapsed_secs();
    for (e, mut live, mut tf, mat, parented) in &mut meshes {
        let born = *live.born.get_or_insert(now);
        let age = now - born;
        let s = &live.spec;
        // A non-following mesh lets go once its parent's frame has propagated (a frame on).
        if !s.follow && parented && age > 0.0 {
            commands.entity(e).remove_parent_in_place();
        }
        let looping = live.persistent && s.follow;
        let life = live.life.max(1e-3);
        let t = if looping {
            (age % life) / life
        } else {
            age / life
        };
        if t >= 1.0 {
            commands.entity(e).despawn();
            continue;
        }
        if parented || s.follow {
            *tf = Transform {
                translation: wrathplus_assets::coords::wow_to_bevy(s.offset),
                rotation: Quat::from_rotation_y(s.spin * age),
                scale: Vec3::splat(ramp(&s.sizes.map(|v| [v]), s.mid, t)[0]),
            };
        } else {
            // Detached: keep the world spot, still sized and spun.
            tf.scale = Vec3::splat(ramp(&s.sizes.map(|v| [v]), s.mid, t)[0]);
        }
        let c = ramp(&s.colors, s.mid, t);
        let uv = bevy::math::Affine2::from_translation(Vec2::from(s.scroll) * age)
            * bevy::math::Affine2::from_scale(Vec2::from(s.repeat));
        let color = Color::srgba(c[0], c[1], c[2], c[3]);
        let live_mat = mat.map(|m| m.0.id()).filter(|id| materials.contains(*id));
        match live_mat {
            Some(id) => {
                if let Some(mut m) = materials.get_mut(id) {
                    m.base_color = color;
                    m.uv_transform = uv;
                }
            }
            None => {
                let handle = materials.add(StandardMaterial {
                    base_color: color,
                    base_color_texture: Some(live.texture.clone()),
                    uv_transform: uv,
                    // Effect light: unlit, both faces, no depth write (`Add` and `Blend` both
                    // sort as transparent), as the raid marks draw.
                    unlit: true,
                    cull_mode: None,
                    double_sided: true,
                    alpha_mode: match s.blend {
                        Blend::Add => AlphaMode::Add,
                        Blend::Alpha => AlphaMode::Blend,
                    },
                    ..default()
                });
                commands.entity(e).insert(MeshMaterial3d(handle));
            }
        }
    }
}

/// A loaded effect, its emitters ready for [`particles::spawn_emitter`].
pub struct OwnEffect {
    /// A one-shot's span: the file's `life`, or its longest following mesh, whichever is longer.
    pub life: f32,
    pub sound: Option<u32>,
    pub emitters: Vec<ModelEmitter>,
    pub meshes: Vec<OwnMesh>,
}

/// Loaded effects by lowercased path; `None` caches a file that failed, so it warns once.
#[derive(Resource, Default)]
pub struct OwnVfx(HashMap<String, Option<Arc<OwnEffect>>>);

impl OwnVfx {
    pub fn get(&self, path: &str) -> Option<&Arc<OwnEffect>> {
        self.0.get(&path.to_ascii_lowercase())?.as_ref()
    }

    #[cfg(test)]
    pub fn insert(&mut self, path: &str, fx: OwnEffect) {
        self.0.insert(path.to_ascii_lowercase(), Some(Arc::new(fx)));
    }

    /// Load `path` once off the chain; `read` hands back the file's bytes.
    pub fn ensure(
        &mut self,
        path: &str,
        read: impl FnOnce(&str) -> anyhow::Result<Vec<u8>>,
        asset_server: &AssetServer,
    ) {
        let key = path.to_ascii_lowercase();
        if self.0.contains_key(&key) {
            return;
        }
        let loaded = read(path).and_then(|bytes| {
            let def: VfxDef = serde_json::from_slice(&bytes)?;
            Ok(build(path, &def, asset_server))
        });
        let entry = match loaded {
            Ok(fx) => Some(Arc::new(fx)),
            Err(e) => {
                warn!("vfx: {path} failed to load, it draws nothing: {e:#}");
                None
            }
        };
        self.0.insert(key, entry);
    }
}

/// The texture path of an emitter: `<texture>.blp` in the `.vfx` file's directory.
pub fn texture_path(vfx_path: &str, texture: &str) -> String {
    match vfx_path.rfind(['\\', '/']) {
        Some(i) => format!("{}\\{texture}.blp", &vfx_path[..i]),
        None => format!("{texture}.blp"),
    }
}

fn build(path: &str, def: &VfxDef, asset_server: &AssetServer) -> OwnEffect {
    let emitters = def
        .emitters
        .iter()
        .map(|e| ModelEmitter {
            def: e.emitter_def(),
            // Clamped: a soft sprite must not bleed its opposite edge in.
            texture: Some(asset_server.load(wrathplus_assets::texture_url(
                &texture_path(path, &e.texture),
                (false, false),
            ))),
            bone_pivot: [0.0; 3],
            billboard: None,
            recursion: None,
            geometry: None,
            owner_reach: 0.0,
            water_bound: (Vec3::ZERO, 0.0),
            idle_seq: 0,
        })
        .collect();
    let meshes: Vec<OwnMesh> = def
        .meshes
        .iter()
        .map(|m| OwnMesh {
            spec: Arc::new(m.clone()),
            life: if m.life > 0.0 { m.life } else { def.life },
            mesh: asset_server.add(m.mesh()),
            // Wrapped both ways: the texture scrolls.
            texture: asset_server.load(wrathplus_assets::texture_url(
                &texture_path(path, &m.texture),
                (true, true),
            )),
        })
        .collect();
    let life = meshes
        .iter()
        .filter(|m| m.spec.follow)
        .fold(def.life, |a, m| a.max(m.life));
    OwnEffect {
        life,
        sound: def.sound,
        emitters,
        meshes,
    }
}

/// Hang `fx`'s emitters and meshes on an instance root. Its particles drain when the root goes, as
/// the M2 lane's teardown drains them; its following meshes go with it. Its emitters emit their
/// authored counts ([`particles::ExactEmission`]).
pub fn spawn_own(commands: &mut Commands, root: Entity, fx: &OwnEffect, persistent: bool) {
    for m in &fx.meshes {
        let e = commands
            .spawn((
                Mesh3d(m.mesh.clone()),
                Transform::from_translation(wrathplus_assets::coords::wow_to_bevy(m.spec.offset))
                    .with_scale(Vec3::splat(m.spec.sizes[0])),
                Visibility::default(),
                bevy::light::NotShadowCaster,
                // A spun or scaled shape outgrows a bind-time bound; effects are few.
                bevy::camera::visibility::NoFrustumCulling,
                OwnMeshLive {
                    spec: m.spec.clone(),
                    life: m.life,
                    texture: m.texture.clone(),
                    persistent,
                    born: None,
                },
            ))
            .id();
        commands.entity(root).add_child(e);
    }
    for em in &fx.emitters {
        let spawned = particles::spawn_emitter(
            commands,
            em,
            Transform::IDENTITY,
            particles::EmitterFrames {
                owner: Some((root, [0.0; 3])),
                anchor: Some(root),
                on_owner_loss: particles::OwnerLoss::Drain,
                // shortcut: no model alpha, so a stealthed or fading host does not fade our
                // particles; chain the root to the unit's fade when that shows up in play.
                alpha: None,
                light_node: None,
            },
            particles::EmitClock::Pinned,
        );
        // Our rates are authored particle counts: Spell Detail must not round them to nothing.
        if let Some(e) = spawned {
            commands.entity(e).insert(particles::ExactEmission);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flipbook_cells_split_at_mid() {
        let e = EmitterSpec { tiles: [4, 4], mid: 0.5, ..Default::default() };
        let d = e.emitter_def();
        assert_eq!((d.tile_rows, d.tile_cols), (4, 4));
        let ol = &d.over_life;
        assert_eq!((ol.sample(0.0).head_cell, ol.sample(0.49).head_cell), (0, 7));
        assert_eq!((ol.sample(0.51).head_cell, ol.sample(1.0).head_cell), (8, 15));
        let one = EmitterSpec::default().emitter_def();
        assert_eq!((one.over_life.sample(0.3).head_cell, one.over_life.sample(0.9).head_cell), (0, 0));
    }

    #[test]
    fn vfx_paths_are_told_apart_from_models() {
        assert!(is_vfx_path("Spells\\Lab\\ward_strike_impact.vfx"));
        assert!(is_vfx_path("SPELLS\\LAB\\X.VFX"));
        assert!(!is_vfx_path("Spells\\Renew_Chest.mdx"));
        assert!(!is_vfx_path(".vfx"));
        assert_eq!(
            texture_path("Spells\\Lab\\a.vfx", "soft_glow"),
            "Spells\\Lab\\soft_glow.blp"
        );
    }

    #[test]
    fn a_spec_becomes_an_m2_emitter_with_constant_tracks() {
        let def: VfxDef = serde_json::from_str(
            r#"{"life": 0.5, "sound": 888, "emitters": [{"texture": "ring", "burst": true,
                "rate": 1, "lifespan": 0.7, "flat": true, "follow": true, "speed": 0,
                "sizes": [0.2, 1.0, 1.4], "colors": [[1,0.7,0.2,0],[1,0.7,0.2,1],[1,0.6,0.1,0]]}]}"#,
        )
        .unwrap();
        assert_eq!((def.life, def.sound), (0.5, Some(888)));
        let e = def.emitters[0].emitter_def();
        assert!(e.burst() && e.xy_quad() && e.model_space() && !e.sphere_up());
        assert_eq!(e.blend, ParticleBlend::Add);
        assert_eq!(e.timing.peak_rate(), 1.0);
        assert_eq!(e.params.peak_lifespan(), 0.7);
        assert_eq!(e.params.sample(None, 3.0, 0.0).lifespan, 0.7);
        let s = e.over_life.sample(1.0);
        assert!((s.size - 1.4).abs() < 0.02 && s.color[3] < 0.02);
    }

    #[test]
    fn meshes_parse_and_build_their_shapes() {
        let def: VfxDef = serde_json::from_str(
            r#"{"life": 1, "meshes": [
                {"shape": "disc", "texture": "rune_circle", "radius": 1.5, "spin": 0.8},
                {"shape": "cylinder", "texture": "holy_rays", "blend": "alpha", "height": 4,
                 "scroll": [0, -1.2], "repeat": [3, 1], "follow": false, "life": 0.6},
                {"shape": "spiral", "texture": "wind_streak", "turns": 3},
                {"shape": "sphere", "texture": "shield_rim"}, {"shape": "ring", "texture": "a"},
                {"shape": "cone", "texture": "a"}, {"shape": "plane", "texture": "a"}]}"#,
        )
        .unwrap();
        assert!(def.emitters.is_empty());
        let m = &def.meshes;
        assert_eq!(
            (m[0].shape, m[0].radius, m[0].spin),
            (MeshShape::Disc, 1.5, 0.8)
        );
        assert_eq!(
            (m[1].blend, m[1].scroll, m[1].repeat),
            (Blend::Alpha, [0.0, -1.2], [3.0, 1.0])
        );
        assert!(!m[1].follow && m[0].follow);
        let verts = |s: &MeshSpec| s.mesh().count_vertices();
        assert_eq!(verts(&m[0]), 4);
        assert_eq!(verts(&m[1]), 33 * 2);
        assert_eq!(verts(&m[3]), 33 * 17);
        // The cylinder stands 4 yd up Bevy's +Y; the disc lies flat.
        let ys = |s: &MeshSpec| match s.mesh().attribute(Mesh::ATTRIBUTE_POSITION) {
            Some(bevy::mesh::VertexAttributeValues::Float32x3(p)) => p
                .iter()
                .map(|v| v[1])
                .fold((f32::MAX, f32::MIN), |a, y| (a.0.min(y), a.1.max(y))),
            _ => unreachable!(),
        };
        assert_eq!(ys(&m[1]), (0.0, 4.0));
        assert_eq!(ys(&m[0]), (0.0, 0.0));
        assert!(serde_json::from_str::<VfxDef>(r#"{"meshes": [{"shape": "torus"}]}"#).is_err());
        assert_eq!(ramp(&[[0.0], [1.0], [0.0]], 0.25, 0.25), [1.0]);
    }

    #[test]
    fn an_unknown_field_is_an_error_not_a_silent_default() {
        let bad = r#"{"emitters": [{"texture": "a", "colour": [1,1,1,1]}]}"#;
        assert!(serde_json::from_str::<VfxDef>(bad).is_err());
    }

    /// The lab pack end to end, off a pack-only chain: every `.vfx` a kit slot or a hardcoded row
    /// names reads and parses, and its textures exist. Run with the built pack:
    /// `WRATHPLUS_VFX_PACK=<dir> cargo test -p wrathplus-app-world own_vfx -- --ignored`.
    #[test]
    #[ignore = "needs a built lab-vfx pack (tools/gen_vfx.py pack)"]
    fn the_lab_pack_resolves_every_kit_slot_to_a_loadable_preset() {
        let root = std::path::PathBuf::from(std::env::var("WRATHPLUS_VFX_PACK").unwrap());
        // The catalog also wants SpellChainEffects.dbc, which no lab pack ships yet: an empty
        // build-12340 table (48 fields, 177-byte records).
        let stub = std::env::temp_dir().join(format!("wrathplus-vfx-stub-{}", std::process::id()));
        std::fs::create_dir_all(stub.join("DBFilesClient")).unwrap();
        let mut empty = b"WDBC".to_vec();
        for v in [0u32, 48, 177, 1] {
            empty.extend(v.to_le_bytes());
        }
        empty.push(0);
        std::fs::write(stub.join("DBFilesClient/SpellChainEffects.dbc"), empty).unwrap();
        let mut chain = wrathplus_formats::Chain::from_overrides(
            wrathplus_formats::AssetOverrides::from_roots([root, stub]).unwrap(),
            wrathplus_formats::DataProfile::default(),
        );
        let cat = wrathplus_formats::load_spell_visual_catalog(&mut chain).unwrap();
        let mut paths: Vec<String> = cat
            .kit_ids()
            .filter_map(|k| cat.kit(k))
            .flat_map(|k| k.effects().collect::<Vec<_>>())
            .filter_map(|(_, e)| cat.effect_path(e))
            .filter(|p| is_vfx_path(p))
            .map(str::to_string)
            .collect();
        paths.sort();
        paths.dedup();
        assert!(paths.len() >= 30, "kit slots naming ours: {}", paths.len());
        for name in [
            "HARDCODED Unit Level Up",
            "HARDCODED Loot Art",
            "HARDCODED Mount Poof",
        ] {
            let (_, p) = cat.hardcoded_effect(name).unwrap();
            assert!(is_vfx_path(p), "{name} -> {p}");
            paths.push(p.to_string());
        }
        for p in &paths {
            let def: VfxDef = serde_json::from_slice(&chain.read_file(p).unwrap())
                .unwrap_or_else(|e| panic!("{p}: {e}"));
            for em in &def.emitters {
                chain.read_file(&texture_path(p, &em.texture)).unwrap();
                assert!(em.emitter_def().timing.peak_rate() > 0.0, "{p} emits");
            }
            for m in &def.meshes {
                chain.read_file(&texture_path(p, &m.texture)).unwrap();
            }
        }
    }
}
