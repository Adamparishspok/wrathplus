//! Keep streamed model colour textures and the bind groups that sample them in sync.
use std::collections::{HashMap, HashSet};

use bevy::prelude::*;
use bevy::render::render_resource::TextureFormat;

use super::{cover_fx::CoverMaterial, ModelMaterials};

#[derive(Default)]
pub(super) struct Views(HashMap<AssetId<Image>, TextureFormat>);

impl Views {
    pub(super) fn bind(&mut self, images: &mut Assets<Image>, id: AssetId<Image>, linear: bool) {
        let Some(mut image) = images.get_mut(id) else {
            return;
        };
        let old = image.texture_descriptor.format;
        if !matches!(
            old.remove_srgb_suffix(),
            TextureFormat::Rgba8Unorm | TextureFormat::Bc7RgbaUnorm
        ) {
            return;
        }
        let format = if linear {
            old.add_srgb_suffix()
        } else {
            old.remove_srgb_suffix()
        };
        // Mutating even an unchanged descriptor queues another texture upload.
        if old != format {
            image.texture_descriptor.format = format;
        }
        // Keep the first binding until the change reaches the material copies too.
        self.0.entry(id).or_insert(old);
    }
}

/// The previous frame's image events include HDR changes made after scene attachment.
/// Static cover uses copies that never receive the source material's lighting updates.
pub(super) fn refresh_views(
    mut events: MessageReader<AssetEvent<Image>>,
    images: Res<Assets<Image>>,
    mut models: ResMut<ModelMaterials>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut cover: Option<ResMut<Assets<CoverMaterial>>>,
) {
    let mut changed = HashSet::new();
    for event in events.read() {
        match *event {
            AssetEvent::Removed { id } => {
                models.views.0.remove(&id);
            }
            AssetEvent::Modified { id } => {
                let Some(previous) = models.views.0.get_mut(&id) else {
                    continue;
                };
                let Some(image) = images.get(id) else {
                    continue;
                };
                let format = image.texture_descriptor.format;
                if format != *previous {
                    *previous = format;
                    changed.insert(id);
                }
            }
            _ => {}
        }
    }
    if changed.is_empty() {
        return;
    }
    rebind(&mut materials, &changed, |m| m);
    if let Some(ref mut copies) = cover {
        rebind(copies, &changed, |m| &m.base);
    }
}

fn rebind<M: Asset>(
    materials: &mut Assets<M>,
    changed: &HashSet<AssetId<Image>>,
    base: impl Fn(&M) -> &StandardMaterial,
) {
    // iter_mut marks every material modified, even if its texture did not change.
    let affected: Vec<_> = materials
        .iter()
        .filter_map(|(id, material)| {
            let texture = base(material).base_color_texture.as_ref()?;
            changed.contains(&texture.id()).then_some(id)
        })
        .collect();
    for id in affected {
        if let Some(material) = materials.get_mut(id) {
            let _ = material.into_inner();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_attachment_keeps_the_requested_view_for_plain_and_compressed_colour() {
        let mut views = Views::default();
        let mut images = Assets::default();
        for raw in [TextureFormat::Rgba8Unorm, TextureFormat::Bc7RgbaUnorm] {
            let mut image = Image::default();
            image.texture_descriptor.format = raw.add_srgb_suffix();
            let handle = images.add(image);
            for linear in [true, true, false, false, true] {
                views.bind(&mut images, handle.id(), linear);
                let expected = if linear { raw.add_srgb_suffix() } else { raw };
                assert_eq!(
                    images.get(&handle).unwrap().texture_descriptor.format,
                    expected
                );
            }
        }
    }

    fn modified<M: Asset>(app: &mut App) -> Vec<AssetId<M>> {
        app.world_mut()
            .resource_mut::<Messages<AssetEvent<M>>>()
            .drain()
            .filter_map(|event| match event {
                AssetEvent::Modified { id } => Some(id),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn format_change_rebinds_only_the_affected_prop_and_its_static_cover_copy() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::asset::AssetPlugin::default()))
            .init_asset::<Image>()
            .init_asset::<StandardMaterial>()
            .init_asset::<CoverMaterial>()
            .init_resource::<ModelMaterials>()
            .add_systems(PreUpdate, refresh_views);
        let mut images = app.world_mut().resource_mut::<Assets<Image>>();
        let image = images.add(Image::new_target_texture(
            4,
            4,
            TextureFormat::Rgba8Unorm,
            None,
        ));
        let other = images.add(Image::default());
        let material = StandardMaterial {
            base_color_texture: Some(image.clone()),
            ..default()
        };
        let mut props = app.world_mut().resource_mut::<Assets<StandardMaterial>>();
        let prop = props.add(material.clone());
        let _unrelated = props.add(StandardMaterial {
            base_color_texture: Some(other),
            ..default()
        });
        let cover = app
            .world_mut()
            .resource_mut::<Assets<CoverMaterial>>()
            .add(CoverMaterial {
                base: material,
                extension: default(),
            });
        let bind = |app: &mut App, linear| {
            app.world_mut()
                .resource_scope(|world, mut models: Mut<ModelMaterials>| {
                    let mut images = world.resource_mut::<Assets<Image>>();
                    models.views.bind(&mut images, image.id(), linear);
                });
        };
        bind(&mut app, false);
        app.update();
        assert!(modified::<Image>(&mut app).is_empty());
        for linear in [true, false] {
            bind(&mut app, linear);
            bind(&mut app, linear);
            app.update();
            app.update();
            assert_eq!(modified::<StandardMaterial>(&mut app), [prop.id()]);
            assert_eq!(modified::<CoverMaterial>(&mut app), [cover.id()]);
            app.update();
            assert!(modified::<StandardMaterial>(&mut app).is_empty());
            assert!(modified::<CoverMaterial>(&mut app).is_empty());
        }
    }
}
