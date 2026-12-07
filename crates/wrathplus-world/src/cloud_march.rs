//! The volumetric cloud lane at half resolution: the slab march of `cloud.wgsl`'s volumetric lane,
//! moved out of the dome shader into two full-screen passes the dome then samples.
//!
//! In the dome shader every sky pixel marched 8 to 28 samples with a fixed per-pixel offset, which
//! cost a full-resolution march and left radial streaks where neighbouring offsets lined up. Here:
//!
//! 1. March, at half resolution: 12 samples from an offset that moves every frame, into a target
//!    holding r opacity, g lit share, b thickness, a cirrus (`shaders/cloud_march.wgsl`).
//! 2. Resolve, at half resolution: blend the new march into last frame's result, re-projected with
//!    last frame's camera (the clouds are at infinity, so only its turn counts) and clamped to the
//!    new neighbourhood, so the moving offset averages out over about eight frames.
//!
//! The resolve writes [`CLOUD_MARCH_IMAGE`], an `Image` asset the main world owns and sizes to the
//! world camera's viewport over [`SCALE`], so the dome material can bind it like any texture
//! (`CloudExt` binding 103). A render-graph texture would need a view-level bind group the material
//! system has no place for. The resolved image is then copied into this view's own history texture
//! for the next frame, so the material always samples the one image. The passes run between the
//! prepasses and the main pass, so the dome samples this frame's clouds (no frame of latency).
//!
//! On only with `PaintedSky { enabled, volume, volume_lowres }` all set; the dome shader's own
//! march stays as the lane without `volume_lowres`.

use bevy::asset::{uuid_handle, RenderAssetUsages};
use bevy::core_pipeline::core_3d::graph::{Core3d, Node3d};
use bevy::core_pipeline::FullscreenShader;
use bevy::ecs::query::QueryItem;
use bevy::image::ImageSampler;
use bevy::pbr::{
    GpuLights, LightMeta, ViewLightsUniformOffset, MAX_CASCADES_PER_LIGHT, MAX_DIRECTIONAL_LIGHTS,
};
use bevy::prelude::*;
use bevy::render::diagnostic::RecordDiagnostics;
use bevy::render::extract_resource::{ExtractResource, ExtractResourcePlugin};
use bevy::render::globals::{GlobalsBuffer, GlobalsUniform};
use bevy::render::render_asset::RenderAssets;
use bevy::render::render_graph::{
    NodeRunError, RenderGraphContext, RenderGraphExt, RenderLabel, ViewNode, ViewNodeRunner,
};
use bevy::render::render_resource::binding_types::{
    sampler, texture_2d, uniform_buffer, uniform_buffer_sized,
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

/// The march target is 1 / `SCALE` of the view's size each way.
pub const SCALE: u32 = 2;
/// The new frame's share of the temporal blend: about eight frames of memory.
const TEMPORAL_BLEND: f32 = 0.125;
const MARCH_FORMAT: TextureFormat = TextureFormat::Rgba16Float;
const UNIFORM_FLOATS: usize = 4 + 16;
const UNIFORM_BYTES: u64 = UNIFORM_FLOATS as u64 * 4;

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
#[derive(Resource, Clone, Copy, Default, PartialEq, ExtractResource)]
pub struct CloudMarchSettings {
    pub on: bool,
    /// The dome's cover term, `max(cloud cover, storm)`, quantized as `sync_cloud_weather` does.
    pub cover: f32,
}

/// Turns the lane on and off from [`crate::sky::PaintedSky`] and keeps [`CLOUD_MARCH_IMAGE`] at
/// the world camera's viewport over [`SCALE`] (1x1 while off, to free it).
fn sync_cloud_march(
    painted: Res<crate::sky::PaintedSky>,
    light: Res<crate::lighting::WowLighting>,
    cameras: Query<&Camera, With<WorldCamera>>,
    mut settings: ResMut<CloudMarchSettings>,
    mut images: ResMut<Assets<Image>>,
) {
    let q = |v: f32| wrathplus_assets::quantize(v, 256.0);
    let on = painted.enabled && painted.volume && painted.volume_lowres;
    let want = cameras
        .iter()
        .find_map(|camera| camera.physical_viewport_size())
        .filter(|_| on)
        .map_or(UVec2::ONE, |size| UVec2::new(size.x.div_ceil(SCALE), size.y.div_ceil(SCALE)).max(UVec2::ONE));
    if images.get(&CLOUD_MARCH_IMAGE).map(Image::size) != Some(want) {
        // A UUID id always inserts. The dome material is touched on the asset event (`clouds`).
        let _ = images.insert(&CLOUD_MARCH_IMAGE, target_image(want));
    }
    let next = CloudMarchSettings {
        on,
        cover: q(painted.cloud_cover).max(q(light.storm_bcc)),
    };
    settings.set_if_neq(next);
}

#[derive(Debug, Hash, PartialEq, Eq, Clone, RenderLabel)]
pub struct CloudMarchLabel;

#[derive(Resource)]
struct CloudMarchPipelines {
    shader: Handle<Shader>,
    fullscreen: FullscreenShader,
    history_sampler: Sampler,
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
            &BindGroupLayoutEntries::sequential(ShaderStages::FRAGMENT, shared),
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
            }),
            ..default()
        }
    }
}

fn init_pipelines(
    mut commands: Commands,
    render_device: Res<RenderDevice>,
    fullscreen: Res<FullscreenShader>,
    asset_server: Res<AssetServer>,
) {
    let history_sampler = render_device.create_sampler(&SamplerDescriptor {
        label: Some("cloud_march_history"),
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        ..default()
    });
    commands.insert_resource(CloudMarchPipelines {
        shader: asset_server.load("embedded://wrathplus_world/shaders/cloud_march.wgsl"),
        fullscreen: fullscreen.clone(),
        history_sampler,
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
    march: CachedRenderPipelineId,
    resolve: CachedRenderPipelineId,
}

fn uniform(cover: f32, jitter: f32, blend: f32, prev_clip_from_world: Mat4) -> [f32; UNIFORM_FLOATS] {
    let mut out = [0.0; UNIFORM_FLOATS];
    out[..4].copy_from_slice(&[cover.clamp(0.0, 1.0), jitter, blend, 0.0]);
    out[4..20].copy_from_slice(&prev_clip_from_world.to_cols_array());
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
    let settings = settings.map(|s| *s).unwrap_or_default();
    // The 1x1 placeholder means the main world has not sized the image yet.
    let target = images
        .get(&CLOUD_MARCH_IMAGE)
        .filter(|image| settings.on && image.size.width * image.size.height > 1);
    for (entity, view, existing) in &mut views {
        let Some(target) = target else {
            if existing.is_some() {
                commands.entity(entity).remove::<CloudMarchView>();
            }
            continue;
        };
        let size = target.size;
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
                    bytemuck::cast_slice(&uniform(settings.cover, jitter, blend, before)),
                );
                state.prev_clip_from_world = Some(clip_from_world);
                state.raw = raw;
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
            bytemuck::cast_slice(&uniform(settings.cover, 0.0, 1.0, clip_from_world)),
        );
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
            march: stage(Stage::March),
            resolve: stage(Stage::Resolve),
        });
    }
}

#[derive(Default)]
struct CloudMarchNode;

impl ViewNode for CloudMarchNode {
    type ViewQuery = (
        &'static ViewUniformOffset,
        &'static ViewLightsUniformOffset,
        &'static CloudMarchView,
    );

    fn run<'w>(
        &self,
        _graph: &mut RenderGraphContext,
        render_context: &mut RenderContext<'w>,
        (view_offset, lights_offset, state): QueryItem<'w, '_, Self::ViewQuery>,
        world: &'w World,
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
        if target.size != state.size {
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
        let offsets = [view_offset.offset, lights_offset.offset];

        let march_bind = render_device.create_bind_group(
            "cloud_march",
            &pipeline_cache.get_bind_group_layout(&layout(Stage::March)),
            &BindGroupEntries::sequential((
                view_binding.clone(),
                lights_binding.clone(),
                globals_binding.clone(),
                state.params.as_entire_binding(),
            )),
        );
        {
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
            .add_render_graph_node::<ViewNodeRunner<CloudMarchNode>>(Core3d, CloudMarchLabel)
            // After the prepasses, before the main pass draws the dome: the dome samples this
            // frame's clouds.
            .add_render_graph_edges(
                Core3d,
                (Node3d::EndPrepasses, CloudMarchLabel, Node3d::StartMainPass),
            );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_uniform_matches_the_shader_struct() {
        assert_eq!(uniform(0.0, 0.0, 1.0, Mat4::IDENTITY).len() as u64 * 4, UNIFORM_BYTES);
    }
}
