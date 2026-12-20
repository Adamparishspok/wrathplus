//! Ground ripple rings and softened rain streaks (LAB_RAIN_FX=0 restores the stock streaks).
//! Terrain owns the wet surface. An unlit fill here would mask Bevy's light and reflections.

use bevy::asset::RenderAssetUsages;
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};

use avian3d::prelude::SpatialQuery;

use crate::particles::buffer::EffectVertex;
use crate::view::WorldCamera;

use super::{Precip, PrecipAssets};

pub(super) fn knob() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("LAB_RAIN_FX").is_ok_and(|v| v == "0"))
}

/// Stable 0..1 hash of (seed, salt).
pub(super) fn hf(seed: u32, salt: u32) -> f32 {
    let mut x = seed ^ salt.wrapping_mul(0x9E37_79B1);
    x ^= x >> 16;
    x = x.wrapping_mul(0x85EB_CA6B);
    x ^= x >> 13;
    x = x.wrapping_mul(0xC2B2_AE35);
    x ^= x >> 16;
    (x >> 8) as f32 / 16_777_216.0
}

#[derive(Resource)]
pub(super) struct FxAssets {
    pub(super) ring: Handle<Image>,
    /// The raindrop texture pulled toward its grey-128 neutral; None until the original loads.
    pub(super) streak_soft: Option<Handle<Image>>,
}

#[derive(Clone, Copy)]
pub(super) struct Puddle {
    pub(super) pos: Vec3,
    pub(super) rx: f32,
    pub(super) rz: f32,
    pub(super) seed: u32,
}

#[derive(Resource, Default)]
pub(super) struct Puddles {
    pub(super) list: Vec<Puddle>,
    centre: Option<Vec3>,
}

fn rgba(size: u32, f: impl Fn(f32, f32) -> [f32; 4]) -> Image {
    let mut data = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let u = (x as f32 + 0.5) / size as f32 * 2.0 - 1.0;
            let v = (y as f32 + 0.5) / size as f32 * 2.0 - 1.0;
            data.extend(f(u, v).map(|c| (c.clamp(0.0, 1.0) * 255.0) as u8));
        }
    }
    Image::new(
        Extent3d { width: size, height: size, depth_or_array_layers: 1 },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::default(),
    )
}

fn smooth(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn ring_image() -> Image {
    rgba(64, |u, v| {
        let r = u.hypot(v);
        let a = smooth(0.68, 0.86, r) * (1.0 - smooth(0.86, 0.98, r));
        [1.0, 1.0, 1.0, a]
    })
}

/// Creates the ring texture once, and the softened streak once the original has loaded.
pub(super) fn fx_assets(
    mut commands: Commands,
    mut images: ResMut<Assets<Image>>,
    assets: Option<Res<PrecipAssets>>,
    fx: Option<ResMut<FxAssets>>,
) {
    let Some(mut fx) = fx else {
        commands.insert_resource(FxAssets {
            ring: images.add(ring_image()),
            streak_soft: None,
        });
        return;
    };
    let (Some(assets), None) = (assets, &fx.streak_soft) else { return };
    let Some(src) = images.get(&assets.streak) else { return };
    let mut img = src.clone();
    if img.texture_descriptor.format == TextureFormat::Rgba8UnormSrgb
        || img.texture_descriptor.format == TextureFormat::Rgba8Unorm
    {
        if let Some(d) = img.data.as_mut() {
            // Contrast to 0.30 of the original around neutral grey (was 0.45): lower alpha, same neutral.
            for px in d.chunks_exact_mut(4) {
                for c in &mut px[..3] {
                    *c = (128.0 + (*c as f32 - 128.0) * 0.30) as u8;
                }
            }
        }
        fx.streak_soft = Some(images.add(img));
    } else {
        warn!("LAB_RAIN_FX: streak texture format {:?} not softened", img.texture_descriptor.format);
        fx.streak_soft = Some(assets.streak.clone());
    }
}

const CELL: f32 = 5.0;
const RANGE: i32 = 9;

/// Re-pick puddles when the camera has moved 8 yd: hashed cells, kept only on flat ground.
pub(super) fn update_puddles(
    mut puddles: ResMut<Puddles>,
    precip: Option<Res<Precip>>,
    indoors: Res<super::WeatherIndoors>,
    cam: Query<&GlobalTransform, With<WorldCamera>>,
    spatial: SpatialQuery,
) {
    // Dry and interior frames draw no rings. Re-sample the ground on return to rain,
    // even if the camera hasn't left its cell since the last shower.
    if indoors.0 || precip.as_deref().is_none_or(|p| p.rain.drops.is_empty()) {
        if puddles.centre.is_some() {
            puddles.centre = None;
            puddles.list.clear();
        }
        return;
    }
    let Ok(cam) = cam.single() else { return };
    let c = cam.translation();
    if puddles.centre.is_some_and(|p| p.distance(c) < 8.0) {
        return;
    }
    puddles.centre = Some(c);
    let filter = crate::collision::WorldCollision::body_filter();
    let ground = |x: f32, z: f32| {
        spatial
            .cast_ray(Vec3::new(x, c.y + 25.0, z), Dir3::NEG_Y, 80.0, true, &filter)
            .map(|h| c.y + 25.0 - h.distance)
    };
    let (ci, cj) = ((c.x / CELL).floor() as i32, (c.z / CELL).floor() as i32);
    let mut list = std::mem::take(&mut puddles.list);
    list.clear();
    for i in ci - RANGE..=ci + RANGE {
        for j in cj - RANGE..=cj + RANGE {
            let seed = (i.wrapping_mul(73_856_093) ^ j.wrapping_mul(19_349_663)) as u32;
            if hf(seed, 1) > 0.16 {
                continue;
            }
            let x = (i as f32 + 0.15 + 0.7 * hf(seed, 2)) * CELL;
            let z = (j as f32 + 0.15 + 0.7 * hf(seed, 3)) * CELL;
            let (rx, rz) = (0.8 + 0.9 * hf(seed, 4), 0.6 + 0.7 * hf(seed, 5));
            let r = rx.max(rz) * 0.85;
            let Some(y0) = ground(x, z) else { continue };
            let hs = [ground(x + r, z), ground(x - r, z), ground(x, z + r), ground(x, z - r)];
            // Flat spots only: the ring of probes within 7 cm of the centre (a hollow's floor).
            if hs.iter().any(|h| h.is_none_or(|h| (h - y0).abs() > 0.07)) {
                continue;
            }
            let y = hs.iter().flatten().fold(y0, |a, &b| a.max(b));
            list.push(Puddle {
                pos: Vec3::new(x, y + 0.05, z),
                rx,
                rz,
                seed,
            });
        }
    }
    puddles.list = list;
}

fn ring_quad(out: &mut Vec<EffectVertex>, p: Vec3, radius: f32, color: [f32; 4]) {
    for (s, t) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
        out.push(EffectVertex {
            pos: (p + Vec3::new(s, 0.0, t) * radius).to_array(),
            uv: [(s + 1.0) * 0.5, (t + 1.0) * 0.5],
            color,
        });
    }
}

/// Draw just the impacts on flat ground, leaving the surface visible between rings.
pub(super) fn push_ripples(
    puddles: &Puddles,
    wet: f32,
    cam: Vec3,
    sky: [f32; 3],
    now: f32,
    rip: &mut Vec<EffectVertex>,
) {
    if wet <= 0.0 {
        return;
    }
    let sky = Vec3::from(sky) * 1.25;
    for p in &puddles.list {
        let dist = cam.distance(p.pos);
        if !(2.5..45.0).contains(&dist) {
            continue;
        }
        let fade = wet * (1.0 - smooth(30.0, 45.0, dist));
        // Three staggered rings per puddle, each in a hashed spot; they fade as they widen.
        let rmax = 0.45 * p.rx.min(p.rz);
        for n in 0..3u32 {
            let t = now * 1.3 + hf(p.seed, 10 + n);
            let (cycle, ph) = (t.floor() as u32, t.fract());
            let off = Vec3::new(hf(p.seed ^ cycle, 20 + n) - 0.5, 0.0, hf(p.seed ^ cycle, 30 + n) - 0.5)
                * 1.1 * Vec3::new(p.rx, 0.0, p.rz);
            let rad = (0.08 + ph * 0.92) * rmax;
            let a = fade * (1.0 - ph) * 0.55;
            let col = [sky.x, sky.y, sky.z, a];
            ring_quad(rip, p.pos + off + Vec3::Y * 0.01, rad, col);
        }
    }
}

pub(super) fn wetness(precip: &Precip) -> f32 {
    (precip.rain.drops.len() as f32 / 600.0).min(1.0)
}
