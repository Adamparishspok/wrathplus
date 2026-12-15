//! Rock props drawn with the terrain's own rock and moss tiles, so they blend with the ground they sit on.
//!
//! A layout prop with `terrain_rock: true` ([`TerrainRock`] on its root) has every mesh's material swapped, once its scene is
//! ready, for the one shared [`TerrainRockMaterial`]: the standard PBR material plus `terrain_rock.wesl`'s fragment stage, which
//! samples the cliff rock tile triplanar in world space (the grain never stretches on a steep face and runs on across touching
//! rocks) and lays the moss tile over the up-facing parts. Sun, ambient, shadows and fog are the stock ones.
//!
//! The tiles are the terrain's: `$WOW_GROUND_MATERIALS/{cliff_rock,moss}/{albedo,normal}.png` (see `wrathplus-assets`
//! `ground_pbr`). Missing folder or file: one warning, and flagged props keep their own material.

use std::path::PathBuf;

use bevy::asset::RenderAssetUsages;
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::pbr::{ExtendedMaterial, MaterialExtension};
use bevy::prelude::*;
use bevy::render::render_resource::{AsBindGroup, Extent3d, TextureDimension, TextureFormat};
use bevy::shader::ShaderRef;

use crate::tuning::TerrainRockTuning;

/// On a prop root whose meshes take the terrain's rock look (the layout's `terrain_rock` flag).
#[derive(Component)]
pub(crate) struct TerrainRock;

pub(crate) type TerrainRockMaterial = ExtendedMaterial<StandardMaterial, TerrainRockExt>;

/// The four tiles and the look parameters (`params`: x tile size in world units, y moss start, z moss full, w moss strength).
#[derive(Asset, AsBindGroup, TypePath, Clone)]
pub(crate) struct TerrainRockExt {
    #[texture(100)]
    #[sampler(101)]
    pub rock_albedo: Option<Handle<Image>>,
    #[texture(102)]
    #[sampler(103)]
    pub rock_normal: Option<Handle<Image>>,
    #[texture(104)]
    #[sampler(105)]
    pub moss_albedo: Option<Handle<Image>>,
    #[texture(106)]
    #[sampler(107)]
    pub moss_normal: Option<Handle<Image>>,
    #[uniform(108)]
    pub params: Vec4,
    /// The world's ambient and sun colour and the sun's travel direction (`WowLighting`), written each frame by `retune`.
    #[uniform(109)]
    pub ambient: Vec4,
    #[uniform(110)]
    pub diffuse: Vec4,
    #[uniform(111)]
    pub sun_travel: Vec4,
}

pub(super) fn params_of(t: &TerrainRockTuning) -> Vec4 {
    Vec4::new(t.tile.max(0.1), t.moss_start, t.moss_full.max(t.moss_start + 0.01), t.moss.max(0.0))
}

impl MaterialExtension for TerrainRockExt {
    fn fragment_shader() -> ShaderRef {
        "embedded://wrathplus_app_world/terrain_rock.wesl".into()
    }
}

/// The shared material, built on the first flagged prop; `tried` keeps a missing tile set to one warning.
#[derive(Resource, Default)]
pub(crate) struct TerrainRockKit {
    tried: bool,
    material: Option<Handle<TerrainRockMaterial>>,
}

impl TerrainRockKit {
    /// The shared material, loading the tiles the first time. None when the tiles are unavailable.
    pub(super) fn material(
        &mut self,
        images: &mut Assets<Image>,
        mats: &mut Assets<TerrainRockMaterial>,
        tuning: &TerrainRockTuning,
        lit: bool,
    ) -> Option<Handle<TerrainRockMaterial>> {
        if !self.tried {
            self.tried = true;
            match load_tiles(images) {
                Ok([ra, rn, ma, mn]) => {
                    let base = StandardMaterial {
                        base_color: Color::WHITE,
                        perceptual_roughness: 0.9,
                        metallic: 0.0,
                        reflectance: 0.2,
                        unlit: !lit,
                        ..default()
                    };
                    let extension = TerrainRockExt {
                        rock_albedo: Some(ra),
                        rock_normal: Some(rn),
                        moss_albedo: Some(ma),
                        moss_normal: Some(mn),
                        params: params_of(tuning),
                        ambient: Vec4::splat(0.5),
                        diffuse: Vec4::splat(0.5),
                        sun_travel: Vec4::new(0.0, -1.0, 0.0, 0.0),
                    };
                    self.material = Some(mats.add(TerrainRockMaterial { base, extension }));
                }
                Err(why) => warn!("terrain_rock: {why}; flagged props keep their own material"),
            }
        }
        self.material.clone()
    }
}

fn load_tiles(images: &mut Assets<Image>) -> Result<[Handle<Image>; 4], String> {
    let root = std::env::var_os("WOW_GROUND_MATERIALS").map(PathBuf::from).ok_or("WOW_GROUND_MATERIALS unset")?;
    let mut one = |dir: &str, file: &str| -> Result<Handle<Image>, String> {
        let path = root.join(dir).join(file);
        let src = image::open(&path).map_err(|e| format!("{}: {e}", path.display()))?.to_rgba8();
        Ok(images.add(tile_image(&src)))
    };
    // Albedo stays raw (Unorm), as every other prop's base colour does (see `make_unlit`); normal maps are linear data.
    Ok([one("cliff_rock", "albedo.png")?, one("cliff_rock", "normal.png")?, one("moss", "albedo.png")?, one("moss", "normal.png")?])
}

/// A repeat-addressed Rgba8Unorm image with a full mip chain (box-ish filter via `imageops::resize`).
fn tile_image(src: &image::RgbaImage) -> Image {
    let (w, h) = src.dimensions();
    let mut data = src.as_raw().clone();
    let (mut cw, mut ch, mut levels) = (w, h, 1u32);
    while cw > 1 || ch > 1 {
        cw = (cw / 2).max(1);
        ch = (ch / 2).max(1);
        let level = image::imageops::resize(src, cw, ch, image::imageops::FilterType::Triangle);
        data.extend_from_slice(level.as_raw());
        levels += 1;
    }
    let mut img = Image::new(
        Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8Unorm,
        RenderAssetUsages::RENDER_WORLD,
    );
    img.texture_descriptor.mip_level_count = levels;
    img.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: ImageAddressMode::Repeat,
        address_mode_v: ImageAddressMode::Repeat,
        address_mode_w: ImageAddressMode::Repeat,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Linear,
        anisotropy_clamp: 8,
        ..default()
    });
    img
}

/// Live tuning and light: write `[terrain_rock]` and the world's ambient, sun colour and sun direction into the
/// shared material when any of them changes.
pub(super) fn retune(
    tuning: Option<Res<crate::tuning::WorldTuning>>,
    lighting: Option<Res<wrathplus_world::lighting::WowLighting>>,
    kit: Res<TerrainRockKit>,
    mut applied: Local<Option<[Vec4; 4]>>,
    mut mats: ResMut<Assets<TerrainRockMaterial>>,
) {
    let Some(h) = kit.material.as_ref() else { return };
    let t = crate::tuning::WorldTuning::get(&tuning).terrain_rock;
    let (amb, dif, dir) = lighting.map_or(([0.5; 3], [0.5; 3], Vec3::NEG_Y), |l| (l.ambient, l.diffuse, l.sun_dir));
    let dir = dir.try_normalize().unwrap_or(Vec3::NEG_Y);
    // `LAB_ROCK_FILL` (default on, `=0` off): the sun_travel `.w` lane tells the shader to light faces turned from a low sun with the
    // sky fill and a little ground bounce, so a rock's far side at dusk is shaded, not black (PS21 lake dusk).
    static FILL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let fill = if *FILL.get_or_init(|| std::env::var("LAB_ROCK_FILL").as_deref() != Ok("0")) { 1.0 } else { 0.0 };
    // `ambient.w` = 1 on the linear HDR frame: the shader decodes its gamma result at the exit, as the terrain does.
    let lin = if wrathplus_world::modern_lighting::linear_frame() { 1.0 } else { 0.0 };
    let want = [params_of(&t), Vec3::from(amb).extend(lin), Vec3::from(dif).extend(0.0), dir.extend(fill)];
    if *applied == Some(want) {
        return;
    }
    if let Some(mut m) = mats.get_mut(h) {
        m.extension.params = want[0];
        m.extension.ambient = want[1];
        m.extension.diffuse = want[2];
        m.extension.sun_travel = want[3];
        *applied = Some(want);
    }
}

/// Live `[terrain]`: the steep re-projection's slopes, written into every terrain material when the values change
/// (materials made later read them at creation, `ground_pbr::steep`).
pub(super) fn retune_terrain(
    tuning: Option<Res<crate::tuning::WorldTuning>>,
    mut applied: Local<Option<[f32; 3]>>,
    mut mats: ResMut<Assets<wrathplus_assets::materials::TerrainMaterial>>,
) {
    let want = crate::tuning::WorldTuning::get(&tuning).terrain.packed();
    if *applied == Some(want) {
        return;
    }
    wrathplus_assets::ground_pbr::set_steep(want);
    let ids: Vec<_> = mats.ids().collect();
    for id in ids {
        if let Some(mut m) = mats.get_mut(id) {
            m.extension.tune2.y = want[0];
            m.extension.tune2.z = want[1];
            m.extension.tune2.w = want[2];
        }
    }
    *applied = Some(want);
}
