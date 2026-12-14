//! Live-tunable client values for the lab's in-game tuning panel. Every default equals the
//! constant it replaces, so a build that never inserts [`WorldTuning`] behaves as before: readers
//! take an `Option<Res<WorldTuning>>` and fall back to [`WorldTuning::default`]. The lab owns the
//! panel, the TOML file and the insert; this crate only defines the values.

use bevy::prelude::*;
use serde::{Deserialize, Serialize};

/// Everything the wrathplus crates read. Movement speed is not here: the server owns it.
#[derive(Resource, Clone, Copy, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WorldTuning {
    pub camera: CameraTuning,
    pub anim: AnimTuning,
    pub seat: SeatTuning,
    pub creature: CreatureTuning,
    pub model_light: ModelLightTuning,
    pub flames: FlameTuning,
    pub glass: GlassTuning,
    pub swirl: SwirlTuning,
    pub terrain_rock: TerrainRockTuning,
    pub terrain: TerrainTuning,
}

impl WorldTuning {
    /// The live values, or the defaults in a world (a test) that never inserted the resource.
    pub fn get(res: &Option<Res<WorldTuning>>) -> WorldTuning {
        res.as_deref().copied().unwrap_or_default()
    }
}

/// Prop flames (`custom_gltf/flames.rs`): global multipliers on every `flames` layout entry's light.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct FlameTuning {
    /// Light brightness (x), light reach (x), flicker depth (x).
    pub intensity: f32,
    pub range: f32,
    pub flicker: f32,
    /// Flame light colour (x per channel).
    pub tint: [f32; 3],
    /// Flicker speed (x).
    pub flicker_speed: f32,
}

impl Default for FlameTuning {
    fn default() -> Self {
        Self { intensity: 1.0, range: 1.3, flicker: 1.0, tint: [1.0; 3], flicker_speed: 1.0 } // 2026-12-12: reach 1.3x so lantern light spreads on ground and walls (PS16 night)
    }
}

/// Window panes (`custom_gltf/glass.rs`). Live: a change re-applies to every pane.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct GlassTuning {
    /// Bevy reflectance: 0.5 is real glass (4% of the light mirrored face-on). 0.7 (before 2026-12-07) mirrored the
    /// sky as a white rectangle at midday.
    pub reflectance: f32,
    /// Default 0.5 (2026-12-07): at 0.25 a pane seen from indoors at noon was still a flat white rectangle.
    /// Perceptual roughness: 0.05 is a clean mirror, higher spreads and dims the reflection. `WOW_GLASS_ROUGH` wins when set.
    pub roughness: f32,
}

impl Default for GlassTuning {
    fn default() -> Self {
        Self { reflectance: 0.5, roughness: 0.5 }
    }
}

/// Portal swirl glow (`custom_gltf/swirl.rs`). Live.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct SwirlTuning {
    /// Emissive multiplier. 2.5 (before 2026-12-07) clipped to a flat magenta under the current exposure.
    /// `WOW_PORTAL_SWIRL_STRENGTH` wins when set.
    pub strength: f32,
    /// Share of white in the glow colour, so a bright swirl goes pale and not to one saturated hue.
    pub white: f32,
}

impl Default for SwirlTuning {
    fn default() -> Self {
        Self { strength: 0.6, white: 0.25 }
    }
}

/// Rock props drawn with the terrain's own rock and moss tiles (`custom_gltf/terrain_rock.rs`). Live.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct TerrainRockTuning {
    /// World units per tile repeat: the larger, the bigger the rock grain.
    pub tile: f32,
    /// Up-facing share of the surface normal (0 to 1) where moss starts, and where it is full. Steeper faces stay bare rock.
    pub moss_start: f32,
    pub moss_full: f32,
    /// Moss strength (x): 0 is bare rock everywhere, 1 the full cover.
    pub moss: f32,
}

impl Default for TerrainRockTuning {
    fn default() -> Self {
        Self { tile: 6.0, moss_start: 0.25, moss_full: 0.7, moss: 1.0 }
    }
}

/// The ground's steep faces (`terrain.wesl`): past `steep_start` the painted layers are re-sampled from the side
/// instead of from above, fully by `steep_full`. Live.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct TerrainTuning {
    /// Slope in degrees from flat where the side projection starts (25 to 60).
    pub steep_start: f32,
    /// Slope in degrees where it is complete (25 to 60, at least 2 above `steep_start`).
    pub steep_full: f32,
    /// 0 to 1: how early inside that band the colour drops the top-down sample (which stretches down a slope and
    /// blurs). 0 is an even cross-fade.
    pub steep_planar_cut: f32,
}

impl Default for TerrainTuning {
    fn default() -> Self {
        // cos 38.74 = 0.78 and cos 56.63 = 0.55: the shader's thresholds before this was a value.
        Self { steep_start: 38.74, steep_full: 56.63, steep_planar_cut: 0.0 }
    }
}

impl TerrainTuning {
    /// The shader's three values, clamped.
    pub fn packed(&self) -> [f32; 3] {
        let start = self.steep_start.clamp(25.0, 58.0);
        [start, self.steep_full.clamp(start + 2.0, 60.0), self.steep_planar_cut.clamp(0.0, 1.0)]
    }
}

/// Set by the lab's F10 panel: the dev egui lane stays on while it is open.
#[derive(Resource, Default)]
pub struct TuningPanelOpen(pub bool);

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct CameraTuning {
    /// Vertical field of view, degrees (`CAM_FOVY`).
    pub fov_deg: f32,
    /// Orbit distance the rig glides to when this value changes, yd.
    pub default_zoom: f32,
    /// Wheel zoom ceiling, yd (`ZoomLimit::max`, 0..=50).
    pub max_zoom: f32,
    /// Mouse-look multiplier (`LookConfig::sensitivity`, stock 1.0).
    pub mouse_sensitivity: f32,
    /// `cameraTargetSmoothSpeed`: how fast the pivot catches the body.
    pub target_smooth_speed: f32,
}

impl Default for CameraTuning {
    fn default() -> Self {
        Self {
            fov_deg: 45.0,
            default_zoom: 15.0,
            max_zoom: 15.0,
            mouse_sensitivity: 1.0,
            target_smooth_speed: 90.0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AnimTuning {
    /// Walk and Run clip ground speed at scale 1 (model units/s), `custom_gltf::stride`.
    pub walk_stride: f32,
    pub run_stride: f32,
    /// The gait playback-rate clamp.
    pub gait_rate_min: f32,
    pub gait_rate_max: f32,
    /// Cross-fade seconds: base clip, into a swing, overlay fade-in.
    pub base_fade: f32,
    pub swing_fade: f32,
    pub over_fade_in: f32,
    /// Multiplier on every custom-glTF animation's speed.
    pub speed_mult: f32,
    /// Multiplier on the hero follower's render scale.
    pub hero_scale: f32,
    /// Hero hair colour: RGB multiply on the `Hair` material's texture (white keeps the texture).
    /// shortcut: one live colour; map the character-create hair colour byte onto it later.
    pub hair_tint: [f32; 3],
}

impl Default for AnimTuning {
    fn default() -> Self {
        Self {
            walk_stride: 2.429,
            run_stride: 6.008,
            gait_rate_min: 0.5,
            gait_rate_max: 1.3,
            base_fade: 0.2,
            swing_fade: 0.1,
            over_fade_in: 0.1,
            speed_mult: 1.0,
            hero_scale: 1.0,
            hair_tint: [1.0; 3],
        }
    }
}

/// How our own glTF models (props, trees, NPCs, hero, gear: `custom_gltf`) are lit. `lit` takes the
/// WoW sun (`WowLighting`: direction, diffuse and ambient from Light.dbc, so time of day) with
/// Lambert shading; off is the old flat `unlit` base colour, for A/B.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelLightTuning {
    pub lit: bool,
    /// Multiplier on the sun's diffuse colour (1 = the same strength the WoW doodad shader uses).
    pub sun_gain: f32,
    /// Multiplier on the ambient colour.
    pub ambient_gain: f32,
    /// Extra sky fill by day on props and buildings: the ambient is multiplied by `1 + day_fill` while the sun is up
    /// (faded out through dusk into night, which keeps its own dark ambient). Lifts shaded walls and recesses.
    pub day_fill: f32,
    /// Hemisphere ambient on props and buildings, 0..1: how much of the ambient is directional (cool sky from above,
    /// warm ground bounce from below, warm from a low sun's side) instead of flat. Day and outdoors only.
    pub hemi: f32,
    /// Character (unit) M2 look, live via `wrathplus_world::lighting::M2Look`: fresnel rim strength,
    /// blend toward a harder key-lit N·L, and plate glint. Env `WOW_M2_RIM`/`FORM`/`SPEC` override for A/B.
    pub rim: f32,
    pub form: f32,
    pub spec: f32,
    /// The world view's final grade (`wrathplus_world::ffx_glow::FfxGrade`, gamma bytes, after the
    /// glow): brightness gain, saturation, warmth (red up, blue down), contrast about mid-grey.
    /// Identity 1/1/0/1. Here so the F7 panel saves it with the rest; `WOW_GRADE=b,s,w,c` wins for A/B.
    pub brightness: f32,
    pub saturation: f32,
    pub warmth: f32,
    pub contrast: f32,
    /// Multiplier on the zone's FFX glow weight (`wrathplus_world::ffx_glow::FfxGlowMult`), 1 = as authored.
    pub glow: f32,
}

impl Default for ModelLightTuning {
    fn default() -> Self {
        Self {
            lit: true,
            sun_gain: 1.0,
            ambient_gain: 1.0,
            day_fill: 0.45, // 2026-12-12: was 0.6 (PS16: too much uniform ambient by day)
            hemi: 0.6,
            // Set 10 blind A/B: hub 6/6, crypt 5/6.
            rim: 0.8,
            form: 0.7,
            spec: 0.0,
            brightness: 1.0,
            saturation: 1.0,
            warmth: 0.0,
            contrast: 1.0,
            glow: 1.0,
        }
    }
}

/// Mount and swim seats (`custom_gltf`), model units.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct SeatTuning {
    pub mount_k: f32,
    pub wolf_back: f32,
    pub hero_hips: f32,
    pub swim_seat: f32,
    pub swim_hips: f32,
    pub swim_idle_hips: f32,
    /// A rider's hips joint over a saddled mount's `Saddle` joint (`mount_seat`), rider model units.
    pub hips_lift: f32,
    /// How far an Aurenai (race 10) M2 rider's seat drops below the Saddle joint, yards: the blood-elf Mount pose
    /// holds the hips higher over the attachment than the human's, so the rider hovers over the seat.
    pub aurenai_drop: f32,
}

impl Default for SeatTuning {
    fn default() -> Self {
        Self {
            mount_k: 1.25,
            wolf_back: 1.42,
            hero_hips: 1.336,
            swim_seat: 0.83,
            swim_hips: 0.96,
            swim_idle_hips: 1.23,
            hips_lift: 0.352, // the Mount clip's hips over its seat (lab tools/mount_preview.py)
            aurenai_drop: 0.15, // measured in the studio on the riding horse, both sexes: hips land in the saddle
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct CreatureTuning {
    /// Creature turn-rate cap, radians per second (`motion::facing`, `motion::spline`).
    pub max_turn_rate: f32,
}

impl Default for CreatureTuning {
    fn default() -> Self {
        Self {
            max_turn_rate: std::f32::consts::TAU,
        }
    }
}
