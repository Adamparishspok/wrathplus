//! Ground PBR maps for terrain layers: normal, occlusion, roughness and height from the lab's
//! material folders (`<dir>/<name>/{normal,orm}.png` + `material.json`), matched to a tile's layers
//! by the BLP name in `material.json` (`"blp": "Tileset\\Lab\\LabRock.blp"`).
//!
//! `$WOW_GROUND_MATERIALS` names the folder holding the material directories; unset, nothing
//! matches and terrain draws as it always did. `WOW_NO_PBR_GROUND=1` also turns the whole lane off
//! (the A/B lever). `$WOW_PBR_TEX` (default 512, power of two) is the edge of the map array; the
//! sources are 1024.
//!
//! A tile's `pbr_array` is a `2d_array` of 2 slices per ground layer, so array layer `2i` and
//! `2i + 1` belong to ground layer `i` (same index as `layer_array`):
//!   slice 0  R = normal.x, G = normal.y (tangent space, OpenGL +Y), B = height, A = 1
//!   slice 1  R = occlusion, G = roughness, B = 1 when the layer has maps (0 flat), A = 1
//! Unmatched layers and the fallback layer 0 hold flat values and a 0 flag.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use bevy::asset::RenderAssetUsages;
use bevy::image::{Image, ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::render::render_resource::{
    Extent3d, TextureDataOrder, TextureDimension, TextureFormat, TextureViewDescriptor,
    TextureViewDimension,
};

/// `WOW_NO_PBR_GROUND=1`: the old colour-only ground, exactly.
pub(crate) fn disabled() -> bool {
    static OFF: OnceLock<bool> = OnceLock::new();
    *OFF.get_or_init(|| std::env::var("WOW_NO_PBR_GROUND").as_deref() == Ok("1"))
}

fn map_size() -> u32 {
    static SIZE: OnceLock<u32> = OnceLock::new();
    *SIZE.get_or_init(|| {
        std::env::var("WOW_PBR_TEX")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .filter(|v| v.is_power_of_two())
            .map_or(512, |v| v.clamp(64, 2048))
    })
}

fn mip_count() -> u32 {
    map_size().ilog2() + 1
}

/// One material's two slices as full mip chains (level 0 first), RGBA8.
pub(crate) struct PbrMaterial {
    slice0: Vec<u8>,
    slice1: Vec<u8>,
}

fn normalize_key(path: &str) -> String {
    path.replace('/', "\\").to_ascii_lowercase()
}

/// The quoted `"blp"` value of a `material.json`, JSON-unescaped.
fn blp_of(json: &str) -> Option<String> {
    let at = json.find("\"blp\"")?;
    let rest = &json[at + 5..];
    let q0 = rest.find('"')? + 1;
    let tail = &rest[q0..];
    let mut out = String::new();
    let mut chars = tail.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => out.push(chars.next()?),
            c => out.push(c),
        }
    }
    None
}

/// Normalised BLP path -> material folder.
fn catalog() -> &'static HashMap<String, PathBuf> {
    static CAT: OnceLock<HashMap<String, PathBuf>> = OnceLock::new();
    CAT.get_or_init(|| {
        let mut map = HashMap::new();
        if disabled() {
            return map;
        }
        let Some(root) = std::env::var_os("WOW_GROUND_MATERIALS").map(PathBuf::from) else {
            bevy::log::info!("ground_pbr: WOW_GROUND_MATERIALS unset, colour-only ground");
            return map;
        };
        let Ok(rd) = std::fs::read_dir(&root) else {
            return map;
        };
        for e in rd.flatten() {
            let dir = e.path();
            let Ok(json) = std::fs::read_to_string(dir.join("material.json")) else {
                continue;
            };
            if !dir.join("normal.png").is_file() || !dir.join("orm.png").is_file() {
                continue;
            }
            if let Some(blp) = blp_of(&json) {
                map.insert(normalize_key(&blp), dir);
            }
        }
        bevy::log::info!("ground_pbr: {} materials from {}", map.len(), root.display());
        map
    })
}

/// The material for a tile layer's normalised BLP path, built once and shared by every tile.
pub(crate) fn material_for(key: &str) -> Option<Arc<PbrMaterial>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<Arc<PbrMaterial>>>>> = OnceLock::new();
    let dir = catalog().get(&normalize_key(key))?.clone();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(hit) = cache.lock().ok()?.get(key) {
        return hit.clone();
    }
    let built = build_material(&dir).map(Arc::new);
    cache.lock().ok()?.insert(key.to_string(), built.clone());
    built
}

fn build_material(dir: &std::path::Path) -> Option<PbrMaterial> {
    let normal = image::open(dir.join("normal.png")).ok()?.to_rgba8();
    let orm = image::open(dir.join("orm.png")).ok()?.to_rgba8();
    if normal.dimensions() != orm.dimensions() {
        return None;
    }
    // Repack the channels at full resolution, then mip.
    let (w, h) = normal.dimensions();
    let mut s0 = image::RgbaImage::new(w, h);
    let mut s1 = image::RgbaImage::new(w, h);
    for (x, y, p) in normal.enumerate_pixels() {
        let o = orm.get_pixel(x, y);
        s0.put_pixel(x, y, image::Rgba([p[0], p[1], o[3], 255]));
        s1.put_pixel(x, y, image::Rgba([o[0], o[1], 255, 255]));
    }
    Some(PbrMaterial {
        slice0: mip_chain(&s0),
        slice1: mip_chain(&s1),
    })
}

fn mip_chain(src: &image::RgbaImage) -> Vec<u8> {
    let size = map_size();
    let mut out = Vec::new();
    for level in 0..mip_count() {
        let w = (size >> level).max(1);
        if src.width() == w && src.height() == w {
            out.extend_from_slice(src.as_raw());
        } else {
            let r = image::imageops::resize(src, w, w, image::imageops::FilterType::Triangle);
            out.extend_from_slice(r.as_raw());
        }
    }
    out
}

fn flat_chain(px: [u8; 4]) -> Vec<u8> {
    let size = map_size();
    let mut out = Vec::new();
    for level in 0..mip_count() {
        let w = (size >> level).max(1);
        for _ in 0..(w * w) {
            out.extend_from_slice(&px);
        }
    }
    out
}

fn array_image(size: u32, layers: u32, data: Vec<u8>, mips: u32) -> Image {
    let mut image = Image::new_uninit(
        Extent3d {
            width: size,
            height: size,
            depth_or_array_layers: layers,
        },
        TextureDimension::D2,
        TextureFormat::Rgba8Unorm,
        RenderAssetUsages::RENDER_WORLD,
    );
    image.data = Some(data);
    image.texture_descriptor.mip_level_count = mips;
    image.data_order = TextureDataOrder::LayerMajor;
    image.texture_view_descriptor = Some(TextureViewDescriptor {
        dimension: Some(TextureViewDimension::D2Array),
        ..Default::default()
    });
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: ImageAddressMode::Repeat,
        address_mode_v: ImageAddressMode::Repeat,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Linear,
        ..Default::default()
    });
    image
}

/// The tile's map array for ground layers `1..` (`layers[i]` is ground layer `i + 1`); layer 0 is
/// the fallback. `None` when no layer has maps: the tile then binds [`dummy_image`].
pub(crate) fn tile_array(layers: &[Option<Arc<PbrMaterial>>]) -> Option<Image> {
    if layers.iter().all(Option::is_none) {
        return None;
    }
    let flat0 = flat_chain([128, 128, 128, 255]);
    let flat1 = flat_chain([255, 255, 0, 255]);
    let mut data = Vec::new();
    data.extend_from_slice(&flat0);
    data.extend_from_slice(&flat1);
    for layer in layers {
        match layer {
            Some(m) => {
                data.extend_from_slice(&m.slice0);
                data.extend_from_slice(&m.slice1);
            }
            None => {
                data.extend_from_slice(&flat0);
                data.extend_from_slice(&flat1);
            }
        }
    }
    Some(array_image(
        map_size(),
        (layers.len() as u32 + 1) * 2,
        data,
        mip_count(),
    ))
}

/// A 1x1, two-layer stand-in the shader never reads (`params.y == 0`).
pub(crate) fn dummy_image() -> Image {
    array_image(1, 2, vec![128, 128, 128, 255, 255, 255, 0, 255], 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blp_of_unescapes_the_json_path() {
        let j = "{\n \"id\": 5,\n \"blp\": \"Tileset\\\\Lab\\\\LabRock.blp\",\n \"rev\": 1\n}";
        assert_eq!(blp_of(j).as_deref(), Some("Tileset\\Lab\\LabRock.blp"));
        assert_eq!(normalize_key("Tileset/Lab/LabRock.blp"), "tileset\\lab\\labrock.blp");
    }
}
