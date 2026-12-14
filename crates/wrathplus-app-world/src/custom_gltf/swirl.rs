//! Swirling portal glass on placed glTF props: violet, emissive by day and night, turning and pulsing.
//!
//! Art convention (no code needed): a material whose name contains `swirl` (any case) is a whole swirl
//! island (the texture's inscribed disc turns about the UV centre), or a `<stem>.swirl.png` beside
//! `<stem>.glb` (or `<stem>.swirl<N>.png` for glTF material N) marks the swirl pixels of the base colour
//! texture (white = swirl; make it with `tools/swirl_mask.py`). `custom://` props only.
//!
//! `StandardMaterial` has one UV transform for every map, so rotating it would turn the stone too. Instead
//! the swirl pixels are copied into their own emissive image and re-sampled each tick about the mask's
//! centroid (~15 Hz, only within [`NEAR`] yd of the camera), with a slow brightness pulse. One soft violet
//! point light per prop, nearest [`MAX_LIGHTS`] within [`LIGHT_CULL`] yd.
//!
//! Switch (env): `WOW_PORTAL_SWIRL=0` turns it all off; `WOW_PORTAL_SWIRL_STRENGTH` (emissive multiplier,
//! default 2.5), `WOW_PORTAL_SWIRL_LIGHT` (point light lumens, default 12000, 0 = no light).
//! shortcut: nearest-neighbour resample, so the turning swirl is slightly crisp; fine at portal size.

use bevy::asset::RenderAssetUsages;
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use wrathplus_world::view::WorldCamera;

const NEAR: f32 = 90.0;
const LIGHT_CULL: f32 = 60.0;
const MAX_LIGHTS: usize = 4;
const LIGHT_RANGE: f32 = 6.0;
const TURN: f32 = 0.45; // rad/s
const VIOLET: [f32; 3] = [0.62, 0.35, 1.0];

#[derive(Resource, Clone, Copy)]
pub(crate) struct SwirlParams {
    pub enabled: bool,
    /// Set only by `WOW_PORTAL_SWIRL_STRENGTH`; otherwise the tuning file's `[swirl] strength`.
    strength: Option<f32>,
    light: f32,
}

impl SwirlParams {
    pub(crate) fn from_env() -> Self {
        let f = |k: &str, d: f32| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
        Self {
            enabled: std::env::var("WOW_PORTAL_SWIRL").as_deref() != Ok("0"),
            strength: std::env::var("WOW_PORTAL_SWIRL_STRENGTH").ok().and_then(|v| v.parse().ok()),
            light: f("WOW_PORTAL_SWIRL_LIGHT", 12_000.0).max(0.0),
        }
    }
}

/// The turning pixels of one material: source copy, mask weights and where they sit.
struct Built {
    w: usize,
    h: usize,
    src: Vec<[u8; 3]>,
    weight: Vec<u8>,
    px: Vec<u32>,
    c: (f32, f32),
    mean: [f32; 3],
    out: Handle<Image>,
}

struct Swirl {
    mat: AssetId<StandardMaterial>,
    base: Handle<Image>,
    mask: Option<Handle<Image>>, // None: the whole material is the swirl
    built: Option<Built>,
    failed: bool,
}

#[derive(Resource, Default)]
pub(crate) struct SwirlSet(Vec<Swirl>);

/// On a scene root with a swirl material; its point light exists only while near.
#[derive(Component, Default)]
pub(super) struct SwirlProp {
    pub meshes: Vec<Entity>,
    light: Option<Entity>,
    center: Option<Vec3>, // root-local
    born: f32,
}

impl SwirlProp {
    pub(super) fn new(meshes: Vec<Entity>) -> Self {
        Self { meshes, ..default() }
    }
}

/// The `<stem>.swirl.png` mask beside a `custom://` glb for this material handle, if the file exists.
fn mask_for(h: &Handle<StandardMaterial>, assets: &AssetServer) -> Option<Handle<Image>> {
    let path = h.path()?;
    if !path.source().to_string().contains("custom") {
        return None;
    }
    let n: String = path.label()?.strip_prefix("Material")?.chars().take_while(char::is_ascii_digit).collect();
    let stem = path.path().with_extension("").to_string_lossy().into_owned();
    let root = super::custom_root()?;
    [format!("{stem}.swirl{n}.png"), format!("{stem}.swirl.png")]
        .into_iter()
        .find(|f| root.join(f).is_file())
        .map(|f| assets.load(format!("custom://{f}")))
}

/// Claim a material for the swirl (by name or mask); true when it is one. Blanks its emissive until built.
pub(super) fn claim(
    set: &mut SwirlSet,
    h: &Handle<StandardMaterial>,
    m: &mut StandardMaterial,
    name: Option<&str>,
    assets: &AssetServer,
) -> bool {
    if set.0.iter().any(|s| s.mat == h.id()) {
        return true;
    }
    let by_name = name.is_some_and(|n| n.to_ascii_lowercase().contains("swirl"));
    let mask = if by_name { None } else { mask_for(h, assets) };
    let Some(base) = m.base_color_texture.clone() else { return false };
    if !by_name && mask.is_none() {
        return false;
    }
    if by_name {
        m.alpha_mode = AlphaMode::Add; // the orb's black rim fades out
    }
    m.emissive = LinearRgba::BLACK;
    m.emissive_texture = None;
    set.0.push(Swirl { mat: h.id(), base, mask, built: None, failed: false });
    true
}

fn build(s: &Swirl, images: &Assets<Image>) -> Option<Option<Built>> {
    // Outer None: not loaded yet; Some(None): unusable.
    let base = images.get(&s.base)?;
    let (w, h) = (base.width() as usize, base.height() as usize);
    let mask = match &s.mask {
        Some(m) => Some(images.get(m)?),
        None => None,
    };
    let (Some(bd), true) = (base.data.as_ref(), base.texture_descriptor.format.block_copy_size(None) == Some(4)) else {
        return Some(None);
    };
    let md = match mask {
        Some(m) => {
            if (m.width() as usize, m.height() as usize) != (w, h) || m.data.as_ref().is_none_or(|d| d.len() != w * h * 4) {
                return Some(None);
            }
            m.data.as_deref()
        }
        None => None,
    };
    let mut weight = vec![0u8; w * h];
    let (mut sx, mut sy, mut n) = (0.0f64, 0.0f64, 0.0f64);
    let mut px = Vec::new();
    for y in 0..h {
        for x in 0..w {
            let v = match md {
                Some(d) => d[(y * w + x) * 4],
                None => {
                    // the inscribed disc, feathered over its outer 10 %
                    let r = ((x as f32 + 0.5 - w as f32 / 2.0).hypot(y as f32 + 0.5 - h as f32 / 2.0)) / (w.min(h) as f32 / 2.0);
                    (((1.0 - r) / 0.1).clamp(0.0, 1.0) * 255.0) as u8
                }
            };
            if v > 8 {
                weight[y * w + x] = v;
                px.push((y * w + x) as u32);
                sx += x as f64;
                sy += y as f64;
                n += 1.0;
            }
        }
    }
    if px.is_empty() {
        return Some(None);
    }
    let src: Vec<[u8; 3]> = bd.chunks_exact(4).map(|c| [c[0], c[1], c[2]]).collect();
    let mut mean = [0.0f32; 3];
    for &i in &px {
        for k in 0..3 {
            mean[k] += src[i as usize][k] as f32;
        }
    }
    mean = mean.map(|v| v / px.len() as f32);
    Some(Some(Built {
        w,
        h,
        src,
        weight,
        px,
        c: ((sx / n) as f32, (sy / n) as f32),
        mean,
        out: Handle::default(),
    }))
}

/// Paint the swirl pixels at turn angle `a` (rotated source samples, mean colour past the mask edge).
fn paint(b: &Built, a: f32, out: &mut [u8]) {
    let (s, c) = a.sin_cos();
    for &i in &b.px {
        let (x, y) = ((i as usize % b.w) as f32 - b.c.0, (i as usize / b.w) as f32 - b.c.1);
        let (u, v) = (b.c.0 + c * x + s * y, b.c.1 - s * x + c * y);
        let j = (u.round() as isize, v.round() as isize);
        let col = if j.0 >= 0 && j.1 >= 0 && (j.0 as usize) < b.w && (j.1 as usize) < b.h && b.weight[j.1 as usize * b.w + j.0 as usize] > 100 {
            let p = b.src[j.1 as usize * b.w + j.0 as usize];
            [p[0] as f32, p[1] as f32, p[2] as f32]
        } else {
            b.mean
        };
        let k = b.weight[i as usize] as f32 / 255.0;
        let o = i as usize * 4;
        out[o] = (col[0] * k) as u8;
        out[o + 1] = (col[1] * k) as u8;
        out[o + 2] = (col[2] * k) as u8;
        out[o + 3] = 255;
    }
}

pub(super) fn tend_swirl(
    mut commands: Commands,
    time: Res<Time>,
    params: Res<SwirlParams>,
    tuning: Option<Res<crate::tuning::WorldTuning>>,
    mut set: ResMut<SwirlSet>,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    meshes: Res<Assets<Mesh>>,
    camera: Query<&GlobalTransform, With<WorldCamera>>,
    mut props: Query<(Entity, &mut SwirlProp)>,
    globals: Query<&GlobalTransform>,
    parts: Query<&Mesh3d>,
    mut lights: Query<&mut PointLight>,
    mut tick: Local<f32>,
    mut last_paint: Local<f32>,
) {
    let t = time.elapsed_secs();
    let st = crate::tuning::WorldTuning::get(&tuning).swirl;
    let strength = params.strength.unwrap_or(st.strength);
    let w = st.white.clamp(0.0, 1.0);
    let glow = LinearRgba::new(VIOLET[0] + (1.0 - VIOLET[0]) * w, VIOLET[1] + (1.0 - VIOLET[1]) * w, VIOLET[2] + (1.0 - VIOLET[2]) * w, 0.0);
    // Load: build each swirl's emissive image once its pictures are in.
    for s in set.0.iter_mut().filter(|s| s.built.is_none() && !s.failed) {
        match build(s, &images) {
            None => {}
            Some(None) => {
                warn!("swirl: {:?} has no usable mask, left alone", s.mat);
                s.failed = true;
            }
            Some(Some(mut b)) => {
                let mut data = vec![0u8; b.w * b.h * 4];
                paint(&b, 0.0, &mut data);
                b.out = images.add(Image::new(
                    Extent3d { width: b.w as u32, height: b.h as u32, depth_or_array_layers: 1 },
                    TextureDimension::D2,
                    data,
                    TextureFormat::Rgba8Unorm,
                    RenderAssetUsages::default(),
                ));
                if let Some(mut m) = materials.get_mut(s.mat) {
                    m.emissive_texture = Some(b.out.clone());
                    m.emissive = glow * strength;
                }
                info!("swirl: {:?} {} px turning", s.mat, b.px.len());
                s.built = Some(b);
            }
        }
    }
    let Ok(cam) = camera.single() else { return };
    let eye = cam.translation();
    let near = props.iter().any(|(e, _)| globals.get(e).is_ok_and(|g| g.translation().distance(eye) < NEAR));
    // Pulse (every frame, cheap) and turn (15 Hz, only near a swirl).
    let pulse = 1.0 + 0.22 * (t * 1.9).sin() + 0.08 * (t * 4.3).sin();
    for s in &set.0 {
        let Some(b) = &s.built else { continue };
        if let Some(mut m) = materials.get_mut(s.mat) {
            m.emissive = glow * (strength * pulse);
        }
        if near && t - *last_paint > 1.0 / 15.0 {
            if let Some(d) = images.get_mut(&b.out).and_then(|i| i.into_inner().data.as_mut()) {
                paint(b, t * TURN, d);
            }
        }
    }
    if near && t - *last_paint > 1.0 / 15.0 {
        *last_paint = t;
    }
    *tick += time.delta_secs();
    if *tick < 0.5 || params.light <= 0.0 {
        return;
    }
    *tick = 0.0;
    // Light centre: mean of the vertices whose UV lands on the swirl, once, root-local.
    let mut order: Vec<(f32, Entity)> = Vec::new();
    for (e, mut p) in &mut props {
        if p.born == 0.0 {
            p.born = t;
        }
        let Ok(root) = globals.get(e) else { continue };
        if p.center.is_none() && t - p.born > 1.0 {
            p.center = centre(&p, root, &set, &parts, &meshes, &globals, &images);
        }
        if let Some(c) = p.center {
            order.push((root.transform_point(c).distance(eye), e));
        }
    }
    order.sort_by(|a, b| a.0.total_cmp(&b.0));
    let keep: Vec<Entity> = order.iter().take(MAX_LIGHTS).filter(|o| o.0 < LIGHT_CULL).map(|o| o.1).collect();
    for (e, mut p) in &mut props {
        match (keep.contains(&e), p.light, p.center) {
            (true, None, Some(c)) => {
                let id = commands
                    .spawn((
                        PointLight {
                            intensity: params.light,
                            color: Color::linear_rgb(0.55, 0.35, 1.0),
                            range: LIGHT_RANGE,
                            shadow_maps_enabled: false,
                            ..default()
                        },
                        Transform::from_translation(c),
                    ))
                    .id();
                commands.entity(e).add_child(id);
                p.light = Some(id);
            }
            (true, Some(id), _) => {
                if let Ok(mut l) = lights.get_mut(id) {
                    l.intensity = params.light * (0.85 + 0.15 * (t * 1.9).sin());
                }
            }
            (false, Some(id), _) => {
                commands.entity(id).despawn();
                p.light = None;
            }
            _ => {}
        }
    }
}

/// Root-local mean of the vertices on the swirl (mask > half), or the mesh bounds' centre for a whole-material swirl.
fn centre(
    p: &SwirlProp,
    root: &GlobalTransform,
    set: &SwirlSet,
    parts: &Query<&Mesh3d>,
    meshes: &Assets<Mesh>,
    globals: &Query<&GlobalTransform>,
    _images: &Assets<Image>,
) -> Option<Vec3> {
    use bevy::mesh::VertexAttributeValues as V;
    let inv = root.affine().inverse();
    let (mut sum, mut n) = (Vec3::ZERO, 0.0);
    for e in &p.meshes {
        let (Ok(m), Ok(gt)) = (parts.get(*e), globals.get(*e)) else { continue };
        let Some(mesh) = meshes.get(&m.0) else { continue };
        let (Some(V::Float32x3(pos)), Some(V::Float32x2(uv))) =
            (mesh.attribute(Mesh::ATTRIBUTE_POSITION), mesh.attribute(Mesh::ATTRIBUTE_UV_0))
        else {
            continue;
        };
        for (q, t) in pos.iter().zip(uv) {
            if on_swirl(set, t) {
                sum += inv.transform_point3(gt.transform_point(Vec3::from_array(*q)));
                n += 1.0;
            }
        }
    }
    (n > 0.0).then(|| sum / n)
}

fn on_swirl(set: &SwirlSet, uv: &[f32; 2]) -> bool {
    set.0.iter().filter_map(|s| s.built.as_ref()).any(|b| {
        let (x, y) = ((uv[0].rem_euclid(1.0) * (b.w - 1) as f32) as usize, (uv[1].rem_euclid(1.0) * (b.h - 1) as f32) as usize);
        b.weight[y * b.w + x] > 128
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turning_keeps_the_mask_and_only_its_pixels() {
        let (w, h) = (8, 8);
        let weight: Vec<u8> = (0..w * h).map(|i| if (2..6).contains(&(i % w)) && (2..6).contains(&(i / w)) { 255 } else { 0 }).collect();
        let px: Vec<u32> = (0..(w * h) as u32).filter(|i| weight[*i as usize] > 0).collect();
        let b = Built { w, h, src: vec![[200, 10, 250]; w * h], weight, px, c: (3.5, 3.5), mean: [200.0, 10.0, 250.0], out: Handle::default() };
        let mut out = vec![0u8; w * h * 4];
        paint(&b, 0.7, &mut out);
        assert_eq!(&out[(3 * w + 3) * 4..(3 * w + 3) * 4 + 4], &[200, 10, 250, 255]);
        assert_eq!(out[0], 0);
    }
}
