//! The procedural sky clouds: as in the reference, one coverage field feeds both the glare's cloud
//! occlusion and the visible dome, so the cloud over the sun is the cloud that dims it.
//!
//! Capture mode freezes the field's clock and rebuilds only when the density changes, so captures
//! stay byte-identical whatever the frame timing.

use bevy::pbr::MaterialPlugin;
use bevy::prelude::*;

use crate::lighting::WowLighting;
use wrathplus_assets::AssetSet;

mod kernel;
mod layer;

pub use layer::CloudMaterial;
mod tables;

pub use kernel::{occ1_moon, occ1_sun};

/// The live cloud coverage field.
#[derive(Resource)]
pub struct CloudCoverage {
    kernel: kernel::CloudKernel,
    /// Whether the init rebuild ran (`0x6cff90`); the bands scroll after it (`0x6cffc0`).
    primed: bool,
    frozen: bool,
    last_density: f32,
    last_frame: Option<kernel::CloudFrame>,
}

impl Default for CloudCoverage {
    fn default() -> Self {
        CloudCoverage {
            kernel: kernel::CloudKernel::default(),
            primed: false,
            frozen: std::env::var_os("WOW_CAPTURE").is_some(),
            last_density: 0.0,
            last_frame: None,
        }
    }
}

impl CloudCoverage {
    /// Coverage in [0, 1] toward camera-relative `d` (Bevy frame, +Y up).
    pub fn coverage(&self, d: Vec3) -> f32 {
        self.kernel.coverage(d)
    }
}

pub struct CloudsPlugin;

impl Plugin for CloudsPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(MaterialPlugin::<layer::CloudMaterial>::default())
            .init_resource::<CloudCoverage>()
            .add_systems(Startup, layer::setup_cloud_layer.after(AssetSet::Open))
            .add_systems(
                Update,
                (
                    // After the submersion verdict, so surfacing rebuilds the tile the frame the
                    // dome reappears, and after the lighting resolve, so that rebuild takes the
                    // air's density and palette rather than the water's.
                    tick_clouds
                        .after(crate::liquid::SubmersionVerdict)
                        .in_set(crate::lighting::LightingConsumeSet),
                    // After the skybox resolve and the submersion verdict, so the dome hides in
                    // the same frame as the rest of the sky.
                    layer::apply_cloud_visibility
                        .after(crate::skybox::SkyboxResolve)
                        .after(crate::liquid::SubmersionVerdict),
                    layer::sync_cloud_linear,
                    sync_cloud_weather.in_set(crate::lighting::LightingConsumeSet),
                ),
            )
            // Camera-anchored after transform propagation, like the sky dome.
            .add_systems(
                PostUpdate,
                layer::follow_cloud_dome.in_set(crate::billboard::BillboardPlace),
            );
    }
}

/// Advances the coverage field (a full rebuild first, then the 10 Hz band scroll) and re-uploads
/// its texels when they change, as the reference does per regen (`0x58ac70`).
fn tick_clouds(
    mut cov: ResMut<CloudCoverage>,
    light: Res<WowLighting>,
    time: Res<Time>,
    clock: Option<Res<layer::CloudLayer>>,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<layer::CloudMaterial>>,
    underwater: Res<crate::liquid::Underwater>,
    mut was_submerged: Local<bool>,
) {
    // Surfacing forces a full rebuild: the reference's wet→dry edge (`0x680ac3`) calls
    // `0x6d2210(1)`, which selects `0x6cff90`; a band scroll would bring the clouds back over
    // 0.4 s. Going under needs nothing, since the sky pass is skipped while submerged.
    let submerged = underwater.0.any();
    let surfaced = *was_submerged && !submerged;
    *was_submerged = submerged;
    let density = light.cloud_density;
    let frame = kernel::CloudFrame {
        sun: light.cloud_colors[0],
        slope: light.cloud_colors[1],
        gbase: light.cloud_colors[2],
        bcc: light.storm_bcc,
        glow_dir: light.cloud_glow_dir,
        glow_track: light.cloud_glow_track,
    };
    static CLOUD_DUMP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let cloud_dump = *CLOUD_DUMP.get_or_init(|| std::env::var_os("WOW_CLOUD_DUMP").is_some());
    if surfaced && cloud_dump {
        eprintln!("[cloud] surfaced -> full rebuild (C {density:.3})");
    }
    if cloud_dump && cov.last_frame != Some(frame) {
        eprintln!(
            "[cloud] C {density:.3} sun {:?} slope {:?} gbase {:?} bcc {:.2} glow_dir {:?} track {:.2}",
            frame.sun, frame.slope, frame.gbase, frame.bcc, frame.glow_dir, frame.glow_track
        );
    }
    let changed = if !cov.primed || surfaced || (cov.frozen && density != cov.last_density) {
        cov.primed = true;
        cov.last_density = density;
        cov.last_frame = Some(frame);
        cov.kernel.rebuild(density, &frame);
        true
    } else if cov.frozen {
        // Frozen clock: coverage stays put; recolor only when the color inputs move.
        if cov.last_frame != Some(frame) {
            cov.last_frame = Some(frame);
            cov.kernel.recolor(&frame);
            true
        } else {
            false
        }
    } else {
        cov.kernel.tick(time.delta_secs(), density, &frame)
    };
    if changed {
        if let Some(layer) = clock.as_ref() {
            if let Some(mut image) = images.get_mut(&layer.image) {
                image
                    .data
                    .as_mut()
                    .expect("cpu-side cloud image")
                    .copy_from_slice(cov.kernel.rgba().as_flattened());
                // Touch the material: a modified Image gets a new GPU texture, and a stale bind
                // group keeps sampling the first upload.
                let _ = materials.get_mut(&layer.material).map(bevy::asset::AssetMut::into_inner);
            }
        }
    }
}

/// Feeds the painted lane's weather and light into the cloud material, write-gated.
fn sync_cloud_weather(
    painted: Res<crate::sky::PaintedSky>,
    light: Res<crate::lighting::WowLighting>,
    modern: Option<Res<crate::modern_lighting::ModernLighting>>,
    layer: Option<Res<layer::CloudLayer>>,
    mut materials: ResMut<Assets<layer::CloudMaterial>>,
    mut image_events: MessageReader<AssetEvent<Image>>,
) {
    // The half-resolution lane's image was replaced (sized to the view): touch the material, or its
    // bind group keeps the old texture.
    let march = crate::cloud_march::CLOUD_MARCH_IMAGE.id();
    let march_moved = image_events.read().fold(false, |moved, e| moved || e.is_added(march) || e.is_modified(march));
    let Some(layer) = layer else {
        return;
    };
    if march_moved {
        let _ = materials.get_mut(&layer.material).map(bevy::asset::AssetMut::into_inner);
    }
    let q = |v: f32| wrathplus_assets::quantize(v, 256.0);
    let (weather, tint, deck) = if painted.enabled {
        let t = light.celestial_tint;
        let day = (light.celestial_dir.y * 6.0 + 0.5).clamp(0.0, 1.0);
        // The overcast deck's grey is the fog colour, decoded like the texels in the linear lane.
        let lin = modern.as_ref().is_some_and(|m| m.linear_hdr);
        let f = light.fog_color.map(|c| q(if lin { srgb_to_linear(c) } else { c }));
        (
            // 3 the volumetric lane marched at half resolution (`cloud_march`), 2 marched in the dome
            // shader, 1 the flat painted deck.
            Vec4::new(lane(&painted), q(painted.cloud_cover), q(painted.flash), q(light.storm_bcc)),
            Vec4::new(q(t[0]), q(t[1]), q(t[2]), q(day)),
            Vec4::new(f[0], f[1], f[2], if crate::sky::sky_lever("WOW_SKY_DECK") { 1.0 } else { 0.0 }),
        )
    } else {
        (Vec4::ZERO, Vec4::ZERO, Vec4::ZERO)
    };
    // `l2.z`: the frame is linear (the lit-volume clouds then skip their sRGB encode).
    let lin = if modern.as_ref().is_some_and(|m| m.linear_hdr) { 1.0 } else { 0.0 };
    // `l2.w`: a storm deck with structure (`LAB_RAIN_SKY`, default on, `=0` the smooth grey sheet): dark billowed masses and ragged lighter gaps.
    static STORM: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    let storm = *STORM.get_or_init(|| if std::env::var("LAB_RAIN_SKY").as_deref() == Ok("0") { 0.0 } else { 1.0 });
    wrathplus_assets::write_gated(
        &mut materials,
        &layer.material,
        |m| m.extension.weather != weather || m.extension.light != tint || m.extension.deck != deck || m.extension.l2.z != lin || m.extension.l2.w != storm,
        |m| {
            m.extension.weather = weather;
            m.extension.light = tint;
            m.extension.deck = deck;
            m.extension.l2.z = lin;
            m.extension.l2.w = storm;
        },
    );
}

fn lane(painted: &crate::sky::PaintedSky) -> f32 {
    match (painted.volume, painted.volume_lowres) {
        (true, true) => 3.0,
        (true, false) => 2.0,
        _ => 1.0,
    }
}

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}
