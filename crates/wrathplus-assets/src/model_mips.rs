//! CPU mip chains for model textures that arrive with one level (glTF/GLB images from Bevy's own
//! loader, and single-level uncompressed BLPs). Without mips a far alpha-tested card aliases into
//! a dark rectangle and a thin alpha texture shimmers.
//!
//! Each level is a 2x2 box filter of the one above, RGB weighted by alpha (so transparent texels do
//! not darken the card edge), averaged in linear light for sRGB images. Alpha is rescaled per level
//! so the share of texels at or above the cutoff matches level 0 (Castano's alpha-test coverage
//! preservation), which keeps a far grass card from thinning out. RGBA8 2D only; compressed,
//! already-mipped, multisampled and layered images are left alone.
//!
//! `WOW_MODEL_MIPS=0` turns it all off for an A/B frame.

use bevy::asset::io::AssetSourceId;
use bevy::asset::AssetEvent;
use bevy::image::{ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::prelude::*;
use bevy::render::render_resource::{TextureDimension, TextureFormat};

/// Alpha-test cutoff the coverage is matched at when the caller has no better one.
pub const DEFAULT_CUTOFF: f32 = 0.5;

/// `WOW_MODEL_MIPS=0` disables model mip generation (read once per call; cheap).
pub fn enabled() -> bool {
    !matches!(std::env::var("WOW_MODEL_MIPS").as_deref(), Ok("0"))
}

fn srgb_to_linear(c: u8) -> f32 {
    let c = c as f32 / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(l: f32) -> u8 {
    let l = l.clamp(0.0, 1.0);
    let c = if l <= 0.003_130_8 { l * 12.92 } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 };
    (c * 255.0 + 0.5) as u8
}

/// Share of texels whose alpha, scaled by `scale`, is at or above `cutoff` (0..255 alpha bytes).
pub fn coverage(rgba: &[u8], scale: f32, cutoff: f32) -> f32 {
    let n = rgba.len() / 4;
    if n == 0 {
        return 0.0;
    }
    let hit = rgba.chunks_exact(4).filter(|p| (p[3] as f32 / 255.0 * scale) >= cutoff).count();
    hit as f32 / n as f32
}

/// Scale alpha so `coverage` at `cutoff` reaches `target` (bisection on the scale).
///
/// The bisection tests the alpha bytes as they will be stored (scaled, rounded, clamped), and
/// the scale kept is one of the two that bracket `target`, never a bare midpoint: a midpoint scale could land
/// a hair under a texel's threshold and round that texel's byte below the cutoff, losing the
/// whole coverage band it was meant to keep (a thin card's far mips went to nothing).
pub fn match_coverage(rgba: &mut [u8], target: f32, cutoff: f32) {
    let stored = |a: u8, scale: f32| (a as f32 * scale).round().min(255.0) / 255.0;
    let reach = |scale: f32| {
        let n = rgba.len() / 4;
        if n == 0 {
            return 0.0;
        }
        let hit = rgba.chunks_exact(4).filter(|p| stored(p[3], scale) >= cutoff).count();
        hit as f32 / n as f32
    };
    let (mut lo, mut hi) = (0.0f32, 4.0f32);
    for _ in 0..16 {
        let mid = 0.5 * (lo + hi);
        if reach(mid) < target {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    // `lo` falls just short of `target` and `hi` just reaches it; keep whichever lands nearer
    // (a level of few distinct alphas jumps a whole band at once, and overshooting it is as wrong
    // as undershooting it).
    let scale = if (reach(hi) - target).abs() <= (target - reach(lo)).abs() { hi } else { lo };
    for p in rgba.chunks_exact_mut(4) {
        p[3] = (p[3] as f32 * scale).round().min(255.0) as u8;
    }
}

/// The mip levels below level 0 of a `w`x`h` RGBA8 image, concatenated largest first (what
/// follows level 0 in an `Image`'s `data`). Empty if the image is already 1x1.
pub fn build_mip_tail(rgba: &[u8], w: u32, h: u32, srgb: bool, cutoff: f32) -> Vec<u8> {
    let (mut w, mut h) = (w as usize, h as usize);
    let mut tail = Vec::new();
    let has_alpha = rgba.chunks_exact(4).any(|p| p[3] != 255);
    let target = coverage(rgba, 1.0, cutoff);
    let mut prev = rgba.to_vec();
    while w > 1 || h > 1 {
        let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
        let mut next = vec![0u8; nw * nh * 4];
        for y in 0..nh {
            for x in 0..nw {
                let (x0, y0) = ((x * 2).min(w - 1), (y * 2).min(h - 1));
                let (x1, y1) = ((x * 2 + 1).min(w - 1), (y * 2 + 1).min(h - 1));
                let (mut c, mut a, mut wsum) = ([0.0f32; 3], 0.0f32, 0.0f32);
                let mut plain = [0.0f32; 3];
                for (sx, sy) in [(x0, y0), (x1, y0), (x0, y1), (x1, y1)] {
                    let p = &prev[(sy * w + sx) * 4..][..4];
                    let al = p[3] as f32 / 255.0;
                    for k in 0..3 {
                        let v = if srgb { srgb_to_linear(p[k]) } else { p[k] as f32 / 255.0 };
                        c[k] += v * al;
                        plain[k] += v;
                    }
                    a += al;
                    wsum += 1.0;
                }
                let o = &mut next[(y * nw + x) * 4..][..4];
                for k in 0..3 {
                    // Alpha-weighted; fully transparent blocks fall back to the plain average.
                    let v = if a > 0.0 { c[k] / a } else { plain[k] / wsum };
                    o[k] = if srgb { linear_to_srgb(v) } else { (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8 };
                }
                o[3] = (a / wsum * 255.0 + 0.5) as u8;
            }
        }
        if has_alpha && target > 0.0 && target < 1.0 {
            match_coverage(&mut next, target, cutoff);
        }
        tail.extend_from_slice(&next);
        prev = next;
        (w, h) = (nw, nh);
    }
    tail
}

/// Give a single-level RGBA8 2D image a full mip chain and a trilinear sampler. Returns false
/// (image untouched) for anything else: compressed, already mipped, layered, multisampled, no data.
pub fn add_mips(image: &mut Image, cutoff: f32) -> bool {
    try_add_mips(image, cutoff).is_ok()
}

/// [`add_mips`] with the reason an image was left alone.
pub fn try_add_mips(image: &mut Image, cutoff: f32) -> Result<(), &'static str> {
    let d = &image.texture_descriptor;
    let srgb = match d.format {
        TextureFormat::Rgba8UnormSrgb => true,
        TextureFormat::Rgba8Unorm => false,
        _ => return Err("not an RGBA8 format"),
    };
    if d.mip_level_count != 1 {
        return Err("already has mips");
    }
    if d.dimension != TextureDimension::D2 || d.sample_count != 1 || d.size.depth_or_array_layers != 1 {
        return Err("not a single-layer 2D texture");
    }
    if d.size.width <= 1 && d.size.height <= 1 {
        return Err("1x1");
    }
    let (w, h) = (d.size.width, d.size.height);
    let Some(data) = image.data.as_mut() else { return Err("no CPU data (render-world-only asset usage)") };
    if data.len() != (w as usize) * (h as usize) * 4 {
        return Err("data length does not match size");
    }
    let tail = build_mip_tail(data, w, h, srgb, cutoff);
    data.extend_from_slice(&tail);
    image.texture_descriptor.mip_level_count = (32 - w.max(h).leading_zeros()).max(1);
    let mut desc = match &image.sampler {
        ImageSampler::Descriptor(d) => d.clone(),
        // The global default: a plain trilinear one rather than whatever it is set to.
        ImageSampler::Default => ImageSamplerDescriptor::linear(),
    };
    desc.mipmap_filter = ImageFilterMode::Linear;
    image.sampler = ImageSampler::Descriptor(desc);
    Ok(())
}

/// Alpha-mask cutoff of the first material that uses `id` as its base colour (else the default).
fn cutoff_for(id: AssetId<Image>, mats: &Assets<StandardMaterial>) -> f32 {
    mats.iter()
        .find_map(|(_, m)| match (&m.base_color_texture, m.alpha_mode) {
            (Some(t), AlphaMode::Mask(c)) if t.id() == id => Some(c),
            _ => None,
        })
        .unwrap_or(DEFAULT_CUTOFF)
}

/// Mips for images of the `custom://` asset source (our glTF art and its textures), once, when
/// each finishes loading. Runs in `PostUpdate` right after the asset events are written, so the
/// image has its chain before the render world first extracts it and before any material bind
/// group is built on it; materials that already use a changed image are touched so a bind group
/// built on the old one is rebuilt. Writes only images it changes, and a changed image has mips,
/// so the `Modified` event it causes is skipped on the way back in: no loop.
pub fn mip_custom_models(
    mut events: MessageReader<AssetEvent<Image>>,
    mut images: ResMut<Assets<Image>>,
    mut mats: ResMut<Assets<StandardMaterial>>,
    server: Res<AssetServer>,
) {
    if !enabled() {
        events.clear();
        return;
    }
    let mut changed: Vec<AssetId<Image>> = Vec::new();
    for ev in events.read() {
        let id = match ev {
            AssetEvent::Added { id } | AssetEvent::LoadedWithDependencies { id } => *id,
            _ => continue,
        };
        let Some(path) = server.get_path(id) else { continue };
        if !matches!(path.source(), AssetSourceId::Name(n) if &**n == "custom") {
            continue;
        }
        let Some(img) = images.get(id) else { continue };
        if img.texture_descriptor.mip_level_count != 1 {
            continue; // ours already, or authored
        }
        let cutoff = cutoff_for(id, &mats);
        let Some(mut img) = images.get_mut(id) else { continue };
        let img = &mut *img;
        let (w, h) = (img.texture_descriptor.size.width, img.texture_descriptor.size.height);
        match try_add_mips(img, cutoff) {
            Ok(()) => {
                info!(
                    "model_mips: {path} {w}x{h} -> {} mip levels (alpha cutoff {cutoff})",
                    img.texture_descriptor.mip_level_count
                );
                changed.push(id);
            }
            Err(why) => debug!("model_mips: {path} {w}x{h} skipped: {why}"),
        }
    }
    if changed.is_empty() {
        return;
    }
    let users: Vec<AssetId<StandardMaterial>> = mats
        .iter()
        .filter(|(_, m)| {
            [&m.base_color_texture, &m.emissive_texture, &m.metallic_roughness_texture, &m.normal_map_texture, &m.occlusion_texture]
                .into_iter()
                .flatten()
                .any(|t| changed.contains(&t.id()))
        })
        .map(|(id, _)| id)
        .collect();
    for id in users {
        let _ = mats.get_mut(id).map(bevy::asset::AssetMut::into_inner); // marks it modified: the bind group is rebuilt on the mipped image
    }
}

/// Registers [`mip_custom_models`].
pub struct ModelMipsPlugin;

impl Plugin for ModelMipsPlugin {
    fn build(&self, app: &mut App) {
        if enabled() {
            app.add_systems(PostUpdate, mip_custom_models.after(bevy::asset::AssetEventSystems));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::asset::RenderAssetUsages;
    use bevy::render::render_resource::Extent3d;

    /// A leaf-like card: a thin diagonal stripe of opaque texels on a transparent field.
    fn card(n: u32) -> Vec<u8> {
        let mut v = vec![0u8; (n * n * 4) as usize];
        for y in 0..n {
            for x in 0..n {
                let on = (x + y) % 8 < 2;
                let p = &mut v[((y * n + x) * 4) as usize..][..4];
                p.copy_from_slice(&if on { [40, 160, 30, 255] } else { [0, 0, 0, 0] });
            }
        }
        v
    }

    fn img(n: u32, data: Vec<u8>, fmt: TextureFormat) -> Image {
        Image::new(
            Extent3d { width: n, height: n, depth_or_array_layers: 1 },
            TextureDimension::D2,
            data,
            fmt,
            RenderAssetUsages::default(),
        )
    }

    #[test]
    fn full_chain_and_trilinear_sampler() {
        let mut i = img(64, card(64), TextureFormat::Rgba8UnormSrgb);
        assert!(add_mips(&mut i, 0.5));
        assert_eq!(i.texture_descriptor.mip_level_count, 7);
        let want: usize = (0..7).map(|l| ((64usize >> l).max(1)).pow(2) * 4).sum();
        assert_eq!(i.data.as_ref().unwrap().len(), want);
        match &i.sampler {
            ImageSampler::Descriptor(d) => assert_eq!(d.mipmap_filter, ImageFilterMode::Linear),
            _ => panic!("descriptor expected"),
        }
        // Already mipped: untouched on a second call.
        assert!(!add_mips(&mut i, 0.5));
    }

    #[test]
    fn alpha_test_coverage_is_preserved() {
        let n = 64u32;
        let base = card(n);
        let target = coverage(&base, 1.0, 0.5);
        let tail = build_mip_tail(&base, n, n, true, 0.5);
        let mut off = 0usize;
        let mut s = (n / 2) as usize;
        // Only the first level: this stripe's 2x2 averages take two or three distinct alphas, so
        // from the 16 px level down coverage can only move in bands of 0.5 or 1 and no scale
        // reaches 0.25 (see `coverage_tracks_the_target_on_a_varied_card`, which goes to 8 px).
        while s >= 32 {
            let len = s * s * 4;
            let c = coverage(&tail[off..off + len], 1.0, 0.5);
            assert!((c - target).abs() < 0.04, "mip {s}: {c} vs {target}");
            off += len;
            s /= 2;
        }
    }

    /// A card whose alphas vary smoothly (a blob, not a regular stripe), so each level has enough
    /// distinct values for a scale to hit the target share down to 8 px.
    #[test]
    fn coverage_tracks_the_target_on_a_varied_card() {
        let n = 64u32;
        let mut base = vec![0u8; (n * n * 4) as usize];
        for y in 0..n {
            for x in 0..n {
                let (dx, dy) = (x as f32 - 31.5, y as f32 - 31.5);
                let r = (dx * dx + dy * dy).sqrt();
                let wobble = 4.0 * ((x as f32 * 0.7).sin() + (y as f32 * 0.9).cos());
                let a = (255.0 - (r + wobble) * 7.0).clamp(0.0, 255.0) as u8;
                base[((y * n + x) * 4) as usize + 3] = a;
            }
        }
        let target = coverage(&base, 1.0, 0.5);
        assert!(target > 0.05 && target < 0.95, "fixture coverage {target}");
        let tail = build_mip_tail(&base, n, n, false, 0.5);
        let (mut off, mut s) = (0usize, (n / 2) as usize);
        while s >= 8 {
            let len = s * s * 4;
            let c = coverage(&tail[off..off + len], 1.0, 0.5);
            assert!((c - target).abs() < 0.04, "mip {s}: {c} vs {target}");
            off += len;
            s /= 2;
        }
    }

    #[test]
    fn skips_compressed_and_opaque_is_plain_average() {
        let mut c = Image::new_uninit(
            Extent3d { width: 8, height: 8, depth_or_array_layers: 1 },
            TextureDimension::D2,
            TextureFormat::Bc1RgbaUnorm,
            RenderAssetUsages::default(),
        );
        c.data = Some(vec![0; 32]);
        assert!(!add_mips(&mut c, 0.5));
        let tail = build_mip_tail(&[100, 100, 100, 255].repeat(16), 4, 4, false, 0.5);
        assert_eq!(&tail[..4], &[100, 100, 100, 255]);
    }
}
