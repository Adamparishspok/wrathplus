//! Marched fog with sun shafts: a real fog volume for the Classic frame, drawn as two full-screen
//! passes between the world and the FFXGlow combine ([`crate::ffx_glow`]).
//!
//! 1. March, at half resolution: for each pixel, step along the view ray to the scene depth and
//!    add up fog density (height falloff times a drifting 3D noise, so banks lie low and move)
//!    and the light it sends to the camera. Each step samples the sun's cascaded shadow map (the
//!    Plus shadow sun, a Bevy `DirectionalLight`), so trees, cliffs and buildings cut shafts into
//!    the lit fog, also from a sun outside the picture.
//! 2. Composite, at full resolution: a depth-aware upsample blended over the frame as
//!    `scene * left + light`.
//!
//! Off unless the world camera carries [`FogMarch`]; the app decides where (`mmo-bevy-lab` turns
//! it on for its own map). The pass reads the main pass's depth texture, so the camera's depth
//! texture gains `TEXTURE_BINDING` while the component is present. With no shadow-casting sun in
//! the view the fog is marched unshadowed. Shader: `shaders/fog_march.wgsl`.

use bevy::core_pipeline::core_3d::graph::{Core3d, Node3d};
use bevy::core_pipeline::FullscreenShader;
use bevy::ecs::query::QueryItem;
use bevy::pbr::{
    GpuLights, LightMeta, ShadowSamplers, ViewLightsUniformOffset, ViewShadowBindings,
    MAX_CASCADES_PER_LIGHT, MAX_DIRECTIONAL_LIGHTS,
};
use bevy::prelude::*;
use bevy::render::diagnostic::RecordDiagnostics;
use bevy::render::extract_component::{ExtractComponent, ExtractComponentPlugin};
use bevy::render::render_graph::{
    NodeRunError, RenderGraphContext, RenderGraphExt, RenderLabel, ViewNode, ViewNodeRunner,
};
use bevy::render::render_resource::binding_types::{
    sampler, texture_2d, texture_2d_array, texture_3d, texture_depth_2d,
    texture_depth_2d_multisampled, uniform_buffer, uniform_buffer_sized,
};
use bevy::render::render_resource::*;
use bevy::render::renderer::{RenderContext, RenderDevice, RenderQueue};
use bevy::render::texture::{CachedTexture, TextureCache};
use bevy::render::view::{
    Msaa, ViewDepthTexture, ViewTarget, ViewUniform, ViewUniformOffset, ViewUniforms,
};
use bevy::render::{Render, RenderApp, RenderStartup, RenderSystems};
use bevy::shader::ShaderDefVal;

/// The fog volume on a camera. Colours are raw gamma values, as the Classic world shaders output.
#[derive(Component, Clone, Copy, Debug, PartialEq, ExtractComponent)]
pub struct FogMarch {
    /// The fog body's colour where no sun reaches it.
    pub color: [f32; 3],
    /// Density per yard at `base_y`. 0.004 is a light haze, 0.03 a thick bank.
    pub density: f32,
    /// The colour sunlit fog takes.
    pub sun_color: [f32; 3],
    /// Extra brightness looking toward the sun, on top of the lit body: the shafts' strength.
    pub shafts: f32,
    /// World height (Bevy y) the density is given at; it falls by e every `1 / falloff` yd above.
    pub base_y: f32,
    pub falloff: f32,
    /// No fog above `base_y + ceiling` yd.
    pub ceiling: f32,
    /// How far the ray is marched (yd).
    pub range: f32,
    /// 0 even layers, 1 separate drifting banks.
    pub banks: f32,
    /// Noise cells per yard (one cell is the size of a bank), and where the wind has carried it.
    pub noise_scale: f32,
    pub drift: Vec3,
    /// Samples per ray.
    pub steps: u32,
    /// How strongly the fog scatters forward (0 even, toward 1 a tight glow round the sun).
    pub forward: f32,
    /// Share of the body colour that shows without sun (0 the fog is black in shadow, 1 no shafts).
    pub ambient: f32,
    /// The most the fog may hide of the scene (0..1).
    pub max_opacity: f32,
    pub debug: FogMarchDebug,
}

/// A debug view in place of the frame, to prove the pass's inputs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FogMarchDebug {
    #[default]
    Off,
    /// Distance to the scene, black at the eye to white at 500 yd: the depth bind.
    Depth,
    /// Share of each ray the sun reaches, black shadowed to white lit: the cascade bind.
    SunVisibility,
    /// The fog alone over mid grey.
    FogOnly,
}

impl Default for FogMarch {
    fn default() -> Self {
        Self {
            color: [0.6, 0.65, 0.7],
            density: 0.006,
            sun_color: [1.0, 0.9, 0.75],
            shafts: 1.0,
            base_y: 0.0,
            falloff: 0.03,
            ceiling: 150.0,
            range: 400.0,
            banks: 0.6,
            noise_scale: 1.0 / 60.0,
            drift: Vec3::ZERO,
            steps: 24,
            forward: 0.6,
            ambient: 0.5,
            max_opacity: 0.85,
            debug: FogMarchDebug::Off,
        }
    }
}

impl FogMarch {
    fn uniform(&self) -> [f32; 24] {
        let debug = match self.debug {
            FogMarchDebug::Off => 0.0,
            FogMarchDebug::Depth => 1.0,
            FogMarchDebug::SunVisibility => 2.0,
            FogMarchDebug::FogOnly => 3.0,
        };
        let [r, g, b] = self.color;
        let [sr, sg, sb] = self.sun_color;
        [
            r, g, b, self.density.max(0.0),
            sr, sg, sb, self.shafts.max(0.0),
            self.base_y, self.falloff.max(0.0), self.range.max(1.0), self.banks.clamp(0.0, 1.0),
            self.drift.x, self.drift.y, self.drift.z, self.noise_scale,
            self.steps.clamp(4, 64) as f32, debug, self.forward.clamp(0.0, 0.95), self.ceiling.max(1.0),
            0.0, self.ambient.clamp(0.0, 1.0), self.max_opacity.clamp(0.0, 1.0), 0.0,
        ]
    }
}

const UNIFORM_BYTES: u64 = 24 * 4;
const NOISE_EDGE: u32 = 32;

/// A tiling 32³ value noise, smooth enough to be read at any scale through a repeating linear
/// sampler. Deterministic: the same banks every run.
fn noise_texels() -> Vec<u8> {
    const LATTICE: u32 = 8;
    let hash = |x: u32, y: u32, z: u32| {
        let mut n = (x % LATTICE)
            .wrapping_mul(374_761_393)
            .wrapping_add((y % LATTICE).wrapping_mul(668_265_263))
            .wrapping_add((z % LATTICE).wrapping_mul(2_246_822_519));
        n = (n ^ (n >> 13)).wrapping_mul(1_274_126_177);
        ((n ^ (n >> 16)) & 0xffff) as f32 / 65535.0
    };
    let smooth = |t: f32| t * t * (3.0 - 2.0 * t);
    let cell = NOISE_EDGE / LATTICE;
    let mut data = Vec::with_capacity((NOISE_EDGE * NOISE_EDGE * NOISE_EDGE) as usize);
    for z in 0..NOISE_EDGE {
        for y in 0..NOISE_EDGE {
            for x in 0..NOISE_EDGE {
                let (xi, yi, zi) = (x / cell, y / cell, z / cell);
                let f = |v: u32| smooth((v % cell) as f32 / cell as f32);
                let (fx, fy, fz) = (f(x), f(y), f(z));
                let lerp = |a: f32, b: f32, t: f32| a + (b - a) * t;
                let plane = |zz: u32| {
                    lerp(
                        lerp(hash(xi, yi, zz), hash(xi + 1, yi, zz), fx),
                        lerp(hash(xi, yi + 1, zz), hash(xi + 1, yi + 1, zz), fx),
                        fy,
                    )
                };
                data.push((lerp(plane(zi), plane(zi + 1), fz) * 255.0) as u8);
            }
        }
    }
    data
}

#[derive(Debug, Hash, PartialEq, Eq, Clone, RenderLabel)]
struct FogMarchLabel;

#[derive(Resource)]
struct FogMarchPipelines {
    shader: Handle<Shader>,
    fullscreen: FullscreenShader,
    noise_view: TextureView,
    noise_sampler: Sampler,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct FogMarchKey {
    /// The scene depth is multisampled.
    multisampled: bool,
    /// The composite's target format; `None` is the march into its half-resolution target.
    composite: Option<TextureFormat>,
}

const MARCH_FORMAT: TextureFormat = TextureFormat::Rgba16Float;

fn layout(key: FogMarchKey) -> BindGroupLayoutDescriptor {
    let depth = if key.multisampled {
        texture_depth_2d_multisampled()
    } else {
        texture_depth_2d()
    };
    let shared = (
        uniform_buffer::<ViewUniform>(true),
        uniform_buffer::<GpuLights>(true),
        texture_2d_array(TextureSampleType::Depth),
        sampler(SamplerBindingType::Comparison),
        depth,
        uniform_buffer_sized(false, std::num::NonZero::new(UNIFORM_BYTES)),
        texture_3d(TextureSampleType::Float { filterable: true }),
        sampler(SamplerBindingType::Filtering),
    );
    if key.composite.is_some() {
        BindGroupLayoutDescriptor::new(
            "fog_march_composite_layout",
            &BindGroupLayoutEntries::sequential(
                ShaderStages::FRAGMENT,
                (
                    shared.0,
                    shared.1,
                    shared.2,
                    shared.3,
                    shared.4,
                    shared.5,
                    shared.6,
                    shared.7,
                    texture_2d(TextureSampleType::Float { filterable: false }),
                ),
            ),
        )
    } else {
        BindGroupLayoutDescriptor::new(
            "fog_march_layout",
            &BindGroupLayoutEntries::sequential(ShaderStages::FRAGMENT, shared),
        )
    }
}

impl SpecializedRenderPipeline for FogMarchPipelines {
    type Key = FogMarchKey;

    fn specialize(&self, key: Self::Key) -> RenderPipelineDescriptor {
        let mut defs: Vec<ShaderDefVal> = vec![
            ShaderDefVal::UInt("MAX_DIRECTIONAL_LIGHTS".into(), MAX_DIRECTIONAL_LIGHTS as u32),
            ShaderDefVal::UInt("MAX_CASCADES_PER_LIGHT".into(), MAX_CASCADES_PER_LIGHT as u32),
        ];
        if key.multisampled {
            defs.push("MULTISAMPLED".into());
        }
        let (label, entry, format, blend) = match key.composite {
            Some(format) => {
                defs.push("COMPOSITE".into());
                // scene * left + light
                let add_over = BlendComponent {
                    src_factor: BlendFactor::One,
                    dst_factor: BlendFactor::SrcAlpha,
                    operation: BlendOperation::Add,
                };
                let keep_alpha = BlendComponent {
                    src_factor: BlendFactor::Zero,
                    dst_factor: BlendFactor::One,
                    operation: BlendOperation::Add,
                };
                (
                    "fog_march_composite",
                    "fs_composite",
                    format,
                    Some(BlendState {
                        color: add_over,
                        alpha: keep_alpha,
                    }),
                )
            }
            None => ("fog_march", "fs_march", MARCH_FORMAT, None),
        };
        RenderPipelineDescriptor {
            label: Some(label.into()),
            layout: vec![layout(key)],
            vertex: self.fullscreen.to_vertex_state(),
            fragment: Some(FragmentState {
                shader: self.shader.clone(),
                shader_defs: defs,
                entry_point: Some(entry.into()),
                targets: vec![Some(ColorTargetState {
                    format,
                    blend,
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
    render_queue: Res<RenderQueue>,
    fullscreen: Res<FullscreenShader>,
    asset_server: Res<AssetServer>,
) {
    let size = Extent3d {
        width: NOISE_EDGE,
        height: NOISE_EDGE,
        depth_or_array_layers: NOISE_EDGE,
    };
    let noise = render_device.create_texture(&TextureDescriptor {
        label: Some("fog_march_noise"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D3,
        format: TextureFormat::R8Unorm,
        usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
        view_formats: &[],
    });
    render_queue.write_texture(
        noise.as_image_copy(),
        &noise_texels(),
        TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(NOISE_EDGE),
            rows_per_image: Some(NOISE_EDGE),
        },
        size,
    );
    let noise_sampler = render_device.create_sampler(&SamplerDescriptor {
        label: Some("fog_march_noise"),
        address_mode_u: AddressMode::Repeat,
        address_mode_v: AddressMode::Repeat,
        address_mode_w: AddressMode::Repeat,
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        ..default()
    });
    commands.insert_resource(FogMarchPipelines {
        shader: asset_server.load("embedded://wrathplus_world/shaders/fog_march.wgsl"),
        fullscreen: fullscreen.clone(),
        noise_view: noise.create_view(&TextureViewDescriptor::default()),
        noise_sampler,
    });
}

/// One view's half-resolution target, its parameter buffer and its two pipelines.
#[derive(Component)]
struct FogMarchView {
    half: CachedTexture,
    params: Buffer,
    key: FogMarchKey,
    march: CachedRenderPipelineId,
    composite: CachedRenderPipelineId,
}

fn prepare_views(
    mut commands: Commands,
    mut texture_cache: ResMut<TextureCache>,
    render_device: Res<RenderDevice>,
    render_queue: Res<RenderQueue>,
    pipeline_cache: Res<PipelineCache>,
    pipelines: Res<FogMarchPipelines>,
    mut specialized: ResMut<SpecializedRenderPipelines<FogMarchPipelines>>,
    views: Query<(Entity, &ViewTarget, &FogMarch, &Msaa, Option<&FogMarchView>)>,
) {
    for (entity, target, fog, msaa, existing) in &views {
        let size = target.main_texture().size();
        let half = texture_cache.get(
            &render_device,
            TextureDescriptor {
                label: Some("fog_march_half"),
                size: Extent3d {
                    width: size.width.div_ceil(2).max(1),
                    height: size.height.div_ceil(2).max(1),
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format: MARCH_FORMAT,
                usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
        );
        let key = FogMarchKey {
            multisampled: msaa.samples() > 1,
            composite: Some(target.main_texture_format()),
        };
        let params = match existing {
            Some(view) => view.params.clone(),
            None => render_device.create_buffer(&BufferDescriptor {
                label: Some("fog_march_params"),
                size: UNIFORM_BYTES,
                usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
        };
        render_queue.write_buffer(&params, 0, bytemuck::cast_slice(&fog.uniform()));
        if existing.is_some_and(|v| v.key == key && v.half.texture.id() == half.texture.id()) {
            continue;
        }
        let march = specialized.specialize(
            &pipeline_cache,
            &pipelines,
            FogMarchKey {
                composite: None,
                ..key
            },
        );
        let composite = specialized.specialize(&pipeline_cache, &pipelines, key);
        commands.entity(entity).insert(FogMarchView {
            half,
            params,
            key,
            march,
            composite,
        });
    }
}

#[derive(Default)]
struct FogMarchNode;

impl ViewNode for FogMarchNode {
    type ViewQuery = (
        &'static ViewTarget,
        &'static ViewDepthTexture,
        &'static ViewUniformOffset,
        &'static ViewLightsUniformOffset,
        &'static ViewShadowBindings,
        &'static FogMarchView,
    );

    fn run<'w>(
        &self,
        _graph: &mut RenderGraphContext,
        render_context: &mut RenderContext<'w>,
        (target, depth, view_offset, lights_offset, shadows, fog): QueryItem<'w, '_, Self::ViewQuery>,
        world: &'w World,
    ) -> Result<(), NodeRunError> {
        let pipelines = world.resource::<FogMarchPipelines>();
        let pipeline_cache = world.resource::<PipelineCache>();
        let (Some(march), Some(composite)) = (
            pipeline_cache.get_render_pipeline(fog.march),
            pipeline_cache.get_render_pipeline(fog.composite),
        ) else {
            return Ok(()); // still compiling: the frame draws without the fog
        };
        let (Some(view_binding), Some(lights_binding)) = (
            world.resource::<ViewUniforms>().uniforms.binding(),
            world.resource::<LightMeta>().view_gpu_lights.binding(),
        ) else {
            return Ok(());
        };
        // The depth texture gains TEXTURE_BINDING a frame after the component arrives.
        if !depth.texture.usage().contains(TextureUsages::TEXTURE_BINDING) {
            return Ok(());
        }
        let samplers = world.resource::<ShadowSamplers>();
        let depth_view = depth.texture.create_view(&TextureViewDescriptor {
            aspect: TextureAspect::DepthOnly,
            ..default()
        });
        let render_device = render_context.render_device().clone();
        let diagnostics = render_context.diagnostic_recorder();
        let offsets = [view_offset.offset, lights_offset.offset];

        let march_key = FogMarchKey {
            composite: None,
            ..fog.key
        };
        let march_bind = render_device.create_bind_group(
            "fog_march",
            &pipeline_cache.get_bind_group_layout(&layout(march_key)),
            &BindGroupEntries::sequential((
                view_binding.clone(),
                lights_binding.clone(),
                &shadows.directional_light_depth_texture_view,
                &samplers.directional_light_comparison_sampler,
                &depth_view,
                fog.params.as_entire_binding(),
                &pipelines.noise_view,
                &pipelines.noise_sampler,
            )),
        );
        {
            let mut pass = render_context
                .command_encoder()
                .begin_render_pass(&RenderPassDescriptor {
                    label: Some("fog_march"),
                    color_attachments: &[Some(RenderPassColorAttachment {
                        view: &fog.half.default_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: Operations::default(),
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                });
            let span = diagnostics.pass_span(&mut pass, "fog_march");
            pass.set_pipeline(march);
            pass.set_bind_group(0, &march_bind, &offsets);
            pass.draw(0..3, 0..1);
            span.end(&mut pass);
        }

        let composite_bind = render_device.create_bind_group(
            "fog_march_composite",
            &pipeline_cache.get_bind_group_layout(&layout(fog.key)),
            &BindGroupEntries::sequential((
                view_binding,
                lights_binding,
                &shadows.directional_light_depth_texture_view,
                &samplers.directional_light_comparison_sampler,
                &depth_view,
                fog.params.as_entire_binding(),
                &pipelines.noise_view,
                &pipelines.noise_sampler,
                &fog.half.default_view,
            )),
        );
        let mut pass = render_context
            .command_encoder()
            .begin_render_pass(&RenderPassDescriptor {
                label: Some("fog_march_composite"),
                color_attachments: &[Some(RenderPassColorAttachment {
                    view: target.main_texture_view(),
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations {
                        load: LoadOp::Load,
                        store: StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
        let span = diagnostics.pass_span(&mut pass, "fog_march_composite");
        pass.set_pipeline(composite);
        pass.set_bind_group(0, &composite_bind, &offsets);
        pass.draw(0..3, 0..1);
        span.end(&mut pass);
        Ok(())
    }
}

/// The pass samples the main pass's depth, which Bevy allocates as an attachment only.
fn allow_depth_read(mut cameras: Query<&mut Camera3d, With<FogMarch>>) {
    for mut camera in &mut cameras {
        let usages = TextureUsages::from(camera.depth_texture_usages);
        if !usages.contains(TextureUsages::TEXTURE_BINDING) {
            camera.depth_texture_usages = (usages | TextureUsages::TEXTURE_BINDING).into();
        }
    }
}

pub struct FogMarchPlugin;

impl Plugin for FogMarchPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(ExtractComponentPlugin::<FogMarch>::default())
            .add_systems(Update, allow_depth_read);
        let Some(render_app) = app.get_sub_app_mut(RenderApp) else {
            return;
        };
        render_app
            .init_resource::<SpecializedRenderPipelines<FogMarchPipelines>>()
            .add_systems(RenderStartup, init_pipelines)
            .add_systems(Render, prepare_views.in_set(RenderSystems::PrepareResources))
            .add_render_graph_node::<ViewNodeRunner<FogMarchNode>>(Core3d, FogMarchLabel)
            .add_render_graph_edges(
                Core3d,
                (
                    Node3d::StartMainPassPostProcessing,
                    FogMarchLabel,
                    crate::ffx_glow::FfxGlowLabel,
                ),
            );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_noise_fills_its_cube_and_tiles() {
        let texels = noise_texels();
        assert_eq!(texels.len(), (NOISE_EDGE * NOISE_EDGE * NOISE_EDGE) as usize);
        let (lo, hi) = texels.iter().fold((255u8, 0u8), |(lo, hi), &v| (lo.min(v), hi.max(v)));
        assert!(lo < 40 && hi > 215, "noise spans {lo}..{hi}");
        // Lattice points wrap, so the first texel of each row follows on from the last smoothly.
        let at = |x: u32, y: u32, z: u32| texels[(x + NOISE_EDGE * (y + NOISE_EDGE * z)) as usize] as i32;
        for y in 0..NOISE_EDGE {
            assert!((at(0, y, 5) - at(NOISE_EDGE - 1, y, 5)).abs() < 80);
        }
    }

    #[test]
    fn the_uniform_matches_the_shader_struct() {
        assert_eq!(FogMarch::default().uniform().len() as u64 * 4, UNIFORM_BYTES);
    }
}
