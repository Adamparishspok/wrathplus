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
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};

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

/// A material that is glass all over (named `window*`).
pub(super) fn whole(m: &mut StandardMaterial) {
    m.base_color = Color::srgb(PANE[0], PANE[1], PANE[2]);
    m.base_color_texture = None;
    m.metallic = 1.0;
    m.perceptual_roughness = ROUGH;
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
            let Some(b) = images.get_mut(&base_h) else { continue };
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
                        let g = PANE[c] * 0.5 + v * KEEP;
                        d[i + c] = ((v + (g - v) * a).clamp(0.0, 1.0) * 255.0) as u8;
                    }
                    // glTF: G = roughness, B = metallic
                    mr[i] = 255;
                    mr[i + 1] = (255.0 + (ROUGH * 255.0 - 255.0) * a) as u8;
                    mr[i + 2] = (a * 255.0) as u8;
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
        if let Some(m) = materials.get_mut(&h) {
            m.metallic_roughness_texture = Some(ih);
            m.metallic = 1.0;
            m.perceptual_roughness = 1.0;
        }
    }
}
