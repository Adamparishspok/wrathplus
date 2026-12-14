//! The sky dome, the gradient backdrop. The reference draws the sky first each frame as an unlit,
//! vertex-coloured dome without depth writes: a camera-centred cap of 1 apex and 5 rings × 24
//! segments, recentred by `−cos(45°)` so the rim sits at eye level (builder `0x6d0d10`, colours
//! `0x6d0f50`). The five `Light.dbc` `SkyColor` stops (LightIntBand rows 2 to 6) sit one per ring
//! at 90°, 16.8°, 9.8°, 3.7° and 1.8° of elevation, the horizon and below are the fog colour
//! (row 7), and colour is linear in elevation between rings.
//!
//! Here a world-aligned sphere around the camera interpolates the stops per fragment by view
//! elevation, at the far plane ([`crate::sky_order`]), so world geometry always paints over it.

use bevy::asset::RenderAssetUsages;
use bevy::camera::Projection;
use bevy::mesh::{Indices, MeshVertexBufferLayoutRef, PrimitiveTopology};
use bevy::pbr::{
    ExtendedMaterial, MaterialExtension, MaterialExtensionKey, MaterialExtensionPipeline,
    MaterialPlugin,
};
use bevy::prelude::*;
use bevy::render::render_resource::{
    AsBindGroup, RenderPipelineDescriptor, SpecializedMeshPipelineError,
};
use bevy::shader::ShaderRef;

use crate::dev_state::DebugState;
use crate::lighting::WowLighting;
use crate::view::WorldCamera;
use wrathplus_assets::AssetSet;

/// The unlit gradient sky; the `StandardMaterial` shell only supplies `unlit` and no culling.
pub type SkyMaterial = ExtendedMaterial<StandardMaterial, SkyExt>;

/// The five sky stops, zenith to horizon, and the fog colour on one binding (100); `sky.wgsl`'s
/// struct must match this field order.
#[derive(Asset, AsBindGroup, Clone, TypePath)]
pub struct SkyExt {
    /// `SkyColor0`: zenith (90°).
    #[uniform(100)]
    pub(crate) sky0: Vec4,
    /// `SkyColor1`: 16.8°.
    #[uniform(100)]
    pub(crate) sky1: Vec4,
    /// `SkyColor2`: 9.8°.
    #[uniform(100)]
    pub(crate) sky2: Vec4,
    /// `SkyColor3`: 3.7°.
    #[uniform(100)]
    pub(crate) sky3: Vec4,
    /// `SkyColor4`: 1.8°, the last sky ring.
    #[uniform(100)]
    pub(crate) sky4: Vec4,
    /// Fog colour (LightIntBand row 7): the horizon (0°) and below.
    #[uniform(100)]
    pub(crate) fog: Vec4,
    /// Dawn/dusk azimuthal warp (`0x6d0f50`): `x` the strength `S` (`WowLighting.sky_warp`, 0 for
    /// none), `y` the sun azimuth `atan2(sun.z, sun.x)` in radians, `zw` reserved.
    #[uniform(100)]
    pub(crate) warp: Vec4,
    /// The painted lane ([`PaintedSky`]): `xyz` the visible sun, camera to sun, `w` 1 when on (0
    /// leaves the reference dome above untouched).
    #[uniform(100)]
    pub(crate) sun: Vec4,
    /// `xyz` the white moon, camera to moon, `w` its phase in [0, 1): 0 new, 0.5 full.
    #[uniform(100)]
    pub(crate) moon: Vec4,
    /// `rgb` the celestial tint (sun or moon colour, sRGB), `w` the star alpha.
    #[uniform(100)]
    pub(crate) tint: Vec4,
    /// `x` the storm blend, `y` the cloud cover, `z` the lightning flash, `w` the sun disc scale.
    #[uniform(100)]
    pub(crate) weather: Vec4,
    /// `x` the star-field rotation (radians, one turn a game day), `y` the aurora strength, `z` 1
    /// for the night lane, `w` 1 for the overcast lane.
    #[uniform(100)]
    pub(crate) extra: Vec4,
}

/// The painted sky, opt-in (the lab sets it): a scattering gradient tinted by the `Light.dbc`
/// stops with a golden sun-side glow, a procedural sun with halo, a phased moon with glow and
/// twinkling stars on the dome, and cloud cover and lightning on the cloud dome. Off (the
/// default), every sky shader keeps its reference path.
#[derive(Resource, Clone, Copy, Debug, Default, PartialEq)]
pub struct PaintedSky {
    pub enabled: bool,
    /// Extra cloud cover, 0 clear to 1 overcast, on top of the storm blend.
    pub cloud_cover: f32,
    /// Lightning flash brightness this frame, 0 to 1.
    pub flash: f32,
    /// Ground wetness, 0 dry to 1 soaked (rain only): packed into row 20.z as `1 + wet`.
    pub wet: f32,
    /// Aurora strength on clear nights, 0 off to 1.
    pub aurora: f32,
    /// A fixed moon phase in [0, 1) (0 new, 0.5 full); `None` follows the game day count.
    pub moon_phase: Option<f32>,
    /// Clouds marched through a slab with sun attenuation (cloud.wgsl's volumetric lane), not the flat deck.
    pub volume: bool,
    /// With `volume`: march the slab at half resolution in its own pass ([`crate::cloud_march`]),
    /// a new step offset each frame blended over about eight frames, and let the dome sample the
    /// result. Off, the dome shader marches every sky pixel itself.
    pub volume_lowres: bool,
    /// The custom night sky (stage d of the sky system): 0 keeps the old night; otherwise `1 + meteor rate`, where the
    /// rate is 0 for a normal night's odd shooting star and 1 for a full meteor shower. Adds bright and hero four-point
    /// stars, a coloured nebula band with dust lanes, shooting stars and a bigger haloed moon.
    pub night_fx: f32,
}

impl PaintedSky {
    /// Moon phase in [0, 1) (0 new, 0.5 full) for a continuous game day count: a lunar month of
    /// eight game days, so a week of play sees every phase.
    ///
    /// With the night lever on (`WOW_SKY_NIGHT`, default) the phase swings between the quarters
    /// through full and never reaches new, so a night always has a moon to see.
    pub fn moon_phase(day: f64) -> f32 {
        let p = (day / 8.0).rem_euclid(1.0) as f32;
        if sky_lever("WOW_SKY_NIGHT") {
            0.5 - 0.22 * (p * std::f32::consts::TAU).cos()
        } else {
            p
        }
    }
}

/// A painted-lane kill switch: on unless the env var is `0`, read once per name.
pub fn sky_lever(name: &'static str) -> bool {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static SEEN: OnceLock<Mutex<HashMap<&'static str, bool>>> = OnceLock::new();
    let mut seen = SEEN.get_or_init(Default::default).lock().unwrap();
    *seen.entry(name).or_insert_with(|| std::env::var(name).map_or(true, |v| v != "0"))
}

impl MaterialExtension for SkyExt {
    /// The shared sky vertex stage, which pins depth to the far plane ([`crate::sky_order`]).
    fn vertex_shader() -> ShaderRef {
        crate::sky_order::SKY_VERTEX_SHADER.into()
    }

    fn fragment_shader() -> ShaderRef {
        "embedded://wrathplus_world/shaders/sky.wgsl".into()
    }

    /// No depth write, as every sky element inherits from `CSky::Render` (`0x6d4940`); the depth
    /// test stays on. The glare quads are then occluded by world geometry only, never the dome.
    fn specialize(
        _pipeline: &MaterialExtensionPipeline,
        descriptor: &mut RenderPipelineDescriptor,
        _layout: &MeshVertexBufferLayoutRef,
        _key: MaterialExtensionKey<Self>,
    ) -> Result<(), SpecializedMeshPipelineError> {
        if let Some(depth) = descriptor.depth_stencil.as_mut() {
            depth.depth_write_enabled = Some(false);
        }
        crate::sky_order::sky_pipeline_state(descriptor);
        Ok(())
    }
}

/// Marker for the sky-dome entity.
#[derive(Component)]
struct Sky;

/// The sky dome: spawned at startup, pinned to the camera and fed the `Light.dbc` colours each
/// frame.
pub(crate) struct SkyPlugin;

impl Plugin for SkyPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(MaterialPlugin::<SkyMaterial>::default())
            .init_resource::<PaintedSky>()
            .add_systems(Startup, setup_sky.after(AssetSet::Open))
            .add_systems(
                Update,
                (
                    // Reads the resolved atmosphere: unordered, it would paint last frame's
                    // palette, the underwater one on a surfacing frame.
                    update_sky_colors.in_set(crate::lighting::LightingConsumeSet),
                    // The skybox and submersion gates must read their settled resolves.
                    apply_sky_visibility
                        .after(crate::skybox::SkyboxResolve)
                        .after(crate::liquid::SubmersionVerdict),
                ),
            )
            // After propagation (`BillboardPlace`), from the camera's same-frame pose.
            .add_systems(
                PostUpdate,
                follow_camera.in_set(crate::billboard::BillboardPlace),
            );
    }
}

fn col(c: [f32; 3]) -> Vec4 {
    Vec4::new(c[0], c[1], c[2], 1.0)
}

/// A unit UV sphere (Y-up); the gradient is per fragment, so a modest tessellation suffices.
fn dome_mesh() -> Mesh {
    const STACKS: usize = 24;
    const SECTORS: usize = 48;
    let mut positions = Vec::new();
    let mut normals = Vec::new();
    let mut uvs = Vec::new();
    for i in 0..=STACKS {
        let v = i as f32 / STACKS as f32;
        let phi = v * std::f32::consts::PI; // 0 (zenith) .. π (nadir)
        let (sp, cp) = phi.sin_cos();
        for j in 0..=SECTORS {
            let u = j as f32 / SECTORS as f32;
            let theta = u * std::f32::consts::TAU;
            // The closing column is the first column's exact values: `sin(TAU)` in f32 is 1.7e-7, not 0, so the two
            // columns did not share positions and the rasteriser's shared-edge rule did not hold on the +X meridian.
            let (st, ct) = if j == SECTORS { (0.0, 1.0) } else { theta.sin_cos() };
            let p = [sp * ct, cp, sp * st]; // y = cos(phi): +1 zenith, −1 nadir
            positions.push(p);
            normals.push([-p[0], -p[1], -p[2]]); // inward (unused: unlit)
            uvs.push([u, v]);
        }
    }
    let mut indices: Vec<u32> = Vec::new();
    let stride = SECTORS + 1;
    for i in 0..STACKS {
        for j in 0..SECTORS {
            let a = (i * stride + j) as u32;
            let b = a + 1;
            let c = a + stride as u32;
            let d = c + 1;
            indices.extend_from_slice(&[a, b, c, b, d, c]);
        }
    }
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
    mesh.insert_indices(Indices::U32(indices));
    mesh
}

fn setup_sky(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<SkyMaterial>>,
) {
    let mesh = meshes.add(dome_mesh());
    // Seeded with the neutral-day fallback; `update_sky_colors` overwrites from Light.dbc each frame.
    let material = materials.add(SkyMaterial {
        base: StandardMaterial {
            unlit: true,
            cull_mode: None, // viewed from inside the dome
            ..default()
        },
        extension: SkyExt {
            sky0: col([0.30, 0.50, 0.85]),
            sky1: col([0.35, 0.58, 0.88]),
            sky2: col([0.55, 0.72, 0.92]),
            sky3: col([0.68, 0.80, 0.93]),
            sky4: col([0.78, 0.86, 0.95]),
            fog: col([0.55, 0.72, 0.92]),
            warp: Vec4::ZERO, // update_sky_colors fills S + sun azimuth each frame
            sun: Vec4::ZERO,
            moon: Vec4::ZERO,
            tint: Vec4::ZERO,
            weather: Vec4::ZERO,
            extra: Vec4::ZERO,
        },
    });
    commands.spawn((
        Mesh3d(mesh),
        MeshMaterial3d(material),
        Transform::default(),
        Sky,
    ));
}

/// Pin the dome to the camera, world-aligned, just inside the far plane; the radius only keeps it
/// unclipped, since occlusion is `sky_vertex.wgsl`'s far-depth pin.
#[allow(clippy::type_complexity)]
fn follow_camera(
    cam: Query<(&GlobalTransform, &Projection), With<WorldCamera>>,
    mut dome: Query<(&mut Transform, &mut GlobalTransform), (With<Sky>, Without<WorldCamera>)>,
) {
    let Some((cam_gt, proj)) = cam.iter().next() else {
        return;
    };
    let Ok((mut tf, mut gt)) = dome.single_mut() else {
        return;
    };
    let far = match proj {
        Projection::Perspective(p) => p.far,
        _ => 3000.0,
    };
    tf.translation = cam_gt.translation();
    tf.rotation = Quat::IDENTITY;
    tf.scale = Vec3::splat(far * 0.9);
    // Propagation already ran this frame, so the direct global write is what renders.
    *gt = GlobalTransform::from(*tf);
}

/// Hide the dome for the debug toggle, under a WMO skybox (its MOSB model replaces the gradient)
/// and while submerged: the reference's submerged test (`0x6812a4`) skips `CSky::Render`
/// (`0x6d4940`) whole. The skybox gate is its weight: below 0.99 the dome still draws under the
/// crossfading skybox ([`crate::skybox::SkyboxWeight`]).
fn apply_sky_visibility(
    debug: Res<DebugState>,
    skybox: Res<crate::skybox::SkyboxWeight>,
    underwater: Res<crate::liquid::Underwater>,
    mut dome: Query<&mut Visibility, With<Sky>>,
) {
    let Ok(mut vis) = dome.single_mut() else {
        return;
    };
    let want =
        if debug.lighting.disable_sky_dome || skybox.replaces_celestial() || underwater.0.any() {
            Visibility::Hidden
        } else {
            Visibility::Visible
        };
    if *vis != want {
        *vis = want;
    }
}

/// Push the time-of-day sky stops and fog colour (`WowLighting`) into the dome material.
fn update_sky_colors(
    light: Res<WowLighting>,
    painted: Res<PaintedSky>,
    time: Res<crate::lighting::WorldTime>,
    modern: Option<Res<crate::modern_lighting::ModernLighting>>,
    dome: Query<&MeshMaterial3d<SkyMaterial>, With<Sky>>,
    mut materials: ResMut<Assets<SkyMaterial>>,
) {
    let Ok(handle) = dome.single() else {
        return;
    };
    // Quantized to bytes (Light.dbc stops are byte colours) and write-gated, since a `get_mut`
    // alone re-uploads the material.
    let sky: Vec<Vec4> = light
        .sky
        .iter()
        .map(|c| col(wrathplus_assets::quant255(*c)))
        .collect();
    let f = wrathplus_assets::quant255(light.fog_color);
    // `fog.w` is unused by the shader.
    let fog = Vec4::new(f[0], f[1], f[2], 0.0);
    // Dawn/dusk warp: strength S and the sun's azimuth `atan2(z, x)`, quantized to 1/4096; S = 0
    // (midday, or a `highlightSky` 0 zone) leaves the gradient untouched.
    let s = light.celestial_dir;
    let sun_az = s.z.atan2(s.x);
    let warp = Vec4::new(
        wrathplus_assets::quantize(light.sky_warp, 4096.0),
        wrathplus_assets::quantize(sun_az, 4096.0),
        // The linear-HDR lane (`ModernLighting::linear_hdr`): the shader decodes its gamma out.
        if modern.is_some_and(|m| m.linear_hdr) { 1.0 } else { 0.0 },
        // The custom night lane, plus 4 when the cloud actors draw the clouds (the shader then drops its own soft night clouds).
        if painted.enabled {
            let actors = if painted.night_fx > 0.5 && crate::cloud_march::cloud_mode() == crate::cloud_march::CloudMode::Actors { 4.0 } else { 0.0 };
            wrathplus_assets::quantize(painted.night_fx + actors, 256.0)
        } else {
            0.0
        },
    );
    // The painted lane; all zero when off, so the reference path never re-uploads for it.
    let q = |v: f32| wrathplus_assets::quantize(v, 4096.0);
    let (sun, moon, tint, weather, extra) = if painted.enabled {
        let c = light.celestial_dir.normalize_or(Vec3::Y);
        let m = light.moon_dir_white.normalize_or(Vec3::NEG_Y);
        let t = light.celestial_tint;
        (
            Vec4::new(q(c.x), q(c.y), q(c.z), 1.0),
            Vec4::new(q(m.x), q(m.y), q(m.z), q(painted.moon_phase.unwrap_or_else(|| PaintedSky::moon_phase(time.day)))),
            Vec4::new(t[0], t[1], t[2], q(light.star_alpha)),
            Vec4::new(
                q(light.storm_bcc),
                q(painted.cloud_cover),
                q(painted.flash),
                q(light.sun_disc_scale),
            ),
            Vec4::new(
                q(time.minute_f / 1440.0 * std::f32::consts::TAU),
                q(painted.aurora),
                // The night lane (`WOW_SKY_NIGHT=0` off): blue night floor, stars by the sun's depth.
                if sky_lever("WOW_SKY_NIGHT") { 1.0 } else { 0.0 },
                // The overcast lane (`WOW_SKY_DECK=0` off): heavy cover greys the dome to the fog.
                if sky_lever("WOW_SKY_DECK") { 1.0 } else { 0.0 },
            ),
        )
    } else {
        (Vec4::ZERO, Vec4::ZERO, Vec4::ZERO, Vec4::ZERO, Vec4::ZERO)
    };
    wrathplus_assets::write_gated(
        &mut materials,
        &handle.0,
        |m| {
            m.extension.sky0 != sky[0]
                || m.extension.sky1 != sky[1]
                || m.extension.sky2 != sky[2]
                || m.extension.sky3 != sky[3]
                || m.extension.sky4 != sky[4]
                || m.extension.fog != fog
                || m.extension.warp != warp
                || m.extension.sun != sun
                || m.extension.moon != moon
                || m.extension.tint != tint
                || m.extension.weather != weather
                || m.extension.extra != extra
        },
        |m| {
            m.extension.sky0 = sky[0];
            m.extension.sky1 = sky[1];
            m.extension.sky2 = sky[2];
            m.extension.sky3 = sky[3];
            m.extension.sky4 = sky[4];
            m.extension.fog = fog;
            m.extension.warp = warp;
            m.extension.sun = sun;
            m.extension.moon = moon;
            m.extension.tint = tint;
            m.extension.weather = weather;
            m.extension.extra = extra;
        },
    );
}
