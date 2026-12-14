//! Window glass on placed glTF buildings: reflective, never emissive (user rule 2026-12-03: light only from real sources).
//!
//! Art convention (no code needed): a `<stem>.glass.png` beside `<stem>.glb` (or `<stem>.glass<N>.png` for glTF material N when
//! the file has several textures) is a mask in the base colour's UV space, white = window glass; a material whose name starts with
//! `window` is glass all over. Once the mask and the base colour have loaded, the glass pixels get a dark sky-tinted base (the
//! unseen interior behind) and a smooth metallic surface, so the world's sun, moon and ambient reflect in them with Fresnel and a
//! glint: the same lighting every other model gets, no emissive. `WOW_GLASS=0` turns it off. Make masks with `tools/glow_mask.py`.

use std::collections::HashSet;

use bevy::asset::RenderAssetUsages;
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat, TextureViewDescriptor, TextureViewDimension};
use wrathplus_world::lighting::WowLighting;
use wrathplus_world::view::WorldCamera;

/// Pane colour in the raw (gamma) values the lit model path multiplies: a dark sky blue, the specular colour of the metal.
const PANE: [f32; 3] = [0.42, 0.55, 0.72];
/// How much of the atlas colour (frame, mullions under the blurred mask) survives at full mask.
const KEEP: f32 = 0.10;
const ROUGH: f32 = 0.22;

#[derive(Resource, Default)]
pub(crate) struct GlassPending {
    queued: HashSet<AssetId<StandardMaterial>>,
    todo: Vec<(Handle<StandardMaterial>, Handle<Image>)>,
}

/// `WOW_BUILDING_LIGHT=old` restores the pre-2026-12-04 building light exactly (A/B): per-house random glow factor, mirror-metal opaque
/// panes, and the glb's own always-on KHR room lights. Default: real glass, lights only from managed interior sources (interior.rs).
pub(crate) fn building_light_old() -> bool {
    static OLD: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OLD.get_or_init(|| std::env::var("WOW_BUILDING_LIGHT").as_deref() == Ok("old"))
}

pub(crate) fn enabled() -> bool {
    std::env::var("WOW_GLASS").as_deref() != Ok("0")
}

pub(super) fn is_glass_name(name: &str) -> bool {
    name.to_ascii_lowercase().starts_with("window")
}

/// The glass mask beside a `custom://` glb for this material handle, if the file exists.
pub(super) fn mask_for(h: &Handle<StandardMaterial>, assets: &AssetServer) -> Option<Handle<Image>> {
    let path = h.path()?;
    if !path.source().to_string().contains("custom") {
        return None;
    }
    let n: String = path.label()?.strip_prefix("Material")?.chars().take_while(char::is_ascii_digit).collect();
    let stem = path.path().with_extension("").to_string_lossy().into_owned();
    let root = super::custom_root()?;
    [format!("{stem}.glass{n}.png"), format!("{stem}.glass.png")]
        .into_iter()
        .find(|f| root.join(f).is_file())
        .map(|f| assets.load(format!("custom://{f}")))
}

/// A material that is glass all over (named `window*`): real glass. Premultiplied alpha, so the pane's specular (sky and
/// surroundings by Fresnel: weak face-on, strong at grazing angles) is added in full while the room behind shows through
/// the faint tint; a low-frequency normal map gives the slight unevenness of old leaded panes. No emissive.
pub(super) fn whole(m: &mut StandardMaterial, kit: &mut GlassKit, images: &mut Assets<Image>) {
    if building_light_old() {
        m.base_color = Color::srgb(PANE[0], PANE[1], PANE[2]);
        m.base_color_texture = None;
        m.metallic = 1.0;
        m.perceptual_roughness = ROUGH;
        return;
    }
    // Premultiplied colour = the pane's own body (a faint green-blue haze); alpha = how much of the room it hides.
    // The diamond lattice texture carries it: opaque dark lead lines over a tinted pane whose opacity varies a little diamond to diamond.
    m.base_color = Color::WHITE;
    m.base_color_texture = Some(kit.lattice(images));
    m.uv_transform = bevy::math::Affine2::from_scale(Vec2::new(3.0, 4.0));
    m.alpha_mode = AlphaMode::Premultiplied;
    m.metallic = 0.0;
    // Reflectance and roughness come from the tuning file (`[glass]`), applied here and re-applied live by `retune`.
    let g = crate::tuning::GlassTuning::default();
    m.reflectance = g.reflectance;
    // WOW_GLASS_ROUGH overrides (A/B). 0.35 was tried 2026-12-06 against the yellow strip on dusk/night windows and refuted
    // (build-2050-db-1): the strip is not a pane reflection, so the pane stays at 0.05.
    m.perceptual_roughness = rough_env().unwrap_or(g.roughness);
    m.double_sided = true;
    m.cull_mode = None;
    m.normal_map_texture = None; // the bumpy normal map shaded the pane's two triangles differently (tangent handedness): unevenness comes from the per-diamond opacity
    m.metallic_roughness_texture = None;
    m.emissive = LinearRgba::BLACK;
    m.emissive_texture = None;
}

fn rough_env() -> Option<f32> {
    std::env::var("WOW_GLASS_ROUGH").ok().and_then(|v| v.parse().ok())
}

/// Live tuning: when `[glass]` changes (and once after panes first exist), set every pane material's reflectance and
/// roughness. A pane is a material carrying the shared lattice texture.
pub(super) fn retune(
    tuning: Option<Res<crate::tuning::WorldTuning>>,
    kit: Res<GlassKit>,
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    mut applied: Local<Option<(crate::tuning::GlassTuning, usize)>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    // Twice a second is live enough, and the scan over every material stays off the frame.
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 0.5;
    let Some(lattice) = kit.lattice.as_ref() else { return };
    let g = crate::tuning::WorldTuning::get(&tuning).glass;
    let panes: Vec<_> = materials.iter().filter(|(_, m)| m.base_color_texture.as_ref() == Some(lattice)).map(|(id, _)| id).collect();
    if *applied == Some((g, panes.len())) {
        return;
    }
    *applied = Some((g, panes.len()));
    let rough = rough_env().unwrap_or(g.roughness).clamp(0.02, 1.0);
    for id in panes {
        if let Some(mut m) = materials.get_mut(id) {
            m.reflectance = g.reflectance.clamp(0.0, 1.0);
            m.perceptual_roughness = rough;
        }
    }
}

/// The shared bumpy-glass normal map (built once).
#[derive(Resource, Default)]
pub(crate) struct GlassKit {
    normal: Option<Handle<Image>>,
    lattice: Option<Handle<Image>>,
}

impl GlassKit {
    /// Leaded diamond lattice, premultiplied: a 128 px tile of 2 x 2 diamonds (tiled by `uv_transform`). Lead = opaque dark, pane = faint
    /// blue-green tint at 0.40-0.58 opacity, a little different per diamond (hand-blown panes).
    fn lattice(&mut self, images: &mut Assets<Image>) -> Handle<Image> {
        self.lattice
            .get_or_insert_with(|| {
                const N: usize = 128;
                let mut d = Vec::with_capacity(N * N * 4);
                for j in 0..N {
                    for i in 0..N {
                        let (u, v) = (i as f32 / N as f32, j as f32 / N as f32);
                        // diamond lattice: lines along u+v = k/2 and u-v = k/2 (period 0.5 = one diamond cell)
                        let dist = |t: f32| {
                            let f = (t * 2.0).rem_euclid(1.0);
                            (f.min(1.0 - f)) / 2.0
                        };
                        let line = dist(u + v).min(dist(u - v));
                        let lead = 1.0 - ((line - 0.012) / 0.012).clamp(0.0, 1.0);
                        // per-diamond variation: cell id of the diamond containing the texel
                        let (cu, cv) = (((u + v) * 2.0).floor() as i32, ((u - v) * 2.0).floor() as i32);
                        let hsh = (((cu * 73 + cv * 151) as f32 * 12.9898).sin() * 43758.547).fract().abs();
                        let a = 0.42 + 0.08 * hsh;
                        let tint = [0.020 + 0.01 * hsh, 0.036, 0.040 - 0.008 * hsh];
                        let glass = tint.map(|t| t * a);
                        let lead_rgb = [0.030, 0.026, 0.024];
                        let px = [0, 1, 2].map(|c| glass[c] * (1.0 - lead) + lead_rgb[c] * lead);
                        let al = a * (1.0 - lead) + lead;
                        d.extend(px.map(|x| (x.clamp(0.0, 1.0) * 255.0) as u8));
                        d.push((al.clamp(0.0, 1.0) * 255.0) as u8);
                    }
                }
                let mut img = Image::new(Extent3d { width: N as u32, height: N as u32, depth_or_array_layers: 1 }, TextureDimension::D2, d, TextureFormat::Rgba8Unorm, RenderAssetUsages::default());
                img.sampler = bevy::image::ImageSampler::Descriptor(bevy::image::ImageSamplerDescriptor {
                    address_mode_u: bevy::image::ImageAddressMode::Repeat,
                    address_mode_v: bevy::image::ImageAddressMode::Repeat,
                    mag_filter: bevy::image::ImageFilterMode::Linear,
                    min_filter: bevy::image::ImageFilterMode::Linear,
                    mipmap_filter: bevy::image::ImageFilterMode::Linear,
                    ..default()
                });
                images.add(img)
            })
            .clone()
    }

    fn normal(&mut self, images: &mut Assets<Image>) -> Handle<Image> {
        self.normal
            .get_or_insert_with(|| {
                const N: usize = 64;
                // sum of a few sines in x and y with window-sized period, wrapped so the tile repeats; slope -> normal
                let h = |x: f32, y: f32| {
                    let t = std::f32::consts::TAU;
                    (x * t * 1.0 + 0.7).sin() * 0.5 + (y * t * 1.0 + 2.1).sin() * 0.5 + (x * t * 3.0 + y * t * 2.0).sin() * 0.25 + (x * t * 2.0 - y * t * 3.0 + 1.3).sin() * 0.25
                };
                let mut d = Vec::with_capacity(N * N * 4);
                for j in 0..N {
                    for i in 0..N {
                        let (x, y) = (i as f32 / N as f32, j as f32 / N as f32);
                        let e = 1.0 / N as f32;
                        let (dx, dy) = ((h(x + e, y) - h(x - e, y)) / (2.0 * e), (h(x, y + e) - h(x, y - e)) / (2.0 * e));
                        let n = Vec3::new(-dx * 0.012, -dy * 0.012, 1.0).normalize();
                        d.extend([n.x, n.y, n.z].map(|v| ((v * 0.5 + 0.5) * 255.0) as u8));
                        d.push(255);
                    }
                }
                let mut img = Image::new(Extent3d { width: N as u32, height: N as u32, depth_or_array_layers: 1 }, TextureDimension::D2, d, TextureFormat::Rgba8Unorm, RenderAssetUsages::default());
                img.sampler = bevy::image::ImageSampler::Descriptor(bevy::image::ImageSamplerDescriptor {
                    address_mode_u: bevy::image::ImageAddressMode::Repeat,
                    address_mode_v: bevy::image::ImageAddressMode::Repeat,
                    ..default()
                });
                images.add(img)
            })
            .clone()
    }
}

impl GlassPending {
    pub(super) fn queue(&mut self, h: &Handle<StandardMaterial>, mask: Handle<Image>) {
        if self.queued.insert(h.id()) {
            self.todo.push((h.clone(), mask));
        }
    }
}

/// Once mask and base colour are loaded: darken and tint the glass pixels, and give the material a roughness/metal map that is
/// smooth metal there and matte elsewhere.
pub(super) fn bake_glass(mut p: ResMut<GlassPending>, mut materials: ResMut<Assets<StandardMaterial>>, mut images: ResMut<Assets<Image>>) {
    if p.todo.is_empty() {
        return;
    }
    let todo = std::mem::take(&mut p.todo);
    for (h, mask) in todo {
        let Some(base_h) = materials.get(&h).map(|m| m.base_color_texture.clone()) else { continue };
        let Some(base_h) = base_h else { continue };
        if images.get(&mask).is_none() || images.get(&base_h).is_none() {
            p.todo.push((h, mask)); // still streaming
            continue;
        }
        let (mw, mh, mdata) = {
            let m = images.get(&mask).unwrap();
            let Some(d) = m.data.clone() else { continue };
            (m.width() as usize, m.height() as usize, d)
        };
        if mdata.len() != mw * mh * 4 {
            continue;
        }
        let (w, hh) = {
            let b = images.get(&base_h).unwrap();
            (b.width() as usize, b.height() as usize)
        };
        let at = |x: usize, y: usize| mdata[((y * mh / hh) * mw + x * mw / w) * 4] as f32 / 255.0;
        let mut mr = vec![0u8; w * hh * 4];
        {
            let Some(mut b) = images.get_mut(&base_h) else { continue };
            let Some(d) = b.data.as_mut() else { continue };
            if d.len() != w * hh * 4 {
                continue;
            }
            for y in 0..hh {
                for x in 0..w {
                    let a = at(x, y);
                    let i = (y * w + x) * 4;
                    for c in 0..3 {
                        let v = d[i + c] as f32 / 255.0;
                        let g = if building_light_old() { PANE[c] * 0.5 + v * KEEP } else { PANE[c] * 0.07 + v * KEEP };
                        d[i + c] = ((v + (g - v) * a).clamp(0.0, 1.0) * 255.0) as u8;
                    }
                    // glTF: G = roughness, B = metallic
                    mr[i] = 255;
                    mr[i + 1] = (255.0 + (ROUGH * 255.0 - 255.0) * a) as u8;
                    mr[i + 2] = if building_light_old() { (a * 255.0) as u8 } else { 0 }; // new: dielectric glass (Fresnel, not a face-on mirror)
                    mr[i + 3] = 255;
                }
            }
        }
        let img = Image::new(
            Extent3d { width: w as u32, height: hh as u32, depth_or_array_layers: 1 },
            TextureDimension::D2,
            mr,
            TextureFormat::Rgba8Unorm,
            RenderAssetUsages::default(),
        );
        let ih = images.add(img);
        if let Some(mut m) = materials.get_mut(&h) {
            m.metallic_roughness_texture = Some(ih);
            m.metallic = if building_light_old() { 1.0 } else { 0.0 };
            m.reflectance = if building_light_old() { m.reflectance } else { 0.5 };
            m.perceptual_roughness = 1.0;
        }
    }
}

/// Cube size of the sky environment map the glass reflects (tiny: a smooth gradient).
const ENV_SIZE: u32 = 16;
/// Radiance units to Bevy's cd/m2 at the default exposure (one unit is about 998 lux, as the model sun).
const ENV_UNITS: f32 = 998.0;

/// The sky colour along `dir` (Bevy world, y up): the Light.dbc stops zenith to horizon (as the lake's mirror), a warm glow
/// round the sun, and a dark horizon-tinted ground below the horizon. Raw gamma values, stored in an sRGB cube.
fn sky_dir(sky: &[[f32; 3]; 5], sun: Vec3, dir: Vec3) -> [f32; 3] {
    let h = dir.y.max(0.0);
    let m = |a: [f32; 3], b: [f32; 3], t: f32| [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t.clamp(0.0, 1.0));
    let hor = m(sky[4], sky[3], 0.35);
    let mut c = m(hor, sky[2], 1.0 - (-h * 7.0).exp());
    c = m(c, sky[0], ((h - 0.55) / 0.45).clamp(0.0, 1.0));
    if dir.y < 0.0 {
        c = c.map(|v| v * (0.35 + 0.65 * (1.0 + dir.y * 6.0).clamp(0.0, 1.0)));
    }
    let glow = dir.dot(sun).max(0.0).powf(48.0) * 0.7;
    [0, 1, 2].map(|i| c[i] + ([1.0, 0.8, 0.5][i] - c[i]) * glow)
}

/// Face (0..6: +X -X +Y -Y +Z -Z) texel direction for u, v in -1..1.
fn face_dir(f: usize, u: f32, v: f32) -> Vec3 {
    match f {
        0 => Vec3::new(1.0, -v, -u),
        1 => Vec3::new(-1.0, -v, u),
        2 => Vec3::new(u, 1.0, v),
        3 => Vec3::new(u, -1.0, -v),
        4 => Vec3::new(u, -v, 1.0),
        _ => Vec3::new(-u, -v, -1.0),
    }
    .normalize()
}

fn cube(data: Vec<u8>) -> Image {
    cube_fmt(data, TextureFormat::Rgba8UnormSrgb)
}

/// f32 to IEEE half bits (values here are finite and non-negative).
fn half(v: f32) -> u16 {
    let v = v.clamp(0.0, 65000.0);
    if v < 6.2e-5 {
        return 0;
    }
    let b = v.to_bits();
    let e = ((b >> 23) & 0xff) as i32 - 127 + 15;
    ((e as u32) << 10 | ((b >> 13) & 0x3ff)) as u16
}

fn cube_fmt(data: Vec<u8>, format: TextureFormat) -> Image {
    let mut img = Image::new(
        Extent3d { width: ENV_SIZE, height: ENV_SIZE, depth_or_array_layers: 6 },
        TextureDimension::D2,
        data,
        format,
        RenderAssetUsages::default(),
    );
    img.texture_view_descriptor = Some(TextureViewDescriptor { dimension: Some(TextureViewDimension::Cube), ..default() });
    img
}

/// A sky environment map on the world camera so glass (smooth metal) mirrors the real sky by reflection vector instead of a flat
/// ambient. Specular only: the diffuse cube is black, so matte models are untouched. `WOW_GLASS_ENV=0` turns it off (A/B).
pub(super) fn sky_env(
    mut commands: Commands,
    light: Option<Res<WowLighting>>,
    hemi: Res<super::HemiAmbient>,
    cam: Query<(Entity, Option<&bevy::light::EnvironmentMapLight>), With<WorldCamera>>,
    mut images: ResMut<Assets<Image>>,
    mut state: Local<Option<(Handle<Image>, Handle<Image>, u64)>>,
    mut last_hemi: Local<Option<super::HemiAmbient>>,
) {
    if !enabled() || std::env::var("WOW_GLASS_ENV").as_deref() == Ok("0") {
        return;
    }
    let (Some(l), Some((e, has))) = (light, cam.iter().next()) else { return };
    let q = |v: f32| (v * 64.0).round() as i64;
    let key = l.sky.iter().flatten().map(|v| q(*v)).chain([q(l.celestial_dir.x), q(l.celestial_dir.y), q(l.celestial_dir.z)]).fold(0u64, |a, v| a.wrapping_mul(1099511628211) ^ v as u64);
    if state.is_none() {
        let spec = images.add(cube(vec![0; (ENV_SIZE * ENV_SIZE * 6 * 4) as usize]));
        let diff = images.add(cube_fmt(vec![0; (ENV_SIZE * ENV_SIZE * 6 * 8) as usize], TextureFormat::Rgba16Float));
        *state = Some((spec, diff, u64::MAX));
    }
    let (spec, diff, last) = state.as_mut().unwrap();
    if *last != key {
        *last = key;
        let sun = l.celestial_dir.try_normalize().unwrap_or(Vec3::Y);
        let mut data = Vec::with_capacity((ENV_SIZE * ENV_SIZE * 6 * 4) as usize);
        for f in 0..6 {
            for j in 0..ENV_SIZE {
                for i in 0..ENV_SIZE {
                    let (u, v) = ((i as f32 + 0.5) / ENV_SIZE as f32 * 2.0 - 1.0, (j as f32 + 0.5) / ENV_SIZE as f32 * 2.0 - 1.0);
                    let c = sky_dir(&l.sky, sun, face_dir(f, u, v));
                    data.extend([c[0], c[1], c[2]].map(|x| (x.clamp(0.0, 1.0) * 255.0) as u8));
                    data.push(255);
                }
            }
        }
        if let Some(mut img) = images.get_mut(&*spec) {
            img.data = Some(data);
        }
    }
    // The diffuse cube carries the hemisphere ambient (`HemiAmbient`): sampled by the surface normal, so it is written
    // as the finished light per direction, not as a sky picture.
    if *last_hemi != Some(*hemi) {
        *last_hemi = Some(*hemi);
        let mut data = Vec::with_capacity((ENV_SIZE * ENV_SIZE * 6 * 8) as usize);
        for f in 0..6 {
            for j in 0..ENV_SIZE {
                for i in 0..ENV_SIZE {
                    let (u, v) = ((i as f32 + 0.5) / ENV_SIZE as f32 * 2.0 - 1.0, (j as f32 + 0.5) / ENV_SIZE as f32 * 2.0 - 1.0);
                    let n = face_dir(f, u, v);
                    let (wu, wd) = (n.y.max(0.0), (-n.y).max(0.0));
                    let ws = n.dot(hemi.sun).max(0.0) * (1.0 - n.y.abs());
                    for c in 0..3 {
                        let e = (hemi.up[c] * wu + hemi.down[c] * wd + hemi.side[c] * ws) / ENV_UNITS;
                        data.extend(half(e).to_le_bytes());
                    }
                    data.extend(half(1.0).to_le_bytes());
                }
            }
        }
        if let Some(mut img) = images.get_mut(&*diff) {
            img.data = Some(data);
        }
    }
    if has.is_none() {
        commands.entity(e).insert(bevy::light::EnvironmentMapLight { diffuse_map: diff.clone(), specular_map: spec.clone(), intensity: ENV_UNITS, ..default() });
    }
}

#[cfg(test)]
mod env_tests {
    use super::*;
    #[test]
    fn sky_is_bluer_overhead_and_dark_below() {
        let sky = [[0.2, 0.3, 0.8], [0.3, 0.4, 0.8], [0.5, 0.6, 0.9], [0.8, 0.8, 0.9], [0.9, 0.85, 0.8]];
        let up = sky_dir(&sky, Vec3::X, Vec3::Y);
        let down = sky_dir(&sky, Vec3::X, Vec3::NEG_Y);
        assert!(up[2] > up[0] && down[0] < 0.4);
        assert!((face_dir(2, 0.0, 0.0) - Vec3::Y).length() < 1e-5);
    }
}
