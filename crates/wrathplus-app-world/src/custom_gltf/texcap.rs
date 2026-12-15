//! Texture cap for our own glTF art: Tripo textures arrive 2048px with no mips, so a village of them
//! costs gigabytes and distant props sample the full size. Once per image: cap the larger side at
//! `WRATHPLUS_TEX_MAX` (default 1024, 0 = off), build a CPU box-filter mip chain, sample trilinear.
use bevy::image::{ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::prelude::*;
use bevy::render::render_resource::TextureFormat;

pub(super) fn tex_max() -> u32 {
    static V: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("WRATHPLUS_TEX_MAX").ok().and_then(|s| s.parse().ok()).unwrap_or(1024))
}

/// Returns false when the image was left alone (off, compressed, not RGBA8, already mipped).
/// shortcut: runs on the main thread once per image (Triangle filter, ~ms each); move to AsyncComputeTaskPool if load hitches show up.
pub(super) fn cap_image(img: &mut Image, max: u32) -> bool {
    cap_image_cutout(img, max, None)
}

/// `cap_image` for an alpha-tested texture: each mip's alpha is scaled so the share of texels at or above `cutoff`
/// stays what it is at full size. A plain average thins blades and leaves with distance until far cards read
/// see-through. `WOW_MODEL_MIPS=0` turns the correction off (A/B).
pub(super) fn cap_image_cutout(img: &mut Image, max: u32, cutoff: Option<f32>) -> bool {
    let cutoff = cutoff.filter(|_| wrathplus_assets::model_mips::enabled());
    if !eligible(img, max) {
        return false;
    }
    let (ow, oh) = (img.texture_descriptor.size.width, img.texture_descriptor.size.height);
    let Some(data) = img.data.take() else { return false };
    match build(&data, ow, oh, max, cutoff) {
        Some(out) => {
            apply(img, out);
            true
        }
        None => {
            img.data = Some(data);
            false
        }
    }
}

/// A model texture that arrived block-compressed with its mip chain (KTX2 BC7, tools/model_opt.py): trilinear, anisotropic 8 like
/// [`apply`] gives the capped ones, nothing to cap. False for anything else.
pub(super) fn sample_compressed(img: &mut Image) -> bool {
    if !img.is_compressed() || img.texture_descriptor.mip_level_count < 2 {
        return false;
    }
    let mut d = match &img.sampler {
        ImageSampler::Descriptor(d) => d.clone(),
        _ => ImageSamplerDescriptor::default(),
    };
    d.mipmap_filter = ImageFilterMode::Linear;
    d.min_filter = ImageFilterMode::Linear;
    d.mag_filter = ImageFilterMode::Linear;
    d.anisotropy_clamp = 8;
    img.sampler = ImageSampler::Descriptor(d);
    true
}

/// True when the cap would touch the image: on, RGBA8, one layer, no mips yet, bytes present and whole.
fn eligible(img: &Image, max: u32) -> bool {
    let (ow, oh) = (img.texture_descriptor.size.width, img.texture_descriptor.size.height);
    let fmt_ok = matches!(img.texture_descriptor.format, TextureFormat::Rgba8Unorm | TextureFormat::Rgba8UnormSrgb);
    let Some(data) = img.data.as_ref() else { return false };
    !(max == 0 || !fmt_ok || img.texture_descriptor.mip_level_count > 1 || img.texture_descriptor.size.depth_or_array_layers != 1 || ow == 0 || oh == 0 || data.len() != (ow * oh * 4) as usize)
}

/// The capped bytes with their mip chain: no `Image`, no ECS, so it runs on a worker thread.
pub(super) struct CapOut {
    data: Vec<u8>,
    w: u32,
    h: u32,
    levels: u32,
}

fn build(data: &[u8], ow: u32, oh: u32, max: u32, cutoff: Option<f32>) -> Option<CapOut> {
    let (mut w, mut h) = (ow, oh);
    let mut level = if ow.max(oh) > max {
        let s = max as f32 / ow.max(oh) as f32;
        w = ((ow as f32 * s).round() as u32).max(1);
        h = ((oh as f32 * s).round() as u32).max(1);
        let buf = image::RgbaImage::from_raw(ow, oh, data.to_vec())?;
        image::imageops::resize(&buf, w, h, image::imageops::FilterType::Triangle).into_raw()
    } else {
        data.to_vec()
    };
    let (fw, fh) = (w, h);
    let mut out = level.clone();
    let target = cutoff.map(|c| wrathplus_assets::model_mips::coverage(&level, 1.0, c));
    let mut levels = 1;
    while w > 1 || h > 1 {
        let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
        let mut next = Vec::with_capacity((nw * nh * 4) as usize);
        for y in 0..nh {
            for x in 0..nw {
                let (x0, x1, y0, y1) = (x * 2, (x * 2 + 1).min(w - 1), y * 2, (y * 2 + 1).min(h - 1));
                for c in 0..4 {
                    let p = |xx: u32, yy: u32| level[((yy * w + xx) * 4 + c) as usize] as u32;
                    next.push(((p(x0, y0) + p(x1, y0) + p(x0, y1) + p(x1, y1) + 2) / 4) as u8);
                }
            }
        }
        match (cutoff, target) {
            (Some(c), Some(t)) => {
                // the chain goes on from the plain average; only the stored level is corrected
                let mut kept = next.clone();
                wrathplus_assets::model_mips::match_coverage(&mut kept, t, c);
                out.extend_from_slice(&kept);
            }
            _ => out.extend_from_slice(&next),
        }
        level = next;
        (w, h) = (nw, nh);
        levels += 1;
    }
    Some(CapOut { data: out, w: fw, h: fh, levels })
}

fn apply(img: &mut Image, out: CapOut) {
    img.texture_descriptor.size.width = out.w;
    img.texture_descriptor.size.height = out.h;
    img.texture_descriptor.mip_level_count = out.levels;
    img.data = Some(out.data);
    let mut d = match &img.sampler {
        ImageSampler::Descriptor(d) => d.clone(),
        _ => ImageSamplerDescriptor::default(),
    };
    d.mipmap_filter = ImageFilterMode::Linear;
    d.min_filter = ImageFilterMode::Linear;
    d.mag_filter = ImageFilterMode::Linear;
    d.anisotropy_clamp = 8;
    img.sampler = ImageSampler::Descriptor(d);
}

// ── Off the main thread (2026-12-07) ─────────────────────────────────────────────────────────────
// A village of props capped inside one `WorldInstanceReady` flush froze the client for 8 to 9 s on every map entry
// (docs/proof-1206/map-swap-freeze-1 in the lab repo). `queue` takes the image's bytes (no copy; the GPU texture is
// created empty), builds on the compute pool, and `finish` puts the result back a few images a frame. A prop whose
// textures are still out is hidden by `hold` and shown again once they are all back. `WRATHPLUS_TEX_ASYNC=0`: inline.

pub(super) fn async_on() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // Off by default since 2026-12-07 (lab proof build-8): with the model files baked to 1024 the inline cap costs a
    // 0.7 to 1.1 s worst hitch at login, while this path, which now copies the bytes and uploads each texture twice,
    // cost 2 to 6 s. `WRATHPLUS_TEX_ASYNC=1` turns it on.
    *V.get_or_init(|| std::env::var("WRATHPLUS_TEX_ASYNC").as_deref() == Ok("1"))
}

type CapTask = bevy::tasks::Task<Option<CapOut>>;

#[derive(Resource, Default)]
pub(crate) struct CapJobs {
    tasks: Vec<(AssetId<Image>, CapTask)>,
    pending: std::collections::HashSet<AssetId<Image>>,
    waiting: Vec<(Entity, Vec<AssetId<Image>>, Visibility)>,
    /// Materials that sample a pending image: touched when it is back, so their bind groups are rebuilt on the new texture.
    users: std::collections::HashMap<AssetId<Image>, Vec<AssetId<StandardMaterial>>>,
}

impl CapJobs {
    pub(super) fn is_pending(&self, id: AssetId<Image>) -> bool {
        self.pending.contains(&id)
    }

    /// Start the cap for one image on the compute pool. False when the image is left alone.
    pub(super) fn queue(&mut self, id: AssetId<Image>, img: &mut Image, max: u32, cutoff: Option<f32>) -> bool {
        let cutoff = cutoff.filter(|_| wrathplus_assets::model_mips::enabled());
        if !eligible(img, max) {
            return false;
        }
        let (ow, oh) = (img.texture_descriptor.size.width, img.texture_descriptor.size.height);
        // v2 (2026-12-07): the image keeps its bytes and draws uncapped until the result is back. Taking the bytes left an
        // empty texture behind, and any material copy that was not refreshed afterwards (cover copies, glow copies, glass)
        // drew solid black for good; with the original left in place a missed refresh shows the uncapped texture instead.
        let Some(data) = img.data.clone() else { return false };
        let task = bevy::tasks::AsyncComputeTaskPool::get().spawn(async move { build(&data, ow, oh, max, cutoff) });
        self.tasks.push((id, task));
        self.pending.insert(id);
        true
    }

    pub(super) fn note_user(&mut self, image: AssetId<Image>, material: AssetId<StandardMaterial>) {
        let v = self.users.entry(image).or_default();
        if !v.contains(&material) {
            v.push(material);
        }
    }

    /// Hide `root` until every image in `ids` is back (call only with ids that are pending).
    pub(super) fn hold(&mut self, root: Entity, ids: Vec<AssetId<Image>>, was: Visibility) {
        self.waiting.push((root, ids, was));
    }
}

/// Most finished images written back per frame: each one is a texture upload.
const FINISH_PER_FRAME: usize = 12;

pub(crate) fn finish(
    mut jobs: ResMut<CapJobs>,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    cover_mats: Option<ResMut<Assets<super::cover_fx::CoverMaterial>>>,
    mut commands: Commands,
) {
    if jobs.tasks.is_empty() && jobs.waiting.is_empty() {
        return;
    }
    let jobs = &mut *jobs;
    let mut done = 0;
    let mut i = 0;
    let mut back: Vec<AssetId<Image>> = Vec::new();
    while i < jobs.tasks.len() && done < FINISH_PER_FRAME {
        let Some(out) = bevy::tasks::block_on(bevy::tasks::futures_lite::future::poll_once(&mut jobs.tasks[i].1)) else {
            i += 1;
            continue;
        };
        let (id, _) = jobs.tasks.swap_remove(i);
        jobs.pending.remove(&id);
        if let Some(mut img) = images.get_mut(id) {
            if let Some(out) = out {
                apply(&mut *img, out);
            }
        }
        for m in jobs.users.remove(&id).unwrap_or_default() {
            let _ = materials.get_mut(m).map(bevy::asset::AssetMut::into_inner);
        }
        back.push(id);
        done += 1;
    }
    // Merged ground cover (`scatter::merge_cover`) swaps each model's material for a `CoverMaterial` COPY that nobody registered
    // with `note_user`: it kept the bind group built while the image was still out (empty texture = solid black plants, seen
    // 2026-12-07 pv9-slope-noon) until `update_push` happened to rewrite it. Touch every cover copy that samples a returned image.
    if !back.is_empty() {
        let hit: Vec<_> = materials
            .iter()
            .filter(|(_, b)| {
                [&b.base_color_texture, &b.normal_map_texture, &b.metallic_roughness_texture, &b.emissive_texture, &b.occlusion_texture]
                    .into_iter()
                    .flatten()
                    .any(|t| back.contains(&t.id()))
            })
            .map(|(id, _)| id)
            .collect();
        for id in hit {
            let _ = materials.get_mut(id).map(bevy::asset::AssetMut::into_inner);
        }
    }
    if let (Some(mut cover), false) = (cover_mats, back.is_empty()) {
        let hit: Vec<_> = cover
            .iter()
            .filter(|(_, m)| {
                let b = &m.base;
                [&b.base_color_texture, &b.normal_map_texture, &b.metallic_roughness_texture, &b.emissive_texture, &b.occlusion_texture]
                    .into_iter()
                    .flatten()
                    .any(|t| back.contains(&t.id()))
            })
            .map(|(id, _)| id)
            .collect();
        for id in hit {
            let _ = cover.get_mut(id).map(bevy::asset::AssetMut::into_inner);
        }
    }
    let pending = &jobs.pending;
    jobs.waiting.retain(|(root, ids, was)| {
        if ids.iter().any(|id| pending.contains(id)) {
            return true;
        }
        if let Ok(mut e) = commands.get_entity(*root) {
            e.insert(*was);
        }
        false
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::asset::RenderAssetUsages;
    use bevy::render::render_resource::{Extent3d, TextureDimension};

    #[test]
    fn caps_and_mips() {
        let mut img = Image::new(
            Extent3d { width: 2048, height: 1024, depth_or_array_layers: 1 },
            TextureDimension::D2,
            vec![128; 2048 * 1024 * 4],
            TextureFormat::Rgba8UnormSrgb,
            RenderAssetUsages::default(),
        );
        assert!(cap_image(&mut img, 1024));
        assert_eq!((img.width(), img.height()), (1024, 512));
        assert_eq!(img.texture_descriptor.mip_level_count, 11);
        let want: usize = (0..11).map(|l| ((1024u32 >> l).max(1) * (512u32 >> l).max(1) * 4) as usize).sum();
        assert_eq!(img.data.as_ref().unwrap().len(), want);
        assert!(!cap_image(&mut img, 1024), "already mipped");
    }
}
