//! The volumetric cloud lane at half resolution: the slab march of `cloud.wesl`'s volumetric lane,
//! moved out of the dome shader into two full-screen passes the dome then samples.
//!
//! In the dome shader every sky pixel marched 8 to 28 samples with a fixed per-pixel offset, which
//! cost a full-resolution march and left radial streaks where neighbouring offsets lined up. Here:
//!
//! 1. March, at half resolution: 12 samples from an offset that moves every frame, into a target
//!    holding r opacity, g lit share, b thickness, a cirrus (`shaders/cloud_march.wesl`).
//! 2. Resolve, at half resolution: blend the new march into last frame's result, re-projected with
//!    last frame's camera (the clouds are at infinity, so only its turn counts) and clamped to the
//!    new neighbourhood, so the moving offset averages out over about eight frames.
//!
//! The resolve writes [`CLOUD_MARCH_IMAGE`], an `Image` asset the main world owns and sizes to the
//! world camera's viewport via [`cloud_size`], so the dome material can bind it like any texture
//! (`CloudExt` binding 103). A render-graph texture would need a view-level bind group the material
//! system has no place for. The resolved image is then copied into this view's own history texture
//! for the next frame, so the material always samples the one image. The passes run between the
//! prepasses and the main pass, so the dome samples this frame's clouds (no frame of latency).
//!
//! On only with `PaintedSky { enabled, volume, volume_lowres }` all set; the dome shader's own
//! march stays as the lane without `volume_lowres`.

use bevy::asset::{uuid_handle, RenderAssetUsages};
use bevy::core_pipeline::{Core3d, Core3dSystems};
use bevy::core_pipeline::FullscreenShader;
use bevy::ecs::query::QueryItem;
use bevy::image::ImageSampler;
use bevy::pbr::{
    GpuLights, LightMeta, ViewLightsUniformOffset, MAX_CASCADES_PER_LIGHT, MAX_DIRECTIONAL_LIGHTS,
};
use bevy::prelude::*;
use crate::view_pass::{view_pass, NodeRunError, ViewPass};
use bevy::render::diagnostic::RecordDiagnostics;
use bevy::render::extract_resource::{ExtractResource, ExtractResourcePlugin};
use bevy::render::globals::{GlobalsBuffer, GlobalsUniform};
use bevy::render::render_asset::RenderAssets;
use bevy::render::render_resource::binding_types::{
    sampler, texture_2d, texture_3d, uniform_buffer, uniform_buffer_sized,
};
use bevy::render::render_resource::*;
use bevy::render::renderer::{RenderContext, RenderDevice, RenderQueue};
use bevy::render::texture::{CachedTexture, GpuImage, TextureCache};
use bevy::render::view::{ExtractedView, ViewUniform, ViewUniformOffset, ViewUniforms};
use bevy::render::{Render, RenderApp, RenderStartup, RenderSystems};
use bevy::shader::ShaderDefVal;

use crate::view::WorldCamera;

/// The resolved clouds the dome samples: r opacity, g lit share, b thickness, a cirrus. A 1x1
/// placeholder while the lane is off, so the dome material always has its texture.
pub const CLOUD_MARCH_IMAGE: Handle<Image> = uuid_handle!("6f0c2a8e-4b1d-4c7a-9e35-2d8b7f41a6c3");

/// Default divisor for ray-marched clouds.
pub const SCALE: u32 = 2;

/// Painted banks have thin edges and need no temporal reconstruction. Draw
/// them at native resolution up to a 1080p budget, never below the old size.
/// Keep the heavier night and twilight marches at their original resolution.
fn cloud_size(size: UVec2, banks_only: bool) -> UVec2 {
    static OVERRIDE: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    let divisor = OVERRIDE.get_or_init(|| std::env::var("LAB_CLOUD_SCALE").ok().and_then(|v| v.parse::<u32>().ok()).map(|v| v.clamp(1, 4)));
    if banks_only && divisor.is_none() {
        let ratio = (1920.0 * 1080.0 / (size.x as f32 * size.y as f32)).sqrt().clamp(1.0 / SCALE as f32, 1.0);
        return (size.as_vec2() * ratio).ceil().as_uvec2().max(UVec2::ONE);
    }
    let d = divisor.unwrap_or(SCALE);
    UVec2::new(size.x.div_ceil(d), size.y.div_ceil(d)).max(UVec2::ONE)
}
/// The new frame's share of the temporal blend: about eight frames of memory.
const TEMPORAL_BLEND: f32 = 0.125;
const MARCH_FORMAT: TextureFormat = TextureFormat::Rgba16Float;
const UNIFORM_FLOATS: usize = 4 + 16 + 4 + 4 + 7 * 4;
const UNIFORM_BYTES: u64 = UNIFORM_FLOATS as u64 * 4;
const ACTOR_BYTES: u64 = crate::sky_actors::ACTOR_ROWS as u64 * 16;


/// Edge of the tileable cloud-shape noise volume, in texels, and its mip count (64 down to 2).
const NOISE_SIZE: u32 = 64;
const NOISE_MIPS: u32 = 6;

fn hash3(x: i32, y: i32, z: i32, seed: u32) -> u32 {
    let mut h = (x as u32).wrapping_mul(0x8da6_b343)
        ^ (y as u32).wrapping_mul(0xd816_3841)
        ^ (z as u32).wrapping_mul(0xcb1a_b31f)
        ^ seed.wrapping_mul(0x9e37_79b1);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2c1b_3c6d);
    h ^= h >> 12;
    h = h.wrapping_mul(0x297a_2d39);
    h ^ (h >> 15)
}

fn unit(h: u32) -> f32 {
    (h >> 8) as f32 / 16_777_216.0
}

/// Tileable Worley (cellular) distance in a `cells`^3 lattice that wraps: `1 - F1`, so a cell centre is 1.
fn worley3(p: Vec3, cells: i32, seed: u32) -> f32 {
    let q = p * cells as f32;
    let base = q.floor();
    let f = q - base;
    let (bx, by, bz) = (base.x as i32, base.y as i32, base.z as i32);
    let mut best = 4.0f32;
    for dz in -1..=1 {
        for dy in -1..=1 {
            for dx in -1..=1 {
                let (cx, cy, cz) = ((bx + dx).rem_euclid(cells), (by + dy).rem_euclid(cells), (bz + dz).rem_euclid(cells));
                let pt = Vec3::new(
                    unit(hash3(cx, cy, cz, seed)),
                    unit(hash3(cx, cy, cz, seed ^ 0x55)),
                    unit(hash3(cx, cy, cz, seed ^ 0xaa)),
                );
                let d = Vec3::new(dx as f32, dy as f32, dz as f32) + pt - f;
                best = best.min(d.length_squared());
            }
        }
    }
    1.0 - best.sqrt().min(1.0)
}

/// Tileable gradient noise (Perlin) with `cells` lattice cells per tile, about -1..1.
fn perlin3(p: Vec3, cells: i32, seed: u32) -> f32 {
    let q = p * cells as f32;
    let base = q.floor();
    let f = q - base;
    let u = f * f * f * (f * (f * 6.0 - Vec3::splat(15.0)) + Vec3::splat(10.0));
    let (bx, by, bz) = (base.x as i32, base.y as i32, base.z as i32);
    let corner = |dx: i32, dy: i32, dz: i32| -> f32 {
        let h = hash3((bx + dx).rem_euclid(cells), (by + dy).rem_euclid(cells), (bz + dz).rem_euclid(cells), seed);
        let g = Vec3::new(unit(h) * 2.0 - 1.0, unit(h.rotate_left(11) ^ 0x9e37) * 2.0 - 1.0, unit(h.rotate_left(21) ^ 0x7f4a) * 2.0 - 1.0)
            .normalize_or_zero();
        g.dot(f - Vec3::new(dx as f32, dy as f32, dz as f32))
    };
    let x00 = corner(0, 0, 0) + (corner(1, 0, 0) - corner(0, 0, 0)) * u.x;
    let x10 = corner(0, 1, 0) + (corner(1, 1, 0) - corner(0, 1, 0)) * u.x;
    let x01 = corner(0, 0, 1) + (corner(1, 0, 1) - corner(0, 0, 1)) * u.x;
    let x11 = corner(0, 1, 1) + (corner(1, 1, 1) - corner(0, 1, 1)) * u.x;
    let y0 = x00 + (x10 - x00) * u.y;
    let y1 = x01 + (x11 - x01) * u.y;
    (y0 + (y1 - y0) * u.z) * 1.6
}

/// The cloud-shape volume, RGBA8, all mips, tileable on every axis:
/// r Perlin-Worley (the mass: lumps with Perlin's smooth gaps), g, b, a inverted Worley at 4, 8 and 16 cells
/// (billows, cauliflower, wisps). Each channel is stretched to fill 0..1 so the shader's thresholds are stable.
fn build_noise_volume() -> Vec<u8> {
    let n = NOISE_SIZE as usize;
    let mut raw = vec![[0.0f32; 4]; n * n * n];
    for z in 0..n {
        for y in 0..n {
            for x in 0..n {
                let p = (Vec3::new(x as f32, y as f32, z as f32) + Vec3::splat(0.5)) / n as f32;
                let perlin = 0.5 * perlin3(p, 4, 1) + 0.28 * perlin3(p, 8, 2) + 0.14 * perlin3(p, 16, 3) + 0.08 * perlin3(p, 32, 4);
                let w4 = worley3(p, 4, 11);
                let w8 = worley3(p, 8, 12);
                let w16 = worley3(p, 16, 13);
                // Perlin-Worley: Perlin remapped up from the Worley field, so the gaps stay smooth and the lumps round.
                let wl = 0.625 * w4 + 0.25 * w8 + 0.125 * w16;
                let pw = ((perlin * 0.5 + 0.5) - (1.0 - wl) * 0.55).max(0.0);
                raw[(z * n + y) * n + x] = [pw, w4, w8, w16];
            }
        }
    }
    let mut lo = [f32::MAX; 4];
    let mut hi = [f32::MIN; 4];
    for v in &raw {
        for c in 0..4 {
            lo[c] = lo[c].min(v[c]);
            hi[c] = hi[c].max(v[c]);
        }
    }
    for v in &mut raw {
        for c in 0..4 {
            v[c] = (v[c] - lo[c]) / (hi[c] - lo[c]).max(1e-4);
        }
    }
    // The mass channel is rank-normalised (a uniform histogram), so a threshold t covers exactly 1 - t of the sky.
    let mut order: Vec<usize> = (0..raw.len()).collect();
    order.sort_by(|&a, &b| raw[a][0].total_cmp(&raw[b][0]));
    let last = (order.len() - 1) as f32;
    for (rank, &i) in order.iter().enumerate() {
        raw[i][0] = rank as f32 / last;
    }
    // Mip chain by box filter (the volume wraps, but a plain 2x2x2 average is exact for a power of two).
    let mut out = Vec::new();
    let mut level = raw;
    let mut size = n;
    for mip in 0..NOISE_MIPS {
        out.extend(level.iter().flat_map(|v| v.iter().map(|c| (c.clamp(0.0, 1.0) * 255.0 + 0.5) as u8)));
        if mip + 1 == NOISE_MIPS {
            break;
        }
        let half = size / 2;
        let mut next = vec![[0.0f32; 4]; half * half * half];
        for z in 0..half {
            for y in 0..half {
                for x in 0..half {
                    let mut sum = [0.0f32; 4];
                    for dz in 0..2 {
                        for dy in 0..2 {
                            for dx in 0..2 {
                                let v = level[((z * 2 + dz) * size + (y * 2 + dy)) * size + (x * 2 + dx)];
                                for c in 0..4 {
                                    sum[c] += v[c] * 0.125;
                                }
                            }
                        }
                    }
                    next[(z * half + y) * half + x] = sum;
                }
            }
        }
        level = next;
        size = half;
    }
    out
}

/// Edge of the tileable 2D weather map, in texels.
const WEATHER_SIZE: u32 = 512;

/// Tileable 2D gradient noise with `cx` by `cy` lattice cells per tile (the axes may differ, for streaks), about -1..1.
fn perlin2(x: f32, y: f32, cx: i32, cy: i32, seed: u32) -> f32 {
    let (qx, qy) = (x * cx as f32, y * cy as f32);
    let (bx, by) = (qx.floor(), qy.floor());
    let (fx, fy) = (qx - bx, qy - by);
    let fade = |t: f32| t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
    let (ux, uy) = (fade(fx), fade(fy));
    let (bx, by) = (bx as i32, by as i32);
    let corner = |dx: i32, dy: i32| -> f32 {
        let h = hash3((bx + dx).rem_euclid(cx), (by + dy).rem_euclid(cy), 0, seed);
        let a = unit(h) * std::f32::consts::TAU;
        a.cos() * (fx - dx as f32) + a.sin() * (fy - dy as f32)
    };
    let x0 = corner(0, 0) + (corner(1, 0) - corner(0, 0)) * ux;
    let x1 = corner(0, 1) + (corner(1, 1) - corner(0, 1)) * ux;
    (x0 + (x1 - x0) * uy) * 1.4
}

/// Tileable 2D Worley `1 - F1` (a cell centre is 1) with `cx` by `cy` cells per tile.
fn worley2(x: f32, y: f32, cx: i32, cy: i32, seed: u32) -> f32 {
    let (qx, qy) = (x * cx as f32, y * cy as f32);
    let (bx, by) = (qx.floor(), qy.floor());
    let (fx, fy) = (qx - bx, qy - by);
    let (bx, by) = (bx as i32, by as i32);
    let mut best = 4.0f32;
    for dy in -1..=1 {
        for dx in -1..=1 {
            let (gx, gy) = ((bx + dx).rem_euclid(cx), (by + dy).rem_euclid(cy));
            let px = unit(hash3(gx, gy, 0, seed));
            let py = unit(hash3(gx, gy, 0, seed ^ 0x55));
            let (ddx, ddy) = (dx as f32 + px - fx, dy as f32 + py - fy);
            best = best.min(ddx * ddx + ddy * ddy);
        }
    }
    1.0 - best.sqrt().min(1.0)
}

/// Rank-normalise one channel to a uniform 0..1 histogram, so a threshold `t` covers `1 - t` of the map.
fn rank_normalise(raw: &mut [[f32; 4]], c: usize) {
    let mut order: Vec<usize> = (0..raw.len()).collect();
    order.sort_by(|&a, &b| raw[a][c].total_cmp(&raw[b][c]));
    let last = (order.len() - 1) as f32;
    for (rank, &i) in order.iter().enumerate() {
        raw[i][c] = rank as f32 / last;
    }
}

/// The cloud weather map (clouds rebuild, 2026-12-12), RGBA8, tileable, one tile spans `WEATHER_TILE` yards in the
/// shader: r low cumulus coverage (cells of a few kilometres with size variety, inside a slow regional field so
/// one part of the sky is clear and another clouded), g cumulus type (0 low fair-weather heaps, 1 tall towers),
/// b the mid altocumulus field, a the high cirrus streaks (stretched along one axis). r, b, a are rank-normalised.
fn build_weather_map() -> Vec<u8> {
    let n = WEATHER_SIZE as usize;
    let mut raw = vec![[0.0f32; 4]; n * n];
    for y in 0..n {
        for x in 0..n {
            let (u, v) = ((x as f32 + 0.5) / n as f32, (y as f32 + 0.5) / n as f32);
            let region = 0.65 * perlin2(u, v, 3, 3, 21) + 0.35 * perlin2(u, v, 5, 5, 22);
            let cells = 0.55 * worley2(u, v, 9, 9, 23) + 0.30 * worley2(u, v, 18, 18, 24) + 0.15 * worley2(u, v, 36, 36, 25);
            let wob = 0.5 * perlin2(u, v, 12, 12, 26) + 0.25 * perlin2(u, v, 24, 24, 27);
            let cov = cells + 0.18 * wob + 0.42 * region;
            let typ = (0.5 + 0.6 * perlin2(u, v, 6, 6, 28) + 0.2 * perlin2(u, v, 13, 13, 29)).clamp(0.0, 1.0);
            let alto = 0.55 * worley2(u, v, 40, 40, 30) + 0.25 * perlin2(u, v, 20, 20, 31) + 0.55 * perlin2(u, v, 4, 4, 32);
            // Cirrus: long thin streaks along x, warped so they curve.
            let warp = 0.06 * perlin2(u, v, 3, 3, 33);
            let (cu, cv) = (u, (v + warp).rem_euclid(1.0));
            let cir = 0.55 * perlin2(cu, cv, 3, 28, 34) + 0.30 * perlin2(cu, cv, 6, 56, 35) + 0.65 * perlin2(u, v, 3, 3, 36);
            raw[y * n + x] = [cov, typ, alto, cir];
        }
    }
    for c in [0, 2, 3] {
        rank_normalise(&mut raw, c);
    }
    raw.iter().flat_map(|v| v.iter().map(|c| (c.clamp(0.0, 1.0) * 255.0 + 0.5) as u8)).collect()
}

/// The resolved-cloud image at `size`: a render target the dome material samples (filtered) and the
/// pass copies into its history. No CPU data: the GPU texture is created empty.
pub(crate) fn target_image(size: UVec2) -> Image {
    let mut image = Image::new_uninit(
        Extent3d {
            width: size.x.max(1),
            height: size.y.max(1),
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        MARCH_FORMAT,
        RenderAssetUsages::default(),
    );
    image.texture_descriptor.label = Some("cloud_march_resolved");
    image.texture_descriptor.usage = TextureUsages::TEXTURE_BINDING
        | TextureUsages::RENDER_ATTACHMENT
        | TextureUsages::COPY_SRC
        | TextureUsages::COPY_DST;
    image.sampler = ImageSampler::linear();
    image
}

/// What the render world needs from the main world each frame.
#[derive(Resource, Clone, Default, PartialEq, ExtractResource)]
#[extract_app(bevy::render::RenderApp)]
pub struct CloudMarchSettings {
    pub on: bool,
    /// The dome's cover term, `max(cloud cover, storm)`, quantized as `sync_cloud_weather` does.
    pub cover: f32,
    /// The lit-volume lane (clouds rebuild 2026-12-12; `LAB_CLOUDS_OLD=1` brings the old slab back): the light and
    /// sky colours it shades with, linear, from the zone's light for the hour. See [`v2_colours`].
    pub v2: [[f32; 4]; 7],
    /// The sky director's cloud actors for this frame ([`crate::sky_actors::build`]), empty unless the actor lane is on.
    pub actors: Vec<[f32; 4]>,
}

/// Which clouds draw: the sculpted cloud actors of the custom sky system (the default since 2026-12-13, owner approval);
/// `LAB_CLOUDS=old` (or `LAB_CLOUDS_OLD=1`) the slab before 2026-12-12; `LAB_CLOUDS=noise` the marched noise volume.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CloudMode {
    Old,
    Noise,
    Actors,
}

pub fn cloud_mode() -> CloudMode {
    static M: std::sync::OnceLock<CloudMode> = std::sync::OnceLock::new();
    *M.get_or_init(|| {
        if std::env::var("LAB_CLOUDS_OLD").is_ok_and(|v| !v.trim().is_empty() && v.trim() != "0") {
            return CloudMode::Old;
        }
        match std::env::var("LAB_CLOUDS").unwrap_or_default().trim() {
            "old" => CloudMode::Old,
            "noise" => CloudMode::Noise,
            _ => CloudMode::Actors,
        }
    })
}

/// On unless `LAB_CLOUDS_OLD=1`: the lit-volume cloud lane (a real ray march with light marching toward the sun).
pub fn clouds_v2_on() -> bool {
    cloud_mode() != CloudMode::Old
}

/// Lit-volume knobs, read once (`LAB_CLOUD2=sun,ambient,density,cover,powder,haze,ground,silver`).
fn v2_knobs() -> [f32; 8] {
    static K: std::sync::OnceLock<[f32; 8]> = std::sync::OnceLock::new();
    *K.get_or_init(|| {
        let mut k = [1.7, 0.85, 1.0, 0.0, 0.35, 1.0, 1.0, 1.0];
        if let Ok(v) = std::env::var("LAB_CLOUD2") {
            for (i, x) in v.split(',').take(8).enumerate() {
                k[i] = x.trim().parse().unwrap_or(k[i]);
            }
        }
        k
    })
}

fn lin(c: [f32; 3]) -> Vec3 {
    let f = |c: f32| if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) };
    Vec3::new(f(c[0]), f(c[1]), f(c[2]))
}

fn smooth(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The lit-volume lane's light, from the zone light for the hour (all linear):
/// 0 rgb light radiance on the clouds, w 1 (lane on); 1 xyz direction to the light (sun by day, the white moon at night),
/// w night 0..1; 2 rgb sky light from above, w storm 0..1; 3 rgb ground bounce, w the authored cloud density;
/// 4 rgb horizon haze, w aerial extinction per 1000 yd; 5 knobs x density, y coverage bias, z powder, w silver lining.
fn v2_colours(light: &crate::lighting::WowLighting, cover: f32, minute: f32) -> [[f32; 4]; 7] {
    let k = v2_knobs();
    let sun = light.celestial_dir.normalize_or_zero();
    let moon = light.moon_dir_white.normalize_or_zero();
    let sun_w = smooth(-0.07, 0.06, sun.y);
    let moon_w = (1.0 - smooth(-0.20, -0.07, sun.y)) * smooth(-0.04, 0.12, moon.y);
    let (dir, night) = if sun.y > -0.07 { (sun, 0.0f32) } else { (moon, 1.0f32) };
    let night = night.max(1.0 - smooth(-0.10, 0.10, sun.y));
    let diffuse = lin(light.diffuse);
    // A high sun lights the tops a near-neutral white (the zone's warm sun colour read as tan clouds, 2026-12-07); a low
    // sun keeps its colour, so dusk tops go gold and peach.
    let high = smooth(0.12, 0.55, sun.y);
    let grey = diffuse.dot(Vec3::new(0.2126, 0.7152, 0.0722));
    let sun_col = diffuse.lerp(Vec3::splat(grey) * Vec3::new(1.0, 0.97, 0.88), 0.65 * high);
    // At a low sun the light reaching the clouds is redder and dimmer than the scene's (it crosses more air).
    let low = 1.0 - smooth(0.0, 0.30, sun.y);
    // Golden hour (the references): lit tops go cream-peach and stay bright; only the colour shifts.
    let sun_col = sun_col.lerp(Vec3::splat(sun_col.max_element().max(0.5)) * Vec3::new(1.0, 0.80, 0.55), 0.55 * low);
    let moon_col = Vec3::new(0.55, 0.63, 0.85) * 0.30;
    // A low sun keeps its punch on the clouds (the golden references: lit tops 2-3x the shade), so it gains as the sky fill drops.
    let rad = (sun_col * sun_w * (1.0 + 0.6 * low) + moon_col * moon_w) * k[0] * (1.0 - 0.55 * cover);
    // Sky light from above: the upper sky stops, a third of the way to grey (a cloud's top sees the whole dome).
    let sky_up = lin(light.sky[1]) * 0.6 + lin(light.sky[2]) * 0.4;
    let sky_grey = Vec3::splat(sky_up.dot(Vec3::new(0.2126, 0.7152, 0.0722)));
    let amb = sky_up.lerp(sky_grey, 0.30) * k[1] * (1.0 - 0.35 * cover) * (1.0 - 0.40 * low * sun_w);
    // Ground bounce: the scene's ambient and sun on an olive ground.
    let ground = (lin(light.ambient) + diffuse * sun.y.max(0.0) * sun_w) * Vec3::new(0.28, 0.30, 0.20) * k[6];
    let haze = lin(light.sky[4]) * 0.55 + lin(light.fog_color) * 0.45;
    let ext = (1000.0 / 16000.0) * k[5] * (1.0 + 1.5 * cover); // per 1000 yd (the uniform is quantised)
    let storm = light.storm_bcc.max(cover);
    [
        [rad.x, rad.y, rad.z, if cloud_mode() == CloudMode::Actors { 2.0 } else { 1.0 }],
        [dir.x, dir.y, dir.z, night],
        [amb.x, amb.y, amb.z, storm],
        [ground.x, ground.y, ground.z, light.cloud_density],
        [haze.x, haze.y, haze.z, ext],
        [k[2], k[3], k[4], k[7]],
        // With the bank atlas, y separates morning from evening (the sun
        // has the same bearing at both), z retains solar elevation at moonrise.
        if BANKS.get().is_some() {
            [0.0, smooth(600.0, 840.0, minute), sun.y, 1.0]
        } else {
            detail_row()
        },
    ]
}

/// Turns the lane on and off from [`crate::sky::PaintedSky`] and keeps [`CLOUD_MARCH_IMAGE`] at
/// the world camera's viewport via [`cloud_size`] (1x1 while off, to free it).
fn sync_cloud_march(
    painted: Res<crate::sky::PaintedSky>,
    clock: Res<crate::lighting::GameClock>,
    light: Res<crate::lighting::WowLighting>,
    cameras: Query<(&Camera, &GlobalTransform), With<WorldCamera>>,
    time: Res<Time>,
    layer: Local<crate::sky_actors::CumulusLayer>,
    mut settings: ResMut<CloudMarchSettings>,
    mut images: ResMut<Assets<Image>>,
) {
    let q = |v: f32| wrathplus_assets::quantize(v, 256.0);
    let on = painted.enabled && painted.volume && painted.volume_lowres;
    let cover = q(painted.cloud_cover).max(q(light.storm_bcc));
    let v2 = if clouds_v2_on() {
        v2_colours(&light, cover, clock.minute_f).map(|r| r.map(|x| wrathplus_assets::quantize(x, 1024.0)))
    } else {
        [[0.0; 4]; 7]
    };
    // Use the same quantized blend as fs_march so night actors are ready
    // on the first frame of the transition.
    let banks_only = v2[6][3] > 0.5 && v2[1][3] <= 0.0;
    let want = cameras
        .iter()
        .find_map(|(camera, _)| camera.physical_viewport_size())
        .filter(|_| on)
        .map_or(UVec2::ONE, |size| cloud_size(size, banks_only));
    if images.get(&CLOUD_MARCH_IMAGE).map(Image::size) != Some(want) {
        // A UUID id always inserts. The dome material is touched on the asset event (`clouds`).
        let _ = images.insert(&CLOUD_MARCH_IMAGE, target_image(want));
    }
    let actors = match (on && !banks_only, cloud_mode(), cameras.iter().next()) {
        (true, CloudMode::Actors, Some((_, at))) => crate::sky_actors::build(at.translation(), time.elapsed_secs(), cover, &layer),
        _ => Vec::new(),
    };
    let next = CloudMarchSettings { on, cover, v2, actors };
    if v2 != settings.v2 && std::env::var_os("WOW_CLOUD_DUMP").is_some() {
        eprintln!("[cloud2] {v2:?} sky {:?} diffuse {:?} C {}", light.sky, light.diffuse, light.cloud_density);
    }
    *settings = next;
}

#[derive(Debug, Hash, PartialEq, Eq, Clone)]
pub struct CloudMarchLabel;

#[derive(Resource)]
struct CloudMarchPipelines {
    shader: Handle<Shader>,
    fullscreen: FullscreenShader,
    history_sampler: Sampler,
    /// The tileable cloud-shape volume and its repeating trilinear sampler (the march's bindings 4 and 5).
    noise_view: TextureView,
    noise_sampler: Sampler,
    /// The tileable 2D weather map (`build_weather_map`), bindings 6 and 7 of the march.
    weather_view: TextureView,
    /// Binding 8 holds the cloud atlas, a greyscale height map or a neutral fallback.
    detail_view: TextureView,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Stage {
    March,
    Resolve,
}

fn layout(stage: Stage) -> BindGroupLayoutDescriptor {
    let shared = (
        uniform_buffer::<ViewUniform>(true),
        uniform_buffer::<GpuLights>(true),
        uniform_buffer::<GlobalsUniform>(false),
        uniform_buffer_sized(false, std::num::NonZero::new(UNIFORM_BYTES)),
    );
    match stage {
        Stage::March => BindGroupLayoutDescriptor::new(
            "cloud_march_layout",
            &BindGroupLayoutEntries::sequential(
                ShaderStages::FRAGMENT,
                (
                    shared.0,
                    shared.1,
                    shared.2,
                    shared.3,
                    texture_3d(TextureSampleType::Float { filterable: true }),
                    sampler(SamplerBindingType::Filtering),
                    texture_2d(TextureSampleType::Float { filterable: true }),
                    uniform_buffer_sized(false, std::num::NonZero::new(ACTOR_BYTES)),
                    texture_2d(TextureSampleType::Float { filterable: true }),
                ),
            ),
        ),
        // Separate from the march's: the march writes `raw`, which the resolve reads.
        Stage::Resolve => BindGroupLayoutDescriptor::new(
            "cloud_march_resolve_layout",
            &BindGroupLayoutEntries::sequential(
                ShaderStages::FRAGMENT,
                (
                    shared.0,
                    shared.1,
                    shared.2,
                    shared.3,
                    texture_2d(TextureSampleType::Float { filterable: true }),
                    texture_2d(TextureSampleType::Float { filterable: true }),
                    sampler(SamplerBindingType::Filtering),
                ),
            ),
        ),
    }
}

impl SpecializedRenderPipeline for CloudMarchPipelines {
    type Key = Stage;

    fn specialize(&self, stage: Self::Key) -> RenderPipelineDescriptor {
        let mut defs: Vec<ShaderDefVal> = vec![
            ShaderDefVal::UInt("MAX_DIRECTIONAL_LIGHTS".into(), MAX_DIRECTIONAL_LIGHTS as u32),
            ShaderDefVal::UInt("MAX_CASCADES_PER_LIGHT".into(), MAX_CASCADES_PER_LIGHT as u32),
        ];
        let (label, entry) = match stage {
            Stage::March => {
                defs.push("MARCH".into());
                ("cloud_march", "fs_march")
            }
            Stage::Resolve => {
                defs.push("RESOLVE".into());
                ("cloud_march_resolve", "fs_resolve")
            }
        };
        RenderPipelineDescriptor {
            label: Some(label.into()),
            layout: vec![layout(stage)],
            vertex: self.fullscreen.to_vertex_state(),
            fragment: Some(FragmentState {
                shader: self.shader.clone(),
                shader_defs: defs,
                entry_point: Some(entry.into()),
                targets: vec![Some(ColorTargetState {
                    format: MARCH_FORMAT,
                    blend: None,
                    write_mask: ColorWrites::ALL,
                })],
            constants: Vec::new(),
            }),
            ..default()
        }
    }
}

// The two images share binding 8 with the optional actor height map. The
// application supplies its own art before the renderer starts.
static BANKS: std::sync::OnceLock<image::RgbaImage> = std::sync::OnceLock::new();

/// Install a near and a distant cloud layer. Keep the original actor path
/// when either image is missing, the dimensions differ or detail is requested.
pub fn register_cloud_banks(near: &[u8], far: &[u8]) {
    if cloud_mode() != CloudMode::Actors || detail_path().is_some() || std::env::var("LAB_CLOUD_BANKS").as_deref() == Ok("0") {
        return;
    }
    let (Ok(near), Ok(far)) = (image::load_from_memory(near), image::load_from_memory(far)) else {
        warn!("Could not decode cloud banks");
        return;
    };
    let atlas = near.into_rgba8();
    let far = far.into_rgba8();
    if atlas.dimensions() != far.dimensions() {
        warn!("Incompatible cloud bank sizes");
        return;
    }
    let (w, h) = atlas.dimensions();
    let mut data = atlas.into_raw();
    data.extend(far.into_raw());
    // Linear premultiplied colour avoids dark fringes during filtering.
    for pixel in data.chunks_exact_mut(4) {
        let alpha = pixel[3] as f32;
        for c in &mut pixel[..3] {
            *c = ((*c as f32 / 255.0).powf(2.2) * alpha).round() as u8;
        }
    }
    if let Some(atlas) = image::RgbaImage::from_raw(w, h * 2, data) {
        let _ = BANKS.set(atlas);
    }
}

/// `LAB_SKY_DETAIL=1` (the default tile, `assets/art/sky/cloud_billow_height.png` from the working folder) or a path: the
/// cloud surfaces sample a painted greyscale height tile for secondary billows and crease shadow. Shape only: colour
/// and light stay runtime. `LAB_SKY_DETAIL_SCALE` yards per tile (default 700), `LAB_SKY_DETAIL_STRENGTH` (default 1).
fn detail_path() -> Option<std::path::PathBuf> {
    match std::env::var("LAB_SKY_DETAIL").ok()?.trim() {
        "" | "0" => None,
        "1" => Some("assets/art/sky/cloud_billow_height.png".into()),
        p => Some(p.into()),
    }
}

fn detail_row() -> [f32; 4] {
    static ROW: std::sync::OnceLock<[f32; 4]> = std::sync::OnceLock::new();
    *ROW.get_or_init(|| {
        let f = |k: &str, d: f32| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
        let on = detail_path().is_some_and(|p| p.is_file());
        [if on { 1.0 } else { 0.0 }, f("LAB_SKY_DETAIL_SCALE", 700.0), f("LAB_SKY_DETAIL_STRENGTH", 1.0), 0.0]
    })
}

/// The detail tile as R8 with a full box-filtered mip chain (size a power of two), or a flat 4x4 grey.
fn load_detail() -> (u32, u32, Vec<u8>) {
    let flat = || (4, 1, vec![128u8; 16]);
    let Some(path) = detail_path() else { return flat() };
    let img = match image::open(&path) {
        Ok(i) => i.to_luma8(),
        Err(e) => {
            warn!("cloud detail tile {}: {e}", path.display());
            return flat();
        }
    };
    let size = img.width().min(img.height()).min(2048).next_power_of_two().min(2048);
    let img = image::imageops::resize(&img, size, size, image::imageops::FilterType::Triangle);
    let mut level: Vec<u8> = img.into_raw();
    let mut s = size as usize;
    let mut data = level.clone();
    let mut mips = 1;
    while s > 1 {
        let h = s / 2;
        let mut next = vec![0u8; h * h];
        for y in 0..h {
            for x in 0..h {
                let at = |xx: usize, yy: usize| level[yy * s + xx] as u32;
                next[y * h + x] = ((at(2 * x, 2 * y) + at(2 * x + 1, 2 * y) + at(2 * x, 2 * y + 1) + at(2 * x + 1, 2 * y + 1) + 2) / 4) as u8;
            }
        }
        data.extend_from_slice(&next);
        level = next;
        s = h;
        mips += 1;
    }
    info!("cloud detail tile {} ({size}px, {mips} mips)", path.display());
    (size, mips, data)
}

fn init_pipelines(
    mut commands: Commands,
    render_device: Res<RenderDevice>,
    render_queue: Res<RenderQueue>,
    fullscreen: Res<FullscreenShader>,
    asset_server: Res<AssetServer>,
) {
    let history_sampler = render_device.create_sampler(&SamplerDescriptor {
        label: Some("cloud_march_history"),
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        ..default()
    });
    let noise = render_device.create_texture_with_data(
        &render_queue,
        &TextureDescriptor {
            label: Some("cloud_shape_noise"),
            size: Extent3d { width: NOISE_SIZE, height: NOISE_SIZE, depth_or_array_layers: NOISE_SIZE },
            mip_level_count: NOISE_MIPS,
            sample_count: 1,
            dimension: TextureDimension::D3,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        },
        bevy::render::render_resource::TextureDataOrder::LayerMajor,
        &build_noise_volume(),
    );
    let noise_sampler = render_device.create_sampler(&SamplerDescriptor {
        label: Some("cloud_shape_noise"),
        address_mode_u: AddressMode::Repeat,
        address_mode_v: AddressMode::Repeat,
        address_mode_w: AddressMode::Repeat,
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        mipmap_filter: MipmapFilterMode::Linear,
        ..default()
    });
    let weather = render_device.create_texture_with_data(
        &render_queue,
        &TextureDescriptor {
            label: Some("cloud_weather"),
            size: Extent3d { width: WEATHER_SIZE, height: WEATHER_SIZE, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        },
        bevy::render::render_resource::TextureDataOrder::LayerMajor,
        &build_weather_map(),
    );
    let (width, height, detail_mips, format, detail_data) = if let Some(atlas) = BANKS.get() {
        let (width, height) = atlas.dimensions();
        let mut data = atlas.as_raw().clone();
        let mut level = atlas.clone();
        for _ in 1..5 {
            level = image::imageops::resize(&level, level.width() / 2, level.height() / 2, image::imageops::FilterType::Triangle);
            data.extend_from_slice(level.as_raw());
        }
        (width, height, 5, TextureFormat::Rgba8Unorm, data)
    } else {
        let (size, mips, data) = load_detail();
        (size, size, mips, TextureFormat::R8Unorm, data)
    };
    let detail = render_device.create_texture_with_data(
        &render_queue,
        &TextureDescriptor {
            label: Some("cloud_detail"),
            size: Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: detail_mips,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format,
            usage: TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        },
        bevy::render::render_resource::TextureDataOrder::MipMajor,
        &detail_data,
    );
    commands.insert_resource(CloudMarchPipelines {
        detail_view: detail.create_view(&TextureViewDescriptor::default()),
        weather_view: weather.create_view(&TextureViewDescriptor::default()),
        shader: asset_server.load("embedded://wrathplus_world/shaders/cloud_march.wesl"),
        fullscreen: fullscreen.clone(),
        history_sampler,
        noise_view: noise.create_view(&TextureViewDescriptor::default()),
        noise_sampler,
    });
}

/// One view's march target, history, parameter buffer and pipelines. Sized to the resolved image.
#[derive(Component)]
struct CloudMarchView {
    /// This frame's march.
    raw: CachedTexture,
    /// Last frame's resolved clouds: the resolved image, copied here after each resolve.
    history: Texture,
    history_view: TextureView,
    size: Extent3d,
    frame: u32,
    /// Last frame's `clip_from_world`; `None` until one frame has been resolved.
    prev_clip_from_world: Option<Mat4>,
    params: Buffer,
    /// The sky director's cloud actors ([`crate::sky_actors`]), rewritten every frame.
    actors: Buffer,
    march: CachedRenderPipelineId,
    resolve: CachedRenderPipelineId,
}

/// Dev tuning knobs for the cloud shape (`LAB_CLOUD_TUNE=a,b,c,d`, density, shadow, erosion, tower roughness; 1.2,2.2,1.6,1.4 when unset).
fn tune() -> [f32; 4] {
    static T: std::sync::OnceLock<[f32; 4]> = std::sync::OnceLock::new();
    *T.get_or_init(|| {
        let mut t = [1.2, 3.4, 1.6, 1.4];
        if let Ok(v) = std::env::var("LAB_CLOUD_TUNE") {
            for (i, x) in v.split(',').take(4).enumerate() {
                t[i] = x.trim().parse().unwrap_or(1.0);
            }
        }
        t
    })
}

/// Round 4 knobs (`LAB_CLOUD_TUNE2=freq,threshold_offset,base_darkness,edge`; 0.22,-0.04,0.70,0.10 when unset).
fn tune2() -> [f32; 4] {
    static T: std::sync::OnceLock<[f32; 4]> = std::sync::OnceLock::new();
    *T.get_or_init(|| {
        let mut t = [0.22, -0.04, 0.70, 0.10];
        if let Ok(v) = std::env::var("LAB_CLOUD_TUNE2") {
            for (i, x) in v.split(',').take(4).enumerate() {
                t[i] = x.trim().parse().unwrap_or(t[i]);
            }
        }
        t
    })
}

fn uniform(cover: f32, jitter: f32, blend: f32, prev_clip_from_world: Mat4, v2: &[[f32; 4]; 7]) -> [f32; UNIFORM_FLOATS] {
    let mut out = [0.0; UNIFORM_FLOATS];
    out[..4].copy_from_slice(&[cover.clamp(0.0, 1.0), jitter, blend, if crate::light2_on() { 1.0 } else { 0.0 }]);
    out[4..20].copy_from_slice(&prev_clip_from_world.to_cols_array());
    out[20..24].copy_from_slice(&tune());
    out[24..28].copy_from_slice(&tune2());
    out[28..56].copy_from_slice(v2.as_flattened());
    out
}

#[allow(clippy::too_many_arguments)]
fn prepare_views(
    mut commands: Commands,
    settings: Option<Res<CloudMarchSettings>>,
    images: Res<RenderAssets<GpuImage>>,
    mut texture_cache: ResMut<TextureCache>,
    render_device: Res<RenderDevice>,
    render_queue: Res<RenderQueue>,
    pipeline_cache: Res<PipelineCache>,
    pipelines: Res<CloudMarchPipelines>,
    mut specialized: ResMut<SpecializedRenderPipelines<CloudMarchPipelines>>,
    mut views: Query<(Entity, &ExtractedView, Option<&mut CloudMarchView>), With<WorldCamera>>,
) {
    let settings = settings.map(|s| s.clone()).unwrap_or_default();
    // The 1x1 placeholder means the main world has not sized the image yet.
    let target = images
        .get(&CLOUD_MARCH_IMAGE)
        .filter(|image| settings.on && image.texture_descriptor.size.width * image.texture_descriptor.size.height > 1);
    for (entity, view, existing) in &mut views {
        let Some(target) = target else {
            if existing.is_some() {
                commands.entity(entity).remove::<CloudMarchView>();
            }
            continue;
        };
        let size = target.texture_descriptor.size;
        let raw = texture_cache.get(
            &render_device,
            TextureDescriptor {
                label: Some("cloud_march_raw"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format: MARCH_FORMAT,
                usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
        );
        let clip_from_world = view.clip_from_view * Mat4::from(view.world_from_view.affine()).inverse();
        if let Some(mut state) = existing {
            if state.size == size {
                state.frame = state.frame.wrapping_add(1);
                // The golden ratio walks the step offset through 0..1 without repeating soon.
                let jitter = (state.frame as f32 * 0.618_034).fract();
                let (blend, before) = match state.prev_clip_from_world {
                    Some(before) => (TEMPORAL_BLEND, before),
                    None => (1.0, clip_from_world),
                };
                render_queue.write_buffer(
                    &state.params,
                    0,
                    bytemuck::cast_slice(&uniform(settings.cover, jitter, blend, before, &settings.v2)),
                );
                state.prev_clip_from_world = Some(clip_from_world);
                state.raw = raw;
                if !settings.actors.is_empty() {
                    render_queue.write_buffer(&state.actors, 0, bytemuck::cast_slice(&settings.actors));
                }
                continue;
            }
        }
        // First frame or a resize: no usable history, the new march stands alone.
        let params = render_device.create_buffer(&BufferDescriptor {
            label: Some("cloud_march_params"),
            size: UNIFORM_BYTES,
            usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        render_queue.write_buffer(
            &params,
            0,
            bytemuck::cast_slice(&uniform(settings.cover, 0.0, 1.0, clip_from_world, &settings.v2)),
        );
        let actors = render_device.create_buffer(&BufferDescriptor {
            label: Some("cloud_actors"),
            size: ACTOR_BYTES,
            usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        if !settings.actors.is_empty() {
            render_queue.write_buffer(&actors, 0, bytemuck::cast_slice(&settings.actors));
        }
        // Kept by this view, not the per-frame cache: last frame's clouds must still be there.
        let history = render_device.create_texture(&TextureDescriptor {
            label: Some("cloud_march_history"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: MARCH_FORMAT,
            usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let history_view = history.create_view(&TextureViewDescriptor::default());
        let mut stage = |stage| specialized.specialize(&pipeline_cache, &pipelines, stage);
        commands.entity(entity).insert(CloudMarchView {
            raw,
            history,
            history_view,
            size,
            frame: 0,
            // Set, so the next frame blends; this frame's blend of 1 ignores the history.
            prev_clip_from_world: Some(clip_from_world),
            params,
            actors,
            march: stage(Stage::March),
            resolve: stage(Stage::Resolve),
        });
    }
}

#[derive(Default)]
struct CloudMarchNode;

impl ViewPass for CloudMarchNode {
    type ViewQuery = (
        &'static ViewUniformOffset,
        &'static ViewLightsUniformOffset,
        &'static CloudMarchView,
    );

    fn run(
        render_context: &mut RenderContext<'_, '_>,
        _view_entity: Entity,
        (view_offset, lights_offset, state): QueryItem<'_, '_, Self::ViewQuery>,
        world: &World,
    ) -> Result<(), NodeRunError> {
        let pipelines = world.resource::<CloudMarchPipelines>();
        let pipeline_cache = world.resource::<PipelineCache>();
        let (Some(march), Some(resolve)) = (
            pipeline_cache.get_render_pipeline(state.march),
            pipeline_cache.get_render_pipeline(state.resolve),
        ) else {
            return Ok(()); // still compiling: the dome samples an empty image
        };
        let Some(target) = world.resource::<RenderAssets<GpuImage>>().get(&CLOUD_MARCH_IMAGE) else {
            return Ok(());
        };
        if target.texture_descriptor.size != state.size {
            return Ok(()); // resized this frame; the next prepare rebuilds the view's targets
        }
        let (Some(view_binding), Some(lights_binding), Some(globals_binding)) = (
            world.resource::<ViewUniforms>().uniforms.binding(),
            world.resource::<LightMeta>().view_gpu_lights.binding(),
            world.resource::<GlobalsBuffer>().buffer.binding(),
        ) else {
            return Ok(());
        };
        let render_device = render_context.render_device().clone();
        let diagnostics = render_context.diagnostic_recorder();
        let diagnostics = diagnostics.as_deref();
        let offsets = [view_offset.offset, lights_offset.offset];

        let march_bind = render_device.create_bind_group(
            "cloud_march",
            &pipeline_cache.get_bind_group_layout(&layout(Stage::March)),
            &BindGroupEntries::sequential((
                view_binding.clone(),
                lights_binding.clone(),
                globals_binding.clone(),
                state.params.as_entire_binding(),
                &pipelines.noise_view,
                &pipelines.noise_sampler,
                &pipelines.weather_view,
                state.actors.as_entire_binding(),
                &pipelines.detail_view,
            )),
        );
        // `LAB_CLOUD_REPEAT=N` (dev): draw the march N times, so its GPU cost shows as frame time when the frame is CPU-bound.
        static REPEAT: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
        let repeat = *REPEAT.get_or_init(|| std::env::var("LAB_CLOUD_REPEAT").ok().and_then(|v| v.parse().ok()).unwrap_or(1).max(1));
        for _ in 0..repeat {
            let mut pass = render_context
                .command_encoder()
                .begin_render_pass(&RenderPassDescriptor {
                    label: Some("cloud_march"),
                    color_attachments: &[Some(RenderPassColorAttachment {
                        view: &state.raw.default_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: Operations::default(),
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
            let span = diagnostics.pass_span(&mut pass, "cloud_march");
            pass.set_pipeline(march);
            pass.set_bind_group(0, &march_bind, &offsets);
            pass.draw(0..3, 0..1);
            span.end(&mut pass);
        }

        let resolve_bind = render_device.create_bind_group(
            "cloud_march_resolve",
            &pipeline_cache.get_bind_group_layout(&layout(Stage::Resolve)),
            &BindGroupEntries::sequential((
                view_binding,
                lights_binding,
                globals_binding,
                state.params.as_entire_binding(),
                &state.raw.default_view,
                &state.history_view,
                &pipelines.history_sampler,
            )),
        );
        {
            let mut pass = render_context
                .command_encoder()
                .begin_render_pass(&RenderPassDescriptor {
                    label: Some("cloud_march_resolve"),
                    color_attachments: &[Some(RenderPassColorAttachment {
                        view: &target.texture_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: Operations::default(),
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
            let span = diagnostics.pass_span(&mut pass, "cloud_march_resolve");
            pass.set_pipeline(resolve);
            pass.set_bind_group(0, &resolve_bind, &offsets);
            pass.draw(0..3, 0..1);
            span.end(&mut pass);
        }
        // The material keeps sampling the one image; the next frame's history is a copy of it.
        render_context.command_encoder().copy_texture_to_texture(
            target.texture.as_image_copy(),
            state.history.as_image_copy(),
            state.size,
        );
        Ok(())
    }
}

pub struct CloudMarchPlugin;

impl Plugin for CloudMarchPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<CloudMarchSettings>()
            .add_plugins(ExtractResourcePlugin::<CloudMarchSettings>::default())
            .add_systems(
                Update,
                sync_cloud_march.in_set(crate::lighting::LightingConsumeSet),
            );
        let Some(render_app) = app.get_sub_app_mut(RenderApp) else {
            return;
        };
        render_app
            .init_resource::<SpecializedRenderPipelines<CloudMarchPipelines>>()
            .add_systems(RenderStartup, init_pipelines)
            .add_systems(Render, prepare_views.in_set(RenderSystems::PrepareResources))
            .add_systems(
                Core3d,
                // After the prepasses, before the main pass draws the dome: the dome samples this
                // frame's clouds.
                view_pass::<CloudMarchNode>
                    .after(Core3dSystems::Prepass)
                    .before(Core3dSystems::MainPass),
            );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_uniform_matches_the_shader_struct() {
        assert_eq!(uniform(0.0, 0.0, 1.0, Mat4::IDENTITY, &[[0.0; 4]; 7]).len() as u64 * 4, UNIFORM_BYTES);
    }
}
