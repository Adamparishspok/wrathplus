//! Our own spell effects, in place of M2 effect models. A `SpellVisualEffectName` row whose model
//! path ends `.vfx` names a JSON particle preset in the packs (the lab's `assets/vfx`, docs/vfx.md)
//! instead of an `.mdx`; every kit consumer that goes through [`super::resolve_spell_fx`] (precast,
//! cast, impact, state and channel kits, melee spurts, loot art, level-up) then plays it at the
//! same attach point and on the same lifecycle. Each emitter becomes a [`ParticleEmitterDef`] with
//! constant tracks, so the M2 particle lane simulates and draws it. A path without `.vfx` never
//! reaches this module, so stock rows behave as before.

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
    pub emitters: Vec<EmitterSpec>,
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
        }
    }
}

impl EmitterSpec {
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
            tile_rows: 1,
            tile_cols: 1,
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
                head_cells: [CellRamp::new(0, 0); 2],
                tail_cells: [CellRamp::new(0, 0); 2],
                repeat: [1.0; 2],
                head_track: Vec::new(),
                tail_track: Vec::new(),
            },
        }
    }
}

/// A loaded effect, its emitters ready for [`particles::spawn_emitter`].
pub struct OwnEffect {
    pub life: f32,
    pub sound: Option<u32>,
    pub emitters: Vec<ModelEmitter>,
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
    OwnEffect {
        life: def.life,
        sound: def.sound,
        emitters,
    }
}

/// Hang `fx`'s emitters on an instance root. Its particles drain when the root goes, as the M2
/// lane's teardown drains them.
pub fn spawn_own(commands: &mut Commands, root: Entity, fx: &OwnEffect) {
    for em in &fx.emitters {
        particles::spawn_emitter(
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        for name in ["HARDCODED Unit Level Up", "HARDCODED Loot Art"] {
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
        }
    }
}
